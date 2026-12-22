//! Checks that sliced G-code still carries the printer's own start and end sequences.
//!
//! Bambu printers keep their real start/end G-code in "template" presets. A headless slicer that
//! only loads the machine preset can emit a generic stub (`G28; G1 Z5`): the printer accepts the
//! file, "runs" it and prints nothing.

use serde::{Deserialize, Serialize};

/// How strictly a file was checked, chosen from the printer it was sliced for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GuardLevel {
    /// Bambu Lab A1 mini: full start sequence, AMS load block, layer notifications and end.
    BambuA1Mini,
    /// Other Bambu Lab printers: heating, homing, layer notifications and end.
    Bambu,
    /// Any other printer: a layered file that extrudes. Their start sequences are often firmware
    /// macros, so no specific start commands are required.
    Generic,
}

const A1_MINI_HEADER: &str = ";===== machine: A1 mini";

impl GuardLevel {
    /// Picks the level from the requested machine preset name and from the printer model the
    /// slicer recorded in the G-code, so a renamed preset cannot weaken the checks.
    #[must_use]
    pub fn detect(machine: &str, gcode: &str) -> Self {
        let recorded = gcode
            .lines()
            .find_map(|l| l.trim().strip_prefix("; printer_model = "))
            .unwrap_or_default();
        let names = [machine, recorded];
        if names.iter().any(|n| n.contains("A1 mini")) {
            Self::BambuA1Mini
        } else if names.iter().any(|n| n.contains("Bambu Lab")) {
            Self::Bambu
        } else {
            Self::Generic
        }
    }
}

/// One executable line: the command words before any comment, and the comment.
struct Line<'a> {
    text: &'a str,
}

impl<'a> Line<'a> {
    fn words(&self) -> impl Iterator<Item = &'a str> {
        let code = self.text.split_once(';').map_or(self.text, |(c, _)| c);
        code.split_whitespace()
    }

    /// `true` if the line's code (not a comment) starts with all of `command`'s words.
    fn is(&self, command: &str) -> bool {
        let mut words = self.words();
        command.split_whitespace().all(|w| words.next() == Some(w))
    }

    fn comment(&self) -> &'a str {
        self.text.split_once(';').map_or("", |(_, c)| c)
    }

    /// `M991 S0 P<n>` for a real layer (the end sequence uses `P-1`).
    fn is_layer_notification(&self) -> bool {
        let mut words = self.words();
        words.next() == Some("M991")
            && words.next() == Some("S0")
            && words
                .next()
                .and_then(|w| w.strip_prefix('P'))
                .is_some_and(|n| n.parse::<u32>().is_ok())
    }

    fn is_extrusion(&self) -> bool {
        let mut words = self.words();
        matches!(words.next(), Some("G1" | "G2" | "G3")) && words.any(|w| w.starts_with('E'))
    }
}

/// `true` for the comments that end the machine start sequence: Bambu's explicit marker, or the
/// first layer change (`OrcaSlicer` writes no explicit marker for most printers).
fn ends_start_block(line: &str) -> bool {
    matches!(
        line.trim(),
        "; MACHINE_START_GCODE_END" | "; CHANGE_LAYER" | ";LAYER_CHANGE"
    )
}

/// Returns every problem found in `gcode` at `level`; an empty list means it passed.
///
/// The slicer's `CONFIG_BLOCK` is ignored: it repeats the preset's G-code as comments, which would
/// satisfy the checks even when none of it was emitted. Required commands must be real commands,
/// not comments.
#[must_use]
pub fn check_gcode(gcode: &str, level: GuardLevel) -> Vec<String> {
    let mut start = Vec::new();
    let mut body = Vec::new();
    let mut in_config = false;
    let mut start_ended = false;
    for text in gcode.lines() {
        match text.trim() {
            "; CONFIG_BLOCK_START" => in_config = true,
            "; CONFIG_BLOCK_END" => in_config = false,
            _ if in_config => {}
            trimmed => {
                start_ended |= ends_start_block(trimmed);
                let line = Line { text: trimmed };
                if start_ended {
                    body.push(line);
                } else {
                    start.push(line);
                }
            }
        }
    }

    let mut problems = Vec::new();
    if !start_ended {
        problems.push("no end of start G-code (no layer change marker)".to_owned());
    }
    let in_start = |command: &str| start.iter().position(|l| l.is(command));

    if level == GuardLevel::BambuA1Mini && !start.iter().any(|l| l.text.starts_with(A1_MINI_HEADER))
    {
        problems.push("A1 mini start G-code header missing".to_owned());
    }
    let required: &[(&str, &str)] = match level {
        GuardLevel::BambuA1Mini | GuardLevel::Bambu => &[
            ("M190", "bed heat-and-wait (M190)"),
            ("M109", "hotend wait (M109)"),
            ("G28", "homing (G28)"),
        ],
        GuardLevel::Generic => &[],
    };
    for (command, what) in required {
        if in_start(command).is_none() {
            problems.push(format!("start G-code lacks {what}"));
        }
    }
    if level == GuardLevel::BambuA1Mini {
        let load = in_start("M620 S0A");
        let finish = in_start("M621 S0A");
        for (found, name) in [(load, "M620 S0A"), (finish, "M621 S0A")] {
            if found.is_none() {
                problems.push(format!(
                    "start G-code lacks AMS filament load block ({name}); the printer would not \
                     load filament from the AMS"
                ));
            }
        }
        if let (Some(load), Some(finish)) = (load, finish)
            && finish < load
        {
            problems.push("AMS filament load block is out of order (M621 before M620)".to_owned());
        }
    }
    if !body.iter().any(Line::is_extrusion) {
        problems.push("no extrusion moves after the start G-code".to_owned());
    }
    if level != GuardLevel::Generic {
        if !body.iter().any(Line::is_layer_notification) {
            problems.push("no layer-change notifications (M991)".to_owned());
        }
        if !body
            .iter()
            .any(|l| l.is("M104 S0") && l.comment().contains("turn off hotend"))
        {
            problems.push("machine end G-code missing (no \"turn off hotend\")".to_owned());
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = ";===== machine: A1 mini ====\nM190 S65\nM109 S220\nG28\n\
        M620 S0A ; switch material\nM621 S0A\n; MACHINE_START_GCODE_END\n; CHANGE_LAYER\n\
        M991 S0 P0 ;layer\nG1 X1 E0.2\nM104 S0 ; turn off hotend\n";

    #[test]
    fn accepts_a_complete_a1_mini_file() {
        assert_eq!(
            check_gcode(GOOD, GuardLevel::BambuA1Mini),
            Vec::<String>::new()
        );
    }

    #[test]
    fn accepts_orca_layer_marker_without_end_of_start_marker() {
        let orca = GOOD
            .replace("; MACHINE_START_GCODE_END\n", "")
            .replace("; CHANGE_LAYER", ";LAYER_CHANGE");
        assert_eq!(
            check_gcode(&orca, GuardLevel::BambuA1Mini),
            Vec::<String>::new()
        );
    }

    #[test]
    fn config_block_comments_do_not_satisfy_the_checks() {
        let echoed = format!(
            "; CONFIG_BLOCK_START\n{GOOD}; CONFIG_BLOCK_END\nG28\n; CHANGE_LAYER\nG1 X1 E1\n"
        );
        let problems = check_gcode(&echoed, GuardLevel::BambuA1Mini);
        assert!(problems.iter().any(|p| p.contains("header missing")));
        assert!(problems.iter().any(|p| p.contains("M620 S0A")));
    }

    #[test]
    fn ams_block_must_be_in_the_start_sequence() {
        let late = GOOD
            .replace("M620 S0A ; switch material\n", "")
            .replace("G1 X1 E0.2\n", "G1 X1 E0.2\nM620 S0A\n");
        let problems = check_gcode(&late, GuardLevel::BambuA1Mini);
        assert!(problems.iter().any(|p| p.contains("M620 S0A")));
    }

    #[test]
    fn renamed_preset_still_gets_the_a1_mini_checks() {
        let gcode = "; printer_model = Bambu Lab A1 mini\n";
        assert_eq!(
            GuardLevel::detect("My printer", gcode),
            GuardLevel::BambuA1Mini
        );
        assert_eq!(
            GuardLevel::detect("Bambu Lab A1 0.4 nozzle", ""),
            GuardLevel::Bambu
        );
        assert_eq!(GuardLevel::detect("Voron 2.4", ""), GuardLevel::Generic);
    }

    #[test]
    fn generic_needs_layers_and_extrusion() {
        let klipper = "PRINT_START\n;LAYER_CHANGE\nG1 X2 E1\nPRINT_END\n";
        assert_eq!(
            check_gcode(klipper, GuardLevel::Generic),
            Vec::<String>::new()
        );
        assert_ne!(
            check_gcode("G28\n", GuardLevel::Generic),
            Vec::<String>::new()
        );
    }
}
