//! Flattening `OrcaSlicer` / Bambu preset JSON into self-contained files.
//!
//! Shipped presets build on each other through `inherits` and `include`, and Bambu printers keep
//! their start/end G-code in separate `<machine> template <key>.json` presets. The headless CLI is
//! handed one fully resolved file per kind so nothing depends on how it resolves them.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Kinds of preset, which are also the sub-directory names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// Printer preset.
    Machine,
    /// Print settings preset.
    Process,
    /// Filament preset.
    Filament,
}

impl Kind {
    /// Directory and `type` name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Process => "process",
            Self::Filament => "filament",
        }
    }
}

/// G-code keys Bambu keeps in `<machine> template <key>.json`.
const TEMPLATE_KEYS: [&str; 5] = [
    "machine_start_gcode",
    "machine_end_gcode",
    "layer_change_gcode",
    "change_filament_gcode",
    "time_lapse_gcode",
];

/// Keys of an included preset that describe the preset itself, not its settings.
const IDENTITY_KEYS: [&str; 8] = [
    "type",
    "name",
    "from",
    "instantiation",
    "setting_id",
    "inherits",
    "include",
    "filament_id",
];

const MAX_DEPTH: usize = 32;

/// Preset directories (each holding `machine/`, `process/` and `filament/`), searched in order,
/// for example a vendor tree followed by `OrcaFilamentLibrary`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presets {
    roots: Vec<PathBuf>,
}

fn find_file(dir: &Path, file: &str, depth: usize) -> Option<PathBuf> {
    let direct = dir.join(file);
    if direct.is_file() {
        return Some(direct);
    }
    if depth >= 4 {
        return None;
    }
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    children.sort();
    children
        .iter()
        .find_map(|child| find_file(child, file, depth.saturating_add(1)))
}

impl Presets {
    /// Presets found under `roots`.
    #[must_use]
    pub const fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }

    fn find(&self, kind: Kind, name: &str) -> Result<Option<PathBuf>, String> {
        if name.is_empty() || name.contains(['/', '\\', '\0']) || name.starts_with('.') {
            return Err(format!("invalid preset name: {name:?}"));
        }
        let file = format!("{name}.json");
        Ok(self
            .roots
            .iter()
            .find_map(|root| find_file(&root.join(kind.name()), &file, 0)))
    }

    fn read(&self, kind: Kind, name: &str) -> Result<Map<String, Value>, String> {
        let path = self
            .find(kind, name)?
            .ok_or_else(|| format!("{} preset not found: {name}", kind.name()))?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("invalid preset {}: {e}", path.display()))
    }

    fn resolve(
        &self,
        kind: Kind,
        name: &str,
        seen: &mut Vec<String>,
    ) -> Result<Map<String, Value>, String> {
        if seen.iter().any(|s| s == name) || seen.len() >= MAX_DEPTH {
            return Err(format!("preset inheritance loop at {name}"));
        }
        let own = self.read(kind, name)?;
        seen.push(name.to_owned());
        // Same layering as the slicer: parent, then each include in order, then own keys.
        let mut merged = match own.get("inherits").and_then(Value::as_str) {
            Some(parent) if !parent.is_empty() => self.resolve(kind, parent, seen)?,
            _ => Map::new(),
        };
        let includes = match own.get("include") {
            Some(Value::String(one)) => vec![one.clone()],
            Some(Value::Array(many)) => many
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        for include in includes {
            let mut layer = self.resolve(kind, &include, seen)?;
            layer.retain(|k, _| !IDENTITY_KEYS.contains(&k.as_str()));
            merged.extend(layer);
        }
        merged.extend(own);
        seen.pop();
        Ok(merged)
    }

    /// Loads preset `name` with everything it builds on merged in, ready for `--load-settings`.
    ///
    /// # Errors
    ///
    /// Returns a message if the name is invalid, a preset in the chain is missing or malformed,
    /// or the chain loops.
    pub fn flatten(&self, kind: Kind, name: &str) -> Result<Map<String, Value>, String> {
        let mut preset = self.resolve(kind, name, &mut Vec::new())?;
        preset.remove("inherits");
        preset.remove("include");
        if kind == Kind::Machine {
            for key in TEMPLATE_KEYS {
                let template = format!("{name} template {key}");
                if self.find(kind, &template)?.is_none() {
                    continue;
                }
                if let Some(gcode) = self.read(kind, &template)?.remove(key) {
                    preset.insert(key.to_owned(), gcode);
                }
            }
        }
        preset.insert("name".to_owned(), Value::from(name));
        preset.insert("type".to_owned(), Value::from(kind.name()));
        preset
            .entry("from")
            .or_insert_with(|| Value::from("system"));
        Ok(preset)
    }

    /// Bambu's printer model id (A1 mini: `N1`) from the machine *model* preset of `machine`.
    #[must_use]
    pub fn printer_model_id(&self, machine: &Map<String, Value>) -> Option<String> {
        let model = machine.get("printer_model")?.as_str()?;
        self.read(Kind::Machine, model)
            .ok()?
            .get("model_id")?
            .as_str()
            .map(str::to_owned)
    }
}

/// A setting that is either a string or a list whose first item is the string.
#[must_use]
pub fn first_string<'a>(preset: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    let value = preset.get(key)?;
    match value.as_array() {
        Some(items) => items.first()?.as_str(),
        None => value.as_str(),
    }
}
