//! An `rmcp` client of `solidcraft-cli mcp`, confined to one run folder.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RunningService, ServiceError};
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceExt as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;
use tokio::time::error::Elapsed;

use super::error::SolidcraftError;

/// How `solidcraft-cli` treats command parameters it does not know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ParamCheck {
    /// Ignore them. A misspelt parameter then silently does nothing.
    Off,
    /// Report them on the server's stderr.
    Warn,
    /// Fail the step.
    #[default]
    Strict,
}

impl ParamCheck {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Strict => "strict",
        }
    }
}

/// The configured `SolidCraft` MCP server.
///
/// It is started once per task as
/// `<binary> <launch_args> mcp --headless --require-allow-path --allow-path <run folder> --param-check <mode>`,
/// with the run folder as its working directory. Nothing in a request can widen that file access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SolidcraftServer {
    /// Path of `solidcraft-cli` (see `scripts/install-solidcraft.sh`).
    pub binary: PathBuf,
    /// Arguments before `mcp`, for wrappers such as `flatpak-spawn`.
    #[serde(default)]
    pub launch_args: Vec<String>,
    /// Extra environment variables. They are recorded in the workflow history: no secrets.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Treatment of unknown command parameters.
    #[serde(default)]
    pub param_check: ParamCheck,
    /// Limit for one task: starting the server and every call it makes.
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
}

const fn default_timeout_s() -> u64 {
    120
}

impl SolidcraftServer {
    /// The server at `binary`, with strict parameter checks and a 120 second limit.
    #[must_use]
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            launch_args: Vec::new(),
            env: BTreeMap::new(),
            param_check: ParamCheck::default(),
            timeout_s: default_timeout_s(),
        }
    }

    fn arguments(&self, run_dir: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = self.launch_args.iter().map(OsString::from).collect();
        for arg in ["mcp", "--headless", "--require-allow-path", "--allow-path"] {
            args.push(arg.into());
        }
        args.push(run_dir.into());
        args.push("--param-check".into());
        args.push(self.param_check.as_str().into());
        args
    }
}

/// A running server and the time left to use it.
pub(crate) struct Session {
    client: RunningService<RoleClient, ()>,
    deadline: Instant,
    timeout_s: u64,
}

impl Session {
    /// Starts the server confined to `run_dir`, which must be absolute and exist.
    pub(crate) async fn start(
        server: &SolidcraftServer,
        run_dir: &Path,
    ) -> Result<Self, SolidcraftError> {
        if server.timeout_s == 0 {
            return Err(SolidcraftError::invalid("timeout_s must be at least 1"));
        }
        // A relative program path would otherwise resolve against the run folder.
        let program = if server.binary.components().count() > 1 {
            std::path::absolute(&server.binary)
                .map_err(|e| SolidcraftError::invalid(format!("binary path: {e}")))?
        } else {
            server.binary.clone()
        };
        let mut command = tokio::process::Command::new(&program);
        command
            .args(server.arguments(run_dir))
            .envs(&server.env)
            .current_dir(run_dir)
            .kill_on_drop(true);
        let (transport, _) = TokioChildProcess::builder(command)
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| SolidcraftError::Start {
                binary: server.binary.display().to_string(),
                message: e.to_string(),
            })?;
        let timeout = Duration::from_secs(server.timeout_s);
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| SolidcraftError::invalid("timeout_s is too large"))?;
        let client = tokio::time::timeout_at(deadline, ().serve(transport))
            .await
            .map_err(timed_out("initialize", server.timeout_s))?
            .map_err(|e| SolidcraftError::Connection {
                operation: "initialize".to_owned(),
                message: e.to_string(),
            })?;
        Ok(Self {
            client,
            deadline,
            timeout_s: server.timeout_s,
        })
    }

    /// Name and version the server gave when it was initialized.
    pub(crate) fn server_info(&self) -> (String, String) {
        self.client
            .peer_info()
            .map_or_else(Default::default, |info| {
                let info = serde_json::to_value(&*info).unwrap_or_default();
                let text = |key: &str| {
                    info.pointer(&format!("/serverInfo/{key}"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                };
                (text("name"), text("version"))
            })
    }

    async fn within<T>(
        &self,
        operation: &str,
        request: impl Future<Output = Result<T, ServiceError>>,
    ) -> Result<T, SolidcraftError> {
        tokio::time::timeout_at(self.deadline, request)
            .await
            .map_err(timed_out(operation, self.timeout_s))?
            .map_err(|e| {
                if let ServiceError::McpError(data) = e {
                    SolidcraftError::Protocol {
                        tool: operation.to_owned(),
                        rpc_code: data.code.0,
                        message: data.message.into_owned(),
                    }
                } else {
                    SolidcraftError::Connection {
                        operation: operation.to_owned(),
                        message: e.to_string(),
                    }
                }
            })
    }

    /// Every tool the server offers.
    pub(crate) async fn list_tools(&self) -> Result<Vec<rmcp::model::Tool>, SolidcraftError> {
        self.within("tools/list", self.client.list_all_tools())
            .await
    }

    /// Calls `tool` and returns the JSON object it answered with. `isError` is a typed failure.
    pub(crate) async fn call(
        &self,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, SolidcraftError> {
        let Value::Object(arguments) = arguments else {
            return Err(SolidcraftError::invalid(format!(
                "arguments of `{tool}` must be an object"
            )));
        };
        let request = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
        let result = self.within(tool, self.client.call_tool(request)).await?;
        interpret(tool, &result)
    }

    /// Stops the server.
    pub(crate) async fn close(self) {
        // The outcome of the work is already decided; a failing shutdown does not change it.
        drop(self.client.cancel().await);
    }
}

/// The error of `operation` not finishing within `timeout_s`.
fn timed_out(operation: &str, timeout_s: u64) -> impl FnOnce(Elapsed) -> SolidcraftError {
    let operation = operation.to_owned();
    move |_| SolidcraftError::Timeout {
        operation,
        timeout_s,
    }
}

/// The text blocks of a tool result.
fn texts(result: &CallToolResult) -> Vec<String> {
    result
        .content
        .iter()
        .filter_map(|block| serde_json::to_value(block).ok())
        .filter_map(|block| block.get("text")?.as_str().map(str::to_owned))
        .collect()
}

/// A failed `batch` step, as `SolidCraft` reports it.
#[derive(Deserialize)]
struct FailedBatch {
    failed: FailedStep,
    #[serde(default)]
    completed: usize,
    #[serde(default)]
    rolled_back: bool,
}

#[derive(Deserialize)]
struct FailedStep {
    index: usize,
    command: String,
    error: String,
}

/// `SolidCraft` puts its answer in a text block as JSON; errors are that or plain text.
fn interpret(tool: &str, result: &CallToolResult) -> Result<Value, SolidcraftError> {
    let texts = texts(result);
    let json = result.structured_content.clone().or_else(|| {
        texts
            .iter()
            .find_map(|text| serde_json::from_str::<Value>(text).ok())
            .filter(Value::is_object)
    });
    let failed_flag = result.is_error == Some(true)
        || json
            .as_ref()
            .is_some_and(|v| v.get("ok") == Some(&Value::Bool(false)));
    if failed_flag {
        if let Some(batch) = json.and_then(|v| serde_json::from_value::<FailedBatch>(v).ok()) {
            return Err(SolidcraftError::Step {
                step: batch.failed.index,
                command: batch.failed.command,
                message: batch.failed.error,
                completed: batch.completed,
                rolled_back: batch.rolled_back,
            });
        }
        let message = if texts.is_empty() {
            "(no message)".to_owned()
        } else {
            texts.join("\n")
        };
        return Err(SolidcraftError::Tool {
            tool: tool.to_owned(),
            message,
        });
    }
    json.ok_or_else(|| SolidcraftError::output(tool, "the answer is not a JSON object"))
}
