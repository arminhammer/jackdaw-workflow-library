//! Requests and results of the `SolidCraft` operations.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::SolidcraftServer;

/// One command of a script, as `SolidCraft`'s `batch` tool and `solidcraft-cli run` take it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CadCommand {
    /// Command id, for example `solid.extrude`.
    pub command: String,
    /// Its parameters.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl CadCommand {
    /// The command `command` with `params` (a JSON object, or null for none).
    #[must_use]
    pub fn new(command: impl Into<String>, params: Value) -> Self {
        Self {
            command: command.into(),
            params,
        }
    }
}

/// Where a command script comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ScriptSource {
    /// The commands themselves.
    Commands(Vec<CadCommand>),
    /// A JSON file holding an array of commands, or `{"commands": [...]}`. The library reads it,
    /// so it may lie outside the run folder.
    File(PathBuf),
}

/// An export format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ExportFormat {
    /// Exact geometry, `.step`.
    #[serde(rename = "step")]
    Step,
    /// Binary STL mesh, `.stl`.
    #[serde(rename = "stl")]
    Stl,
    /// 3MF mesh, `.3mf`.
    #[serde(rename = "3mf")]
    ThreeMf,
}

impl ExportFormat {
    /// STEP, STL and 3MF.
    pub const ALL: [Self; 3] = [Self::Step, Self::Stl, Self::ThreeMf];

    /// The file extension.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Step => "step",
            Self::Stl => "stl",
            Self::ThreeMf => "3mf",
        }
    }
}

fn all_formats() -> Vec<ExportFormat> {
    ExportFormat::ALL.to_vec()
}

/// How closely a mesh export follows curved faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MeshQuality {
    /// The coarsest, `SolidCraft`'s default.
    Standard,
    /// Finer.
    Fine,
    /// The finest, with the largest files.
    Finest,
}

/// How to render a preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PreviewSettings {
    /// Standard view (`iso`, `front`, `top`, …) or a view saved in the design.
    #[serde(default = "default_view")]
    pub view: String,
    /// Width in pixels.
    #[serde(default = "default_width")]
    pub width: u32,
    /// Height in pixels.
    #[serde(default = "default_height")]
    pub height: u32,
}

fn default_view() -> String {
    "iso".to_owned()
}

const fn default_width() -> u32 {
    960
}

const fn default_height() -> u32 {
    600
}

impl Default for PreviewSettings {
    fn default() -> Self {
        Self {
            view: default_view(),
            width: default_width(),
            height: default_height(),
        }
    }
}

/// Asks which tools the server offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListToolsSpec {
    /// The server.
    pub server: SolidcraftServer,
    /// The run folder the server is confined to; created if missing.
    pub run_dir: PathBuf,
}

impl ListToolsSpec {
    /// Lists the tools of `server`, confined to `run_dir`.
    #[must_use]
    pub fn new(server: SolidcraftServer, run_dir: impl Into<PathBuf>) -> Self {
        Self {
            server,
            run_dir: run_dir.into(),
        }
    }
}

/// Builds a part from a command script, then exports, measures and renders it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BuildPartSpec {
    /// The server.
    pub server: SolidcraftServer,
    /// The run folder: the only place the server may read and write. Created if missing.
    pub run_dir: PathBuf,
    /// The commands that build the part, run on an empty design.
    pub script: ScriptSource,
    /// File stem of everything written: `<name>.sc`, `<name>.step`, `<name>.png`, …
    pub name: String,
    /// Formats to export.
    #[serde(default = "all_formats")]
    pub formats: Vec<ExportFormat>,
    /// Mesh quality of STL and 3MF; the server's default if unset.
    #[serde(default)]
    pub quality: Option<MeshQuality>,
    /// Preview to render, or `None` for no picture.
    #[serde(default)]
    pub preview: Option<PreviewSettings>,
}

impl BuildPartSpec {
    /// Builds `script` as `name` in `run_dir`, exporting STEP, STL and 3MF with an isometric
    /// preview.
    #[must_use]
    pub fn new(
        server: SolidcraftServer,
        run_dir: impl Into<PathBuf>,
        script: ScriptSource,
        name: impl Into<String>,
    ) -> Self {
        Self {
            server,
            run_dir: run_dir.into(),
            script,
            name: name.into(),
            formats: all_formats(),
            quality: None,
            preview: Some(PreviewSettings::default()),
        }
    }
}

/// Exports a design or model that is already in the run folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExportSpec {
    /// The server.
    pub server: SolidcraftServer,
    /// The run folder.
    pub run_dir: PathBuf,
    /// A `.sc`, `.step`, `.stp`, `.stl` or `.3mf` file inside the run folder (relative paths start
    /// there).
    pub model: PathBuf,
    /// File stem of the exports.
    pub name: String,
    /// Formats to export.
    #[serde(default = "all_formats")]
    pub formats: Vec<ExportFormat>,
    /// Mesh quality of STL and 3MF; the server's default if unset.
    #[serde(default)]
    pub quality: Option<MeshQuality>,
}

impl ExportSpec {
    /// Exports `model` in every format as `name`, at the server's default quality.
    #[must_use]
    pub fn new(
        server: SolidcraftServer,
        run_dir: impl Into<PathBuf>,
        model: impl Into<PathBuf>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            server,
            run_dir: run_dir.into(),
            model: model.into(),
            name: name.into(),
            formats: all_formats(),
            quality: None,
        }
    }
}

/// Measures a design or model that is already in the run folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MeasureSpec {
    /// The server.
    pub server: SolidcraftServer,
    /// The run folder.
    pub run_dir: PathBuf,
    /// As [`ExportSpec::model`].
    pub model: PathBuf,
}

impl MeasureSpec {
    /// Measures `model`.
    #[must_use]
    pub fn new(
        server: SolidcraftServer,
        run_dir: impl Into<PathBuf>,
        model: impl Into<PathBuf>,
    ) -> Self {
        Self {
            server,
            run_dir: run_dir.into(),
            model: model.into(),
        }
    }
}

/// Renders a design or model that is already in the run folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RenderSpec {
    /// The server.
    pub server: SolidcraftServer,
    /// The run folder.
    pub run_dir: PathBuf,
    /// As [`ExportSpec::model`].
    pub model: PathBuf,
    /// File stem of the picture, `<name>.png`.
    pub name: String,
    /// View and size.
    #[serde(default)]
    pub preview: PreviewSettings,
}

impl RenderSpec {
    /// Renders `model` as `<name>.png` with the default view and size.
    #[must_use]
    pub fn new(
        server: SolidcraftServer,
        run_dir: impl Into<PathBuf>,
        model: impl Into<PathBuf>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            server,
            run_dir: run_dir.into(),
            model: model.into(),
            name: name.into(),
            preview: PreviewSettings::default(),
        }
    }
}

/// One tool of the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolInfo {
    /// Tool name.
    pub name: String,
    /// What it does.
    pub description: String,
    /// JSON Schema of its arguments.
    pub input_schema: Value,
}

/// What the server offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolList {
    /// The server's name.
    pub server_name: String,
    /// The server's version.
    pub server_version: String,
    /// Its tools.
    pub tools: Vec<ToolInfo>,
}

/// An axis-aligned box in millimetres.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BoundingBox {
    /// Lowest corner `[x, y, z]`.
    pub min: [f64; 3],
    /// Highest corner `[x, y, z]`.
    pub max: [f64; 3],
}

impl BoundingBox {
    /// Extent along x, y and z.
    #[must_use]
    pub fn size(&self) -> [f64; 3] {
        per_axis(self.max, self.min, |max, min| max - min)
    }

    /// The smallest box holding both.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            min: per_axis(self.min, other.min, f64::min),
            max: per_axis(self.max, other.max, f64::max),
        }
    }
}

fn per_axis(left: [f64; 3], right: [f64; 3], pick: fn(f64, f64) -> f64) -> [f64; 3] {
    let [left_x, left_y, left_z] = left;
    let [right_x, right_y, right_z] = right;
    [
        pick(left_x, right_x),
        pick(left_y, right_y),
        pick(left_z, right_z),
    ]
}

/// Measurements of one body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BodyMeasurement {
    /// Body name.
    pub name: String,
    /// Volume in mm³; absent for a body that encloses none.
    #[serde(default)]
    pub volume_mm3: Option<f64>,
    /// Surface area in mm².
    #[serde(default)]
    pub area_mm2: Option<f64>,
    /// Bounding box.
    pub bbox: BoundingBox,
    /// Centre of mass.
    #[serde(default)]
    pub center_of_mass: Option<[f64; 3]>,
    /// Whether the body is a closed solid.
    #[serde(default)]
    pub closed: bool,
    /// Number of faces (triangles, for a mesh body).
    #[serde(default)]
    pub faces: u64,
    /// Number of edges.
    #[serde(default)]
    pub edges: u64,
}

/// Measurements of a whole design.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Measurement {
    /// Every body. Never empty.
    pub bodies: Vec<BodyMeasurement>,
    /// Total volume of the closed bodies in mm³.
    pub volume_mm3: f64,
    /// Box around all bodies.
    pub bbox: BoundingBox,
}

/// A written export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ExportedFile {
    /// Its format.
    pub format: ExportFormat,
    /// Where it is.
    pub path: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
}

/// A rendered picture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Preview {
    /// The PNG file.
    pub path: PathBuf,
    /// Width in pixels, read from the file.
    pub width: u32,
    /// Height in pixels, read from the file.
    pub height: u32,
}

/// A built part.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BuiltPart {
    /// The run folder (canonical).
    pub run_dir: PathBuf,
    /// The saved design, which the export, measure and render operations can open.
    pub design: PathBuf,
    /// Commands run.
    pub commands: usize,
    /// The exports, in the order [`ExportFormat::ALL`] lists them.
    pub exports: Vec<ExportedFile>,
    /// Exact measurements of the design.
    pub measurement: Measurement,
    /// The picture, if one was asked for.
    pub preview: Option<Preview>,
}
