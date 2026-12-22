//! Typed failures, and how they cross the workflow boundary.

use jackdaw::prelude::{Fault, TaskError, error_types};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Prefix of the [`Fault::title`] of every failure of this module.
const TITLE_PREFIX: &str = "solidcraft.";

/// Why a `SolidCraft` operation failed.
///
/// The variants are meant to be acted on: an agent fixes its script after a [`Step`](Self::Step),
/// its request after [`InvalidInput`](Self::InvalidInput), and its configuration after
/// [`Start`](Self::Start). Through a workflow the error arrives as a [`Fault`] whose `detail` is
/// this value as JSON (tagged by `code`); [`from_fault`](Self::from_fault) decodes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[serde(tag = "code", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SolidcraftError {
    /// The request is unusable; nothing was run.
    #[error("invalid request: {message}")]
    InvalidInput {
        /// What is wrong.
        message: String,
    },
    /// The configured binary could not be started.
    #[error("could not start the SolidCraft MCP server `{binary}`: {message}")]
    Start {
        /// The configured binary.
        binary: String,
        /// The operating system's reason.
        message: String,
    },
    /// The server did not finish in time and was stopped.
    #[error("the SolidCraft MCP server timed out after {timeout_s}s during `{operation}`")]
    Timeout {
        /// The MCP request that was running.
        operation: String,
        /// The configured limit in seconds.
        timeout_s: u64,
    },
    /// The connection to the server failed, for example because it exited.
    #[error("lost the SolidCraft MCP server during `{operation}`: {message}")]
    Connection {
        /// The MCP request that was running.
        operation: String,
        /// The transport's reason.
        message: String,
    },
    /// The server refused the request itself (a JSON-RPC error), for example an unknown tool.
    #[error("`{tool}` was refused (JSON-RPC {rpc_code}): {message}")]
    Protocol {
        /// The tool or request.
        tool: String,
        /// The JSON-RPC error code.
        rpc_code: i32,
        /// The server's message.
        message: String,
    },
    /// A tool answered with `isError: true`.
    #[error("tool `{tool}` returned isError: {message}")]
    Tool {
        /// The tool.
        tool: String,
        /// The server's message.
        message: String,
    },
    /// A command of the script failed. The server rolled the earlier steps back.
    #[error("script step {step} (`{command}`) failed: {message}")]
    Step {
        /// Index of the failing command in the script, from 0.
        step: usize,
        /// Its command id.
        command: String,
        /// The server's message, which often names the bad parameter or suggests a command.
        message: String,
        /// Commands that ran before it.
        completed: usize,
        /// Whether the server undid them.
        rolled_back: bool,
    },
    /// There are no bodies to measure or export.
    #[error("the design has no bodies: nothing to measure or export")]
    EmptyDesign,
    /// The server reported success but its answer or file is unusable.
    #[error("unusable output of `{tool}`: {message}")]
    Output {
        /// The tool.
        tool: String,
        /// What is wrong.
        message: String,
    },
    /// A local file operation failed.
    #[error("{message}")]
    Io {
        /// What failed and why.
        message: String,
    },
}

impl SolidcraftError {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
        }
    }

    pub(crate) fn output(tool: &str, message: impl Into<String>) -> Self {
        Self::Output {
            tool: tool.to_owned(),
            message: message.into(),
        }
    }

    /// A stable identifier of the variant, equal to the JSON `code`.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput { .. } => "invalid_input",
            Self::Start { .. } => "start",
            Self::Timeout { .. } => "timeout",
            Self::Connection { .. } => "connection",
            Self::Protocol { .. } => "protocol",
            Self::Tool { .. } => "tool",
            Self::Step { .. } => "step",
            Self::EmptyDesign => "empty_design",
            Self::Output { .. } => "output",
            Self::Io { .. } => "io",
        }
    }

    /// Whether running the same request again may succeed.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout { .. } | Self::Connection { .. } | Self::Io { .. } => true,
            Self::InvalidInput { .. }
            | Self::Start { .. }
            | Self::Protocol { .. }
            | Self::Tool { .. }
            | Self::Step { .. }
            | Self::EmptyDesign
            | Self::Output { .. } => false,
        }
    }

    const fn fault_kind(&self) -> &'static str {
        match self {
            Self::InvalidInput { .. } | Self::EmptyDesign => error_types::VALIDATION,
            Self::Start { .. } => error_types::CONFIGURATION,
            Self::Timeout { .. } => error_types::TIMEOUT,
            Self::Connection { .. } | Self::Protocol { .. } => error_types::COMMUNICATION,
            Self::Tool { .. } | Self::Step { .. } | Self::Output { .. } | Self::Io { .. } => {
                error_types::RUNTIME
            }
        }
    }

    /// Converts this error into a [`TaskError`] carrying it as JSON, preserving retryability.
    #[must_use]
    pub fn into_task_error(self) -> TaskError {
        // The variants hold only strings, numbers and booleans, so this cannot fail in practice.
        let detail = serde_json::to_string(&self).unwrap_or_else(|_| self.to_string());
        let error = TaskError::fault(self.fault_kind())
            .title(format!("{TITLE_PREFIX}{}", self.code()))
            .detail(detail);
        if self.is_retryable() {
            error.retry()
        } else {
            error
        }
    }

    /// The typed failure inside a workflow's [`Fault`], if this module raised it.
    #[must_use]
    pub fn from_fault(fault: &Fault) -> Option<Self> {
        if !fault.title.as_deref()?.starts_with(TITLE_PREFIX) {
            return None;
        }
        serde_json::from_str(fault.detail.as_deref()?).ok()
    }
}
