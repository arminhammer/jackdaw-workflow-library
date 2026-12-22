//! Reading and annotating `.gcode.3mf` files (zip archives).

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const SLICE_INFO: &str = "Metadata/slice_info.config";
/// Upper bound on one uncompressed archive entry.
const MAX_ENTRY_BYTES: u64 = 1 << 30;

/// Print time and material use of a sliced file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Estimate {
    /// Estimated total print time in seconds, including the start sequence.
    pub print_time_s: u64,
    /// Filament used, in grams.
    pub filament_g: f64,
    /// Filament used, in metres, when the slicer records it.
    pub filament_m: Option<f64>,
    /// Layer count, when the slicer records it.
    pub layers: Option<u32>,
}

/// What a sliced file holds.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SlicedArchive {
    /// The single plate's G-code.
    pub gcode: String,
    /// Estimate read from `slice_info.config`, falling back to the G-code header.
    pub estimate: Estimate,
    /// Project filament ids listed in `slice_info.config` (the AMS slot of each filament).
    pub filament_ids: Vec<u32>,
}

/// Values written into `slice_info.config` so a sender can match printer and AMS tray.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SliceInfoPatch {
    /// AMS slot (1-based project filament id).
    pub ams_slot: u8,
    /// Bambu's filament id (for example `GFA00`), when the preset has one.
    pub tray_info_idx: Option<String>,
    /// Filament type, for example `PLA`.
    pub filament_type: Option<String>,
    /// Printer model id (A1 mini: `N1`), which the CLI leaves empty.
    pub printer_model_id: Option<String>,
}

fn open(path: &Path) -> Result<ZipArchive<File>, String> {
    let file = File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    ZipArchive::new(file).map_err(|e| format!("{} is not a valid 3MF/zip: {e}", path.display()))
}

fn read_text(zip: &mut ZipArchive<File>, name: &str) -> Result<String, String> {
    let entry = zip
        .by_name(name)
        .map_err(|e| format!("reading {name}: {e}"))?;
    let mut bytes = Vec::new();
    entry
        .take(MAX_ENTRY_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("reading {name}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn capture<'a>(pattern: &str, text: &'a str) -> Option<&'a str> {
    Regex::new(pattern)
        .ok()?
        .captures(text)?
        .get(1)
        .map(|m| m.as_str().trim())
}

/// Parses `1d 2h 3m 4s` (any subset) into seconds.
fn parse_duration(text: &str) -> Option<u64> {
    let mut total = 0u64;
    for part in text.split_whitespace() {
        let unit = part.chars().last()?;
        let value: u64 = part.strip_suffix(unit)?.parse().ok()?;
        let seconds = match unit {
            'd' => 86_400,
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        total = total.checked_add(value.checked_mul(seconds)?)?;
    }
    Some(total)
}

fn estimate(slice_info: &str, gcode: &str) -> Result<Estimate, String> {
    let info = |pattern: &str| capture(pattern, slice_info);
    let print_time_s = info(r#"key="prediction"\s+value="(\d+)""#)
        .and_then(|v| v.parse().ok())
        .or_else(|| {
            capture(r"total estimated time:\s*([0-9dhms ]+)", gcode)
                .or_else(|| {
                    capture(
                        r"estimated printing time \(normal mode\) = ([0-9dhms ]+)",
                        gcode,
                    )
                })
                .and_then(parse_duration)
        })
        .filter(|s| *s > 0)
        .ok_or("the sliced file has no print time estimate")?;
    let filament_g = info(r#"key="weight"\s+value="([0-9.]+)""#)
        .or_else(|| capture(r"total filament weight \[g\]\s*:\s*([0-9.]+)", gcode))
        .or_else(|| capture(r"total filament used \[g\]\s*=\s*([0-9.]+)", gcode))
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|g| g.is_finite() && *g > 0.0)
        .ok_or("the sliced file has no filament weight estimate")?;
    Ok(Estimate {
        print_time_s,
        filament_g,
        filament_m: info(r#"used_m="([0-9.]+)""#).and_then(|v| v.parse().ok()),
        layers: capture(r"total layer number:\s*(\d+)", gcode).and_then(|v| v.parse().ok()),
    })
}

/// Reads a sliced `.gcode.3mf` holding exactly one plate.
///
/// # Errors
///
/// Returns a message if the file is not a zip, does not hold exactly one plate of G-code, or
/// carries no time and filament estimate.
pub fn read(path: &Path) -> Result<SlicedArchive, String> {
    let mut zip = open(path)?;
    let plates: Vec<String> = zip
        .file_names()
        .filter_map(Result::ok)
        .filter(|n| {
            Path::new(n.as_ref())
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gcode"))
        })
        .map(String::from)
        .collect();
    let [plate] = plates.as_slice() else {
        return Err(format!(
            "expected exactly one plate of G-code, found {} (does the model fit one plate?)",
            plates.len()
        ));
    };
    let gcode = read_text(&mut zip, plate)?;
    let slice_info = read_text(&mut zip, SLICE_INFO).unwrap_or_default();
    let estimate = estimate(&slice_info, &gcode)?;
    let filament_ids = Regex::new(r#"<filament\s[^>]*?\bid="(\d+)""#)
        .map_err(|e| e.to_string())?
        .captures_iter(&slice_info)
        .filter_map(|c| c.get(1)?.as_str().parse().ok())
        .collect();
    Ok(SlicedArchive {
        gcode,
        estimate,
        filament_ids,
    })
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

fn set_attribute(tag: &str, pattern: &str, value: &str) -> Result<String, String> {
    let re = Regex::new(pattern).map_err(|e| e.to_string())?;
    Ok(re
        .replace(tag, |c: &Captures<'_>| {
            let group = |i| c.get(i).map_or("", |m| m.as_str());
            format!("{}{}{}", group(1), escape(value), group(2))
        })
        .into_owned())
}

fn patch_slice_info(xml: &str, patch: &SliceInfoPatch) -> Result<String, String> {
    let filament = Regex::new(r"<filament\s[^>]*>").map_err(|e| e.to_string())?;
    let mut found = filament.find_iter(xml);
    let (Some(tag), None) = (found.next(), found.next()) else {
        return Err(format!(
            "{SLICE_INFO} must list exactly one filament (single-filament slices only)"
        ));
    };
    let mut new_tag = set_attribute(
        tag.as_str(),
        r#"(\sid=")[^"]*(")"#,
        &patch.ams_slot.to_string(),
    )?;
    if let Some(idx) = &patch.tray_info_idx {
        new_tag = set_attribute(&new_tag, r#"(\stray_info_idx=")[^"]*(")"#, idx)?;
    }
    if let Some(kind) = &patch.filament_type {
        new_tag = set_attribute(&new_tag, r#"(\stype=")[^"]*(")"#, kind)?;
    }
    let mut out = xml.replacen(tag.as_str(), &new_tag, 1);
    if let Some(model) = &patch.printer_model_id {
        out = set_attribute(&out, r#"(key="printer_model_id"\s+value=")[^"]*(")"#, model)?;
    }
    Ok(out)
}

/// Writes a copy of `source` to `dest` with `slice_info.config` patched. The G-code (and its
/// checksum entry) is copied untouched.
///
/// # Errors
///
/// Returns a message if either file cannot be read or written, or `slice_info.config` is missing
/// or does not list exactly one filament.
pub fn patch(source: &Path, dest: &Path, patch: &SliceInfoPatch) -> Result<(), String> {
    let mut zip = open(source)?;
    let xml = patch_slice_info(&read_text(&mut zip, SLICE_INFO)?, patch)?;
    let file = File::create(dest).map_err(|e| format!("creating {}: {e}", dest.display()))?;
    let mut out = ZipWriter::new(file);
    let fail = |e: &dyn std::fmt::Display| format!("writing {}: {e}", dest.display());
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(|e| fail(&e))?;
        if entry.name().is_ok_and(|n| n == SLICE_INFO) {
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            out.start_file(SLICE_INFO, options).map_err(|e| fail(&e))?;
            out.write_all(xml.as_bytes()).map_err(|e| fail(&e))?;
        } else {
            out.raw_copy_file(entry).map_err(|e| fail(&e))?;
        }
    }
    out.finish().map_err(|e| fail(&e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slicer_durations() {
        assert_eq!(parse_duration("37m 26s"), Some(2246));
        assert_eq!(parse_duration("1d 1h 1m 1s"), Some(90_061));
        assert_eq!(parse_duration("soon"), None);
    }

    #[test]
    fn falls_back_to_the_gcode_header() {
        let gcode =
            "; estimated printing time (normal mode) = 1h 2s\n; total filament used [g] = 2.50\n";
        let found = estimate("", gcode);
        assert_eq!(
            found.map(|e| (e.print_time_s, e.filament_g)),
            Ok((3602, 2.5))
        );
    }

    #[test]
    fn patches_only_the_filament_and_model_id() {
        let xml = r#"<metadata key="printer_model_id" value=""/><filament id="1" tray_info_idx="" type="PLA" group_id="0"/>"#;
        let out = patch_slice_info(
            xml,
            &SliceInfoPatch {
                ams_slot: 3,
                tray_info_idx: Some("GFA00".into()),
                filament_type: None,
                printer_model_id: Some("N1".into()),
            },
        );
        assert_eq!(
            out.as_deref(),
            Ok(
                r#"<metadata key="printer_model_id" value="N1"/><filament id="3" tray_info_idx="GFA00" type="PLA" group_id="0"/>"#
            )
        );
    }
}
