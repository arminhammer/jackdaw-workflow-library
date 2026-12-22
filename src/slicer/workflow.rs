//! The [`SliceModel`] workflow: an `rmcp` client of a slicer MCP server.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::time::error::Elapsed;

use jackdaw::prelude::*;
use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::ServiceError;
use rmcp::transport::TokioChildProcess;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::archive::{self, Estimate};
use super::guard::{self, GuardLevel};
use super::server::SliceArgs;

/// Extra time the server gets, beyond the slice timeout it enforces itself, to answer.
const ANSWER_GRACE: Duration = Duration::from_secs(5);

/// Errors returned by [`slice_model`] and [`SliceModel`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SlicerError {
    /// The [`SliceSpec`] is unusable; the server was not started.
    #[error("invalid slice specification: {0}")]
    InvalidInput(String),
    /// The server could not be started.
    #[error("could not start the slicer MCP server: {0}")]
    Start(String),
    /// The connection failed or the call timed out; retrying may succeed.
    #[error("retryable slicer error: {0}")]
    Retryable(String),
    /// The server answered with a protocol error or a tool result with `isError: true`.
    #[error("slicer tool failed: {0}")]
    Tool(String),
    /// The server reported success but its file is missing, unreadable or incomplete.
    #[error("unusable slicer output: {0}")]
    Output(String),
    /// The sliced G-code failed the printer's guards.
    #[error("sliced G-code rejected: {0}")]
    Rejected(String),
}

impl SlicerError {
    /// Converts this error into a [`TaskError`], preserving retryability.
    #[must_use]
    pub fn into_task_error(self) -> TaskError {
        let message = self.to_string();
        match self {
            Self::Retryable(_) => TaskError::retryable(message),
            Self::InvalidInput(_)
            | Self::Start(_)
            | Self::Tool(_)
            | Self::Output(_)
            | Self::Rejected(_) => TaskError::non_retryable(message),
        }
    }
}

/// How to start the MCP server (stdio transport).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ServerCommand {
    /// Program to run, for example `orca-mcp`.
    pub command: String,
    /// Its arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables. They are recorded in the workflow history: no secrets.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Name of the slicing tool.
    #[serde(default = "default_tool")]
    pub tool: String,
}

fn default_tool() -> String {
    "slice".to_owned()
}

impl ServerCommand {
    /// A server started as `command`, with the default `slice` tool.
    #[must_use]
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            tool: default_tool(),
        }
    }
}

/// What to slice and how.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SliceSpec {
    /// The slicer MCP server.
    pub server: ServerCommand,
    /// Model file: `.stl`, `.3mf`, `.step` or `.stp`.
    pub model: PathBuf,
    /// Destination, ending in `.gcode.3mf`. Replaced only by a slice that passes every check.
    pub output: PathBuf,
    /// Machine preset name, for example `Bambu Lab A1 mini 0.4 nozzle`.
    pub machine: String,
    /// Process preset name, for example `0.20mm Standard @BBL A1M`.
    pub process: String,
    /// Filament preset name, for example `Bambu PLA Basic @BBL A1M`.
    pub filament: String,
    /// AMS slot holding the filament, 1 to 4. Recorded in the file's metadata; the G-code itself
    /// is slot independent and the sender maps the slot.
    pub ams_slot: u8,
    /// Expected filament type (for example `PLA`); the server rejects a preset of another type.
    #[serde(default)]
    pub filament_type: Option<String>,
    /// Build plate type (for example `Textured PEI Plate`), which sets the bed temperature.
    #[serde(default)]
    pub bed_type: Option<String>,
    /// Maximum slicing time in seconds.
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
}

const fn default_timeout_s() -> u64 {
    600
}

impl SliceSpec {
    /// Slices `model` into `output` with the named presets, which hold the filament in `ams_slot`.
    #[must_use]
    pub fn new(
        server: ServerCommand,
        model: impl Into<PathBuf>,
        output: impl Into<PathBuf>,
        presets: (&str, &str, &str),
        ams_slot: u8,
    ) -> Self {
        let (machine, process, filament) = presets;
        Self {
            server,
            model: model.into(),
            output: output.into(),
            machine: machine.to_owned(),
            process: process.to_owned(),
            filament: filament.to_owned(),
            ams_slot,
            filament_type: None,
            bed_type: None,
            timeout_s: default_timeout_s(),
        }
    }
}

/// A slice that passed every check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SliceOutcome {
    /// The sliced `.gcode.3mf`.
    pub sliced_file: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
    /// Machine preset used.
    pub machine: String,
    /// Process preset used.
    pub process: String,
    /// Filament preset used.
    pub filament: String,
    /// AMS slot recorded in the file.
    pub ams_slot: u8,
    /// Print time and filament estimate read from the file.
    pub estimate: Estimate,
    /// Which G-code checks the file passed.
    pub guard: GuardLevel,
    /// Elapsed wall-clock seconds for this operation.
    pub seconds: f64,
}

fn validate(spec: &SliceSpec) -> Result<(), SlicerError> {
    let invalid = |m: String| Err(SlicerError::InvalidInput(m));
    if !(1..=4).contains(&spec.ams_slot) {
        return invalid(format!("AMS slot must be 1 to 4, got {}", spec.ams_slot));
    }
    let extension = spec
        .model
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(extension.as_deref(), Some("stl" | "3mf" | "step" | "stp")) {
        return invalid(format!(
            "unsupported model {} (use .stl, .3mf, .step or .stp)",
            spec.model.display()
        ));
    }
    if !spec.model.is_file() {
        return invalid(format!("model not found: {}", spec.model.display()));
    }
    let name = spec.output.file_name().and_then(|n| n.to_str());
    if !name.is_some_and(|n| n.ends_with(".gcode.3mf")) {
        return invalid(format!(
            "output must end in .gcode.3mf: {}",
            spec.output.display()
        ));
    }
    if spec.output == spec.model {
        return invalid("output must differ from the model".to_owned());
    }
    for (kind, preset) in [
        ("machine", &spec.machine),
        ("process", &spec.process),
        ("filament", &spec.filament),
    ] {
        if preset.trim().is_empty() {
            return invalid(format!("{kind} preset is empty"));
        }
    }
    if spec.timeout_s == 0 {
        return invalid("timeout_s must be at least 1".to_owned());
    }
    Ok(())
}

/// The text blocks of a tool result, for error messages.
fn result_text(result: &CallToolResult) -> String {
    let text: Vec<String> = result
        .content
        .iter()
        .filter_map(|block| serde_json::to_value(block).ok())
        .filter_map(|block| block.get("text")?.as_str().map(str::to_owned))
        .collect();
    if text.is_empty() {
        "(no message)".to_owned()
    } else {
        text.join("\n")
    }
}

/// Starts the server, calls the slicing tool once and stops the server.
async fn call_server(spec: &SliceSpec, output: &Path) -> Result<(), SlicerError> {
    let args = SliceArgs {
        model_path: spec.model.clone(),
        output_path: output.to_path_buf(),
        machine: spec.machine.clone(),
        process: spec.process.clone(),
        filament: spec.filament.clone(),
        ams_slot: spec.ams_slot,
        filament_type: spec.filament_type.clone(),
        bed_type: spec.bed_type.clone(),
        timeout_s: spec.timeout_s,
    };
    let Ok(serde_json::Value::Object(arguments)) = serde_json::to_value(args) else {
        return Err(SlicerError::InvalidInput(
            "paths must be valid UTF-8".to_owned(),
        ));
    };

    let mut command = tokio::process::Command::new(&spec.server.command);
    command.args(&spec.server.args).envs(&spec.server.env);
    let (transport, _) = TokioChildProcess::builder(command)
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| SlicerError::Start(format!("{}: {e}", spec.server.command)))?;

    let limit = Duration::from_secs(spec.timeout_s).saturating_add(ANSWER_GRACE);
    let started = Instant::now();
    let timed_out = |_: Elapsed| {
        SlicerError::Retryable(format!(
            "the slicer MCP call timed out after {}s",
            spec.timeout_s
        ))
    };
    let client = tokio::time::timeout(limit, ().serve(transport))
        .await
        .map_err(timed_out)?
        .map_err(|e| SlicerError::Retryable(format!("MCP initialize failed: {e}")))?;
    let request = CallToolRequestParams::new(spec.server.tool.clone()).with_arguments(arguments);
    let answer = tokio::time::timeout(
        limit.saturating_sub(started.elapsed()),
        client.call_tool(request),
    )
    .await;
    // Closing the transport lets the server stop its slicer before it is killed.
    drop(client.cancel().await);

    let result = answer.map_err(timed_out)?.map_err(|e| {
        if matches!(e, ServiceError::McpError(_)) {
            SlicerError::Tool(e.to_string())
        } else {
            SlicerError::Retryable(format!("MCP call failed: {e}"))
        }
    })?;
    if result.is_error == Some(true) {
        return Err(SlicerError::Tool(format!(
            "tool `{}` returned isError: {}",
            spec.server.tool,
            result_text(&result)
        )));
    }
    Ok(())
}

/// Reads the file back and applies every check to it.
fn verify(path: &Path, machine: &str, ams_slot: u8) -> Result<(Estimate, GuardLevel), SlicerError> {
    if !path.is_file() {
        return Err(SlicerError::Output(
            "the server reported success but wrote no file".to_owned(),
        ));
    }
    let sliced = archive::read(path).map_err(SlicerError::Output)?;
    let level = GuardLevel::detect(machine, &sliced.gcode);
    let problems = guard::check_gcode(&sliced.gcode, level);
    if !problems.is_empty() {
        return Err(SlicerError::Rejected(problems.join("; ")));
    }
    if sliced.filament_ids != [u32::from(ams_slot)] {
        return Err(SlicerError::Output(format!(
            "the file records filament ids {:?}, not the requested AMS slot {ams_slot}",
            sliced.filament_ids
        )));
    }
    Ok((sliced.estimate, level))
}

/// Slices `spec.model` through the MCP server and checks the result.
///
/// The server writes into a temporary directory beside `spec.output`; the file is moved into place
/// only if it passes, so a failure never leaves a bad file behind or replaces a good one.
///
/// # Errors
///
/// Returns [`SlicerError`]: bad input, a server that cannot be started, a transport failure or
/// timeout, a tool result with `isError`, unusable output, or G-code failing the guards.
pub async fn slice_model(spec: &SliceSpec) -> Result<SliceOutcome, SlicerError> {
    let started = Instant::now();
    let mut spec = spec.clone();
    spec.model = std::path::absolute(&spec.model)
        .map_err(|e| SlicerError::InvalidInput(format!("model path: {e}")))?;
    spec.output = std::path::absolute(&spec.output)
        .map_err(|e| SlicerError::InvalidInput(format!("output path: {e}")))?;
    validate(&spec)?;

    let io = |what: &str, e: std::io::Error| SlicerError::Retryable(format!("{what}: {e}"));
    let parent = spec
        .output
        .parent()
        .ok_or_else(|| SlicerError::InvalidInput("output has no parent directory".to_owned()))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| io("creating the output directory", e))?;
    let staging = tempfile::Builder::new()
        .prefix(".slice-")
        .tempdir_in(parent)
        .map_err(|e| io("creating a staging directory", e))?;
    let staged = staging.path().join("sliced.gcode.3mf");

    call_server(&spec, &staged).await?;

    let (path, machine, slot) = (staged.clone(), spec.machine.clone(), spec.ams_slot);
    let (estimate, guard) = tokio::task::spawn_blocking(move || verify(&path, &machine, slot))
        .await
        .map_err(|e| SlicerError::Retryable(format!("checking the sliced file: {e}")))??;
    tokio::fs::rename(&staged, &spec.output)
        .await
        .map_err(|e| io("moving the sliced file into place", e))?;
    let bytes = tokio::fs::metadata(&spec.output)
        .await
        .map_err(|e| io("reading the sliced file", e))?
        .len();

    Ok(SliceOutcome {
        sliced_file: spec.output,
        bytes,
        machine: spec.machine,
        process: spec.process,
        filament: spec.filament,
        ams_slot: spec.ams_slot,
        estimate,
        guard,
        seconds: started.elapsed().as_secs_f64(),
    })
}

pub use tasks::SliceModelTask;

mod tasks {
    #![expect(
        clippy::exhaustive_structs,
        reason = "the #[task] macro generates an exhaustive unit struct"
    )]
    #![expect(
        unreachable_pub,
        reason = "the #[task] macro gives the generated struct the function's visibility"
    )]
    use super::{SliceOutcome, SliceSpec, SlicerError, slice_model};
    use jackdaw::prelude::*;

    /// Jackdaw task that executes [`slice_model`].
    ///
    /// # Errors
    ///
    /// Returns a [`TaskError`] (retryable or non-retryable) if slicing fails.
    #[task(name = "jwl.slice_model")]
    pub async fn slice_model_task(spec: SliceSpec) -> Result<SliceOutcome, TaskError> {
        slice_model(&spec)
            .await
            .map_err(SlicerError::into_task_error)
    }
}

/// Durable Jackdaw workflow that slices one model through a slicer MCP server.
#[workflow(namespace = "jwl", name = "slice-model", version = "1.0.0")]
#[derive(Debug)]
#[non_exhaustive]
pub struct SliceModel;

mod workflow_impls {
    #![expect(missing_docs, reason = "workflow macros generate undocumented items")]
    #![expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the #[workflow_methods] macro fixes the `run` signature"
    )]
    use super::{SliceModel, SliceModelTask, SliceOutcome, SliceSpec};
    use jackdaw::prelude::*;

    #[workflow_methods]
    impl SliceModel {
        /// Runs [`SliceModelTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: SliceSpec,
        ) -> WorkflowResult<SliceOutcome> {
            ctx.call(SliceModelTask, &spec).await
        }
    }
}

/// Registers all `slicer` tasks and workflows onto `builder`.
#[must_use]
pub fn register(builder: EngineBuilder) -> EngineBuilder {
    builder.task(SliceModelTask).workflow::<SliceModel>()
}
