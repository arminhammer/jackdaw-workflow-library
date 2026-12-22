//! The `orca-mcp` server: one MCP tool, `slice`, wrapping the `OrcaSlicer` CLI.
//!
//! The slicer program and preset directories are fixed when the server starts; tool arguments can
//! never choose what is executed. The server only slices: it has no printer tools.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::error::Elapsed;

use super::archive::{self, SliceInfoPatch};
use super::guard::{self, GuardLevel};
use super::presets::{Kind, Presets, first_string};

/// Arguments of the `slice` tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SliceArgs {
    /// Absolute path of the model (`.stl`, `.3mf`, `.step`, `.stp`).
    pub model_path: PathBuf,
    /// Absolute path the sliced `.gcode.3mf` must be written to.
    pub output_path: PathBuf,
    /// Machine preset name.
    pub machine: String,
    /// Process preset name.
    pub process: String,
    /// Filament preset name.
    pub filament: String,
    /// AMS slot, 1 to 4.
    pub ams_slot: u8,
    /// Expected filament type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filament_type: Option<String>,
    /// Build plate type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bed_type: Option<String>,
    /// Maximum slicing time in seconds.
    pub timeout_s: u64,
}

/// The A1 mini's stock plate. Without a plate type the CLI assumes "Cool Plate", which heats a
/// PLA bed to only 35 °C.
const A1_MINI_BED: &str = "Textured PEI Plate";
const LOG_TAIL: usize = 2000;

/// The server: how to run the slicer and where its presets are.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OrcaServer {
    /// `OrcaSlicer` program, followed by any fixed leading arguments (for a wrapper such as
    /// `flatpak run <app>`).
    pub slicer: Vec<String>,
    /// Preset directories.
    pub presets: Presets,
}

impl OrcaServer {
    /// A server that runs `slicer` (the program and its fixed leading arguments) on `presets`.
    #[must_use]
    pub const fn new(slicer: Vec<String>, presets: Presets) -> Self {
        Self { slicer, presets }
    }
}

/// Resolved presets on disk, ready for the slicer.
struct Prepared {
    settings: String,
    filament_file: PathBuf,
    bed_type: Option<String>,
    patch: SliceInfoPatch,
}

/// The error of a slicer run that did not finish within `timeout_s`.
fn timed_out(timeout_s: u64) -> impl FnOnce(Elapsed) -> String {
    move |_| format!("the slicer timed out after {timeout_s}s")
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let skip = text.chars().count().saturating_sub(LOG_TAIL);
    text.chars()
        .skip(skip)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn write_json(path: &Path, value: &serde_json::Map<String, Value>) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))
}

fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("path is not UTF-8: {}", path.display()))
}

impl OrcaServer {
    /// Writes the three resolved presets into `work` and notes what the output needs.
    fn prepare(&self, args: &SliceArgs, work: &Path) -> Result<Prepared, String> {
        let machine = self.presets.flatten(Kind::Machine, &args.machine)?;
        let mut process = self.presets.flatten(Kind::Process, &args.process)?;
        let filament = self.presets.flatten(Kind::Filament, &args.filament)?;

        let preset_type = first_string(&filament, "filament_type").map(str::to_ascii_uppercase);
        if let (Some(wanted), Some(found)) = (&args.filament_type, &preset_type)
            && !wanted.eq_ignore_ascii_case(found)
        {
            return Err(format!(
                "filament type mismatch: asked for {wanted} but preset {:?} is {found}",
                args.filament
            ));
        }
        let bed_type = args.bed_type.clone().or_else(|| {
            args.machine
                .contains("A1 mini")
                .then(|| A1_MINI_BED.to_owned())
        });
        if let Some(bed) = &bed_type {
            process.insert("curr_bed_type".to_owned(), Value::from(bed.as_str()));
        }

        let machine_file = work.join("machine.json");
        let process_file = work.join("process.json");
        let filament_file = work.join("filament.json");
        write_json(&machine_file, &machine)?;
        write_json(&process_file, &process)?;
        write_json(&filament_file, &filament)?;
        Ok(Prepared {
            settings: format!("{};{}", utf8(&machine_file)?, utf8(&process_file)?),
            filament_file,
            bed_type,
            patch: SliceInfoPatch {
                ams_slot: args.ams_slot,
                tray_info_idx: filament
                    .get("filament_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                filament_type: preset_type,
                printer_model_id: self.presets.printer_model_id(&machine),
            },
        })
    }

    /// Runs the slicer in `work` and returns the file it exported.
    async fn run_slicer(
        &self,
        args: &SliceArgs,
        prepared: &Prepared,
        work: &Path,
    ) -> Result<PathBuf, String> {
        let (program, leading) = self
            .slicer
            .split_first()
            .ok_or("no slicer program configured")?;
        let data = work.join("data");
        let results = work.join("result");
        for dir in [&data, &results] {
            std::fs::create_dir(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        }
        let name = "sliced.gcode.3mf";
        let mut command = tokio::process::Command::new(program);
        command
            .args(leading)
            .args(["--datadir", utf8(&data)?])
            .args(["--arrange", "1", "--orient", "0", "--ensure-on-bed"])
            .args(["--load-settings", &prepared.settings])
            .args(["--load-filaments", utf8(&prepared.filament_file)?])
            .args(["--slice", "0"])
            .args(["--outputdir", utf8(&results)?])
            .args(["--export-3mf", name])
            .arg(&args.model_path)
            .current_dir(work)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let run =
            tokio::time::timeout(Duration::from_secs(args.timeout_s.max(1)), command.output())
                .await
                .map_err(timed_out(args.timeout_s))?
                .map_err(|e| format!("could not run the slicer {program}: {e}"))?;
        let produced = results.join(name);
        if run.status.success() && produced.is_file() {
            return Ok(produced);
        }
        // On Linux the CLI also records its reason in result.json.
        let reason = std::fs::read(results.join("result.json")).unwrap_or_default();
        let output = if produced.is_file() {
            "written"
        } else {
            "missing"
        };
        Err(format!(
            "slicer failed ({}, output {output}): {}\n{}\n{}",
            run.status,
            tail(&reason),
            tail(&run.stdout),
            tail(&run.stderr),
        ))
    }

    /// Slices according to `args` and writes the checked file to `args.output_path`.
    ///
    /// # Errors
    ///
    /// Returns a message (the tool's `isError` text) if the arguments or presets are unusable, the
    /// slicer fails or times out, or its output fails the G-code guards.
    pub async fn slice(&self, args: &SliceArgs) -> Result<Value, String> {
        if !(1..=4).contains(&args.ams_slot) {
            return Err(format!("AMS slot must be 1 to 4, got {}", args.ams_slot));
        }
        if !args.model_path.is_absolute() || !args.output_path.is_absolute() {
            return Err("model_path and output_path must be absolute".to_owned());
        }
        if !args.model_path.is_file() {
            return Err(format!("model not found: {}", args.model_path.display()));
        }
        let parent = args
            .output_path
            .parent()
            .ok_or("output_path has no parent directory")?;
        // Beside the output, not in /tmp, which sandboxed slicers often cannot see.
        let work = tempfile::Builder::new()
            .prefix(".orca-mcp-")
            .tempdir_in(parent)
            .map_err(|e| format!("creating a work directory: {e}"))?;
        let prepared = self.prepare(args, work.path())?;
        let produced = self.run_slicer(args, &prepared, work.path()).await?;

        let checked = work.path().join("checked.gcode.3mf");
        archive::patch(&produced, &checked, &prepared.patch)?;
        let sliced = archive::read(&checked)?;
        let level = GuardLevel::detect(&args.machine, &sliced.gcode);
        let problems = guard::check_gcode(&sliced.gcode, level);
        if !problems.is_empty() {
            return Err(format!("sliced G-code rejected: {}", problems.join("; ")));
        }
        std::fs::rename(&checked, &args.output_path)
            .map_err(|e| format!("writing {}: {e}", args.output_path.display()))?;
        Ok(json!({
            "sliced_file": args.output_path,
            "estimate": sliced.estimate,
            "guard": level,
            "bed_type": prepared.bed_type,
        }))
    }

    /// Serves MCP over stdin/stdout until the client disconnects.
    ///
    /// # Errors
    ///
    /// Returns a message if the MCP handshake or the connection fails.
    pub async fn serve_stdio(self) -> Result<(), String> {
        let service = self
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| format!("MCP initialize failed: {e}"))?;
        service.waiting().await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn slice_tool() -> Tool {
    let text = json!({ "type": "string" });
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["model_path", "output_path", "machine", "process", "filament", "ams_slot", "timeout_s"],
        "properties": {
            "model_path": text, "output_path": text,
            "machine": text, "process": text, "filament": text,
            "ams_slot": { "type": "integer", "minimum": 1, "maximum": 4 },
            "filament_type": text, "bed_type": text,
            "timeout_s": { "type": "integer", "minimum": 1 }
        }
    });
    let Value::Object(schema) = schema else {
        return Tool::new("slice", "Slice a model", Arc::default());
    };
    Tool::new(
        "slice",
        "Slice a 3D model with OrcaSlicer into a checked .gcode.3mf. Never talks to a printer.",
        Arc::new(schema),
    )
}

impl ServerHandler for OrcaServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("orca-mcp", env!("CARGO_PKG_VERSION")))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        std::future::ready(Ok(ListToolsResult::with_all_items(vec![slice_tool()])))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "slice" {
            return Err(ErrorData::invalid_params(
                format!("unknown tool: {}", request.name),
                None,
            ));
        }
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let args: SliceArgs = serde_json::from_value(arguments)
            .map_err(|e| ErrorData::invalid_params(format!("invalid arguments: {e}"), None))?;
        // Dropping the slice on cancellation kills the slicer process.
        let outcome = tokio::select! {
            outcome = self.slice(&args) => outcome,
            () = context.ct.cancelled() => Err("cancelled".to_owned()),
        };
        let result = match outcome {
            Ok(value) => CallToolResult::structured(value),
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
        };
        Ok(result.into())
    }
}
