//! Core download implementation and Jackdaw tasks/workflows for `fetch`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gosh_dl::protocol::ExpectedChecksum;
use gosh_dl::{DownloadEngine, DownloadEvent, DownloadOptions, EngineConfig};
use jackdaw::prelude::*;
use serde::{Deserialize, Serialize};

use super::headers;
use crate::error::{canonical_error, discard, with_cause};

#[derive(Debug)]
pub(crate) enum ErrorKind {
    Invalid(String),
    Retryable(String),
    Fatal(String),
}

impl std::fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(what) => write!(f, "invalid fetch specification: {what}"),
            Self::Retryable(what) => write!(f, "retryable fetch error: {what}"),
            Self::Fatal(what) => write!(f, "fetch failed: {what}"),
        }
    }
}

canonical_error!(
    /// The error returned by [`fetch_file`] and [`FetchFile`].
    FetchError,
    ErrorKind
);
with_cause!(FetchError, ErrorKind);

impl FetchError {
    /// The [`FetchSpec`] itself is wrong, so no retry can succeed.
    #[must_use]
    pub const fn is_invalid_input(&self) -> bool {
        matches!(self.kind, ErrorKind::Invalid(_))
    }

    /// A transient network or I/O failure: retrying may succeed.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self.kind, ErrorKind::Retryable(_))
    }

    /// Converts this error into a [`TaskError`], preserving retryability.
    #[must_use]
    pub fn into_task_error(self) -> TaskError {
        if self.is_retryable() {
            TaskError::retryable(self)
        } else {
            TaskError::non_retryable(self)
        }
    }
}

impl FetchError {
    pub(super) fn invalid(what: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid(what.into()))
    }

    pub(super) fn retryable(what: impl Into<String>) -> Self {
        Self::new(ErrorKind::Retryable(what.into()))
    }

    pub(super) fn fatal(what: impl Into<String>) -> Self {
        Self::new(ErrorKind::Fatal(what.into()))
    }

    pub(super) fn retryable_because(
        what: impl Into<String>,
        cause: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::caused_by(ErrorKind::Retryable(what.into()), cause)
    }

    /// The description, without the kind's prefix.
    pub(super) fn what(&self) -> &str {
        match &self.kind {
            ErrorKind::Invalid(what) | ErrorKind::Retryable(what) | ErrorKind::Fatal(what) => what,
        }
    }
}

/// Wraps an I/O failure on `path` as a retryable error.
fn retry_io(action: &str, path: &Path) -> impl FnOnce(std::io::Error) -> FetchError {
    let what = format!("{action} {}", path.display());
    |e| FetchError::caused_by(ErrorKind::Retryable(what), e)
}

impl From<gosh_dl::EngineError> for FetchError {
    fn from(e: gosh_dl::EngineError) -> Self {
        Self::caused_by(ErrorKind::Retryable("download engine".into()), e)
    }
}

/// Specification for fetching a single file from one or more sources.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FetchSpec {
    /// Source URIs: `http(s)://` URLs (primary first, additional entries used as fallback/striped
    /// mirrors), or a single `file://` URI or local filesystem path.
    pub sources: Vec<String>,
    /// Destination file path.
    pub dest: PathBuf,
    /// Optional expected lowercase hex SHA-256 digest.
    #[serde(default)]
    pub sha256: Option<String>,
    /// Maximum time allowed for the transfer in seconds.
    #[serde(default = "default_timeout_s")]
    pub timeout_s: f64,
    /// Optional HTTP `User-Agent` header.
    #[serde(default)]
    pub user_agent: Option<String>,
    /// Whether to re-fetch even if `dest` already exists.
    #[serde(default)]
    pub overwrite: bool,
    /// Maximum concurrent HTTP connections. `None` or `1` (the default) downloads in one stream,
    /// which a later call resumes after an interruption. More than `1` downloads a large file in
    /// segments over several connections; an interrupted segmented download starts over.
    #[serde(default)]
    pub max_connections: Option<usize>,
    /// Request headers whose values are read from environment variables, such as an API key.
    ///
    /// They are sent only to the origin (scheme, host and port) of the first source: a mirror or
    /// redirect target anywhere else is asked without them. With headers, a download is always one
    /// resumable stream, whatever `max_connections` says.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<EnvHeader>,
}

/// A request header whose value is read from an environment variable when the request is made.
///
/// Only the variable's name is part of a [`FetchSpec`], so the value never reaches workflow
/// inputs or journals.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EnvHeader {
    /// Header name, such as `api_key`.
    pub name: String,
    /// Name of the environment variable that holds the header's value.
    pub env: String,
}

const fn default_timeout_s() -> f64 {
    300.0
}

impl FetchSpec {
    /// Creates a [`FetchSpec`] for a single source URI and destination path.
    #[must_use]
    pub fn new(source: impl Into<String>, dest: impl Into<PathBuf>) -> Self {
        Self {
            sources: vec![source.into()],
            dest: dest.into(),
            sha256: None,
            timeout_s: default_timeout_s(),
            user_agent: None,
            overwrite: false,
            max_connections: None,
            headers: Vec::new(),
        }
    }

    /// Adds mirror URLs to use alongside the primary source.
    #[must_use]
    pub fn with_mirrors(mut self, mirrors: impl IntoIterator<Item = String>) -> Self {
        self.sources.extend(mirrors);
        self
    }

    /// Adds a request header named `name`, with the value of the environment variable `env`.
    #[must_use]
    pub fn with_env_header(mut self, name: impl Into<String>, env: impl Into<String>) -> Self {
        self.headers.push(EnvHeader {
            name: name.into(),
            env: env.into(),
        });
        self
    }

    /// Sets an expected SHA-256 hex digest for post-download verification.
    #[must_use]
    pub fn with_sha256(mut self, sha256: impl Into<String>) -> Self {
        self.sha256 = Some(sha256.into());
        self
    }
}

/// Result of a completed [`FetchFile`] operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Fetched {
    /// Source URIs configured for the fetch.
    pub sources: Vec<String>,
    /// Destination path where the file now resides.
    pub path: PathBuf,
    /// File size in bytes.
    pub bytes: u64,
    /// `true` if `dest` already existed and was reused without transferring.
    pub skipped: bool,
    /// Elapsed wall-clock seconds for this operation.
    pub seconds: f64,
}

fn local_path(uri: &str) -> Option<PathBuf> {
    if let Some(rest) = uri.strip_prefix("file://") {
        return Some(PathBuf::from(rest));
    }
    if uri.starts_with("http://") || uri.starts_with("https://") {
        None
    } else {
        Some(PathBuf::from(uri))
    }
}

pub(super) fn part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

async fn copy_local(src: &Path, dest: &Path) -> Result<u64, FetchError> {
    let part = part_path(dest);
    let bytes = tokio::fs::copy(src, &part).await.map_err(|e| {
        let what = format!("copying {}", src.display());
        FetchError::caused_by(ErrorKind::Fatal(what), e)
    })?;
    if let Err(e) = tokio::fs::rename(&part, dest).await {
        discard(&part);
        return Err(retry_io("moving into place", dest)(e));
    }
    Ok(bytes)
}

/// Why one transfer failed.
pub(super) enum Failure {
    /// The bytes on disk cannot be carried on from: they fail the checksum, or the server has
    /// nothing past their end.
    BadPartial(FetchError),
    /// Anything else; a partial download is kept for the next call.
    Other(FetchError),
}

impl Failure {
    fn from_event(error: String, retryable: bool) -> Self {
        let bad_partial = error.contains("Checksum verification failed")
            || error.contains("416 Range Not Satisfiable");
        let err = if retryable {
            FetchError::retryable(error)
        } else {
            FetchError::fatal(error)
        };
        if bad_partial {
            Self::BadPartial(err)
        } else {
            Self::Other(err)
        }
    }
}

async fn download_http(
    spec: &FetchSpec,
    primary: &str,
    mirrors: &[String],
) -> Result<u64, FetchError> {
    // Joining gives a bare file name the parent "." and leaves absolute paths alone.
    let dest = Path::new(".").join(&spec.dest);
    let parent = dest.parent().unwrap_or(&dest);
    let file_name = spec
        .dest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| {
            FetchError::invalid(format!(
                "destination has no file name: {}",
                spec.dest.display()
            ))
        })?;
    // read now, at request time, so the values are never part of the spec
    let keys = headers::resolve(&spec.headers)?;
    // A segmented download preallocates its partial and does not record which segments are done,
    // so it gets a name of its own: a single-stream call must never append to it.
    // Requests with headers are always one stream (see the `headers` module).
    let segmented = keys.is_empty() && spec.max_connections.is_some_and(|n| n > 1);
    let part_name = if segmented {
        format!("{file_name}.segmented.part")
    } else {
        format!("{file_name}.part")
    };
    // `part` is what the engine is asked to write; until it is whole the engine keeps the bytes
    // in `partial`.
    let part = parent.join(&part_name);
    let partial = part_path(&part);
    if segmented {
        remove_if_there(&partial).await?;
    }

    let resumed = tokio::fs::try_exists(&partial).await.unwrap_or(false);
    let run = async || {
        if keys.is_empty() {
            transfer(spec, primary, mirrors, parent, &part_name).await
        } else {
            headers::transfer(spec, &keys, primary, mirrors, &part).await
        }
    };
    let mut outcome = run().await;
    if matches!(outcome, Err(Failure::BadPartial(_))) {
        remove_if_there(&partial).await?;
        // bytes left by an earlier call were the likely cause: start over once
        if resumed {
            outcome = run().await;
            if matches!(outcome, Err(Failure::BadPartial(_))) {
                remove_if_there(&partial).await?;
            }
        }
    }
    outcome.map_err(|f| match f {
        Failure::BadPartial(err) | Failure::Other(err) => err,
    })?;

    tokio::fs::rename(&part, &spec.dest)
        .await
        .map_err(retry_io("moving into place", &spec.dest))?;
    let meta = tokio::fs::metadata(&spec.dest)
        .await
        .map_err(retry_io("reading", &spec.dest))?;
    Ok(meta.len())
}

pub(super) async fn remove_if_there(path: &Path) -> Result<(), FetchError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(retry_io("removing", path)(e)),
    }
}

/// One run of the download engine, writing `parent/part_name`.
async fn transfer(
    spec: &FetchSpec,
    primary: &str,
    mirrors: &[String],
    parent: &Path,
    part_name: &str,
) -> Result<(), Failure> {
    let timeout = timeout_of(spec).map_err(Failure::Other)?;
    let mut cfg = EngineConfig {
        download_dir: parent.to_path_buf(),
        ..Default::default()
    };
    if let Some(conns) = spec.max_connections {
        cfg.max_connections_per_download = conns.max(1);
    }
    if spec.max_connections.is_none_or(|n| n <= 1) {
        // no file is large enough to be segmented: only the single stream resumes across calls
        cfg.min_segment_size = u64::MAX;
    }
    if let Some(ua) = &spec.user_agent {
        cfg.user_agent.clone_from(ua);
    }

    let engine = DownloadEngine::new(cfg)
        .await
        .map_err(|e| Failure::Other(e.into()))?;
    let mut events = engine.subscribe();

    let mut opts = DownloadOptions::new().filename(part_name);
    opts.mirrors = mirrors.to_vec();
    opts.user_agent.clone_from(&spec.user_agent);
    opts.max_connections = spec.max_connections;
    if let Some(hash) = &spec.sha256 {
        opts.checksum = Some(ExpectedChecksum::sha256(hash));
    }

    // The engine is private to this call, so every event is about this download.
    engine
        .add_http(primary, opts)
        .await
        .map_err(|e| Failure::Other(e.into()))?;

    let wait_res = tokio::time::timeout(timeout, async {
        loop {
            // A lagged receiver only missed progress events, so errors are not matched.
            let event = events.recv().await;
            if matches!(event, Ok(DownloadEvent::Completed { .. })) {
                return Ok(());
            }
            if let Ok(DownloadEvent::Failed {
                error, retryable, ..
            }) = event
            {
                return Err(Failure::from_event(error, retryable));
            }
        }
    })
    .await;

    // The download's own outcome matters more than a failure to shut down.
    drop(engine.shutdown().await);

    wait_res.unwrap_or_else(|elapsed| {
        let what = format!("download timed out after {:.1}s: {primary}", spec.timeout_s);
        Err(Failure::Other(FetchError::retryable_because(what, elapsed)))
    })
}

/// The time a transfer may take: at least a second.
pub(super) fn timeout_of(spec: &FetchSpec) -> Result<Duration, FetchError> {
    Duration::try_from_secs_f64(spec.timeout_s.max(1.0)).map_err(|e| {
        FetchError::caused_by(
            ErrorKind::Invalid(format!("timeout_s {}", spec.timeout_s)),
            e,
        )
    })
}

/// Fetches a file according to `spec`, skipping if `spec.dest` already exists and
/// `spec.overwrite` is `false`.
///
/// # Errors
///
/// [`FetchError::is_invalid_input`] for an empty `spec.sources`, an unusable destination or
/// timeout; [`FetchError::is_retryable`] for transient transfer or I/O failures; otherwise the
/// failure is permanent (a checksum mismatch or a missing local file).
pub async fn fetch_file(spec: &FetchSpec) -> Result<Fetched, FetchError> {
    let Some(primary) = spec.sources.first() else {
        let what = "at least one source URI is required".into();
        return Err(FetchError::new(ErrorKind::Invalid(what)));
    };

    if !spec.overwrite
        && let Ok(meta) = tokio::fs::metadata(&spec.dest).await
        && meta.is_file()
    {
        return Ok(Fetched {
            sources: spec.sources.clone(),
            path: spec.dest.clone(),
            bytes: meta.len(),
            skipped: true,
            seconds: 0.0,
        });
    }

    let started = Instant::now();
    if let Some(parent) = spec.dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(retry_io("creating", parent))?;
    }

    let bytes = if let Some(src) = local_path(primary) {
        copy_local(&src, &spec.dest).await?
    } else {
        let mirrors = spec.sources.get(1..).unwrap_or(&[]);
        download_http(spec, primary, mirrors).await?
    };

    Ok(Fetched {
        sources: spec.sources.clone(),
        path: spec.dest.clone(),
        bytes,
        skipped: false,
        seconds: started.elapsed().as_secs_f64(),
    })
}

pub use tasks::{FetchFileTask, fetch_file_task};

mod tasks {
    #![expect(
        clippy::exhaustive_structs,
        reason = "the #[task] macro generates an exhaustive unit struct"
    )]
    use super::{FetchError, FetchSpec, Fetched, fetch_file};
    use jackdaw::prelude::*;

    /// Jackdaw task that executes [`fetch_file`].
    ///
    /// # Errors
    ///
    /// Returns a [`TaskError`] (retryable or non-retryable) if fetching fails.
    #[task(name = "jwl.fetch_file")]
    pub async fn fetch_file_task(spec: FetchSpec) -> Result<Fetched, TaskError> {
        fetch_file(&spec).await.map_err(FetchError::into_task_error)
    }
}

/// Durable Jackdaw workflow for fetching a single file from one or more sources.
#[workflow(namespace = "jwl", name = "fetch-file", version = "1.0.0")]
#[derive(Debug)]
#[non_exhaustive]
pub struct FetchFile;

/// Durable Jackdaw workflow that fetches a batch of files by composing [`FetchFile`] child
/// workflows.
#[workflow(namespace = "jwl", name = "fetch-batch", version = "1.0.0")]
#[derive(Debug)]
#[non_exhaustive]
pub struct FetchBatch;

mod workflow_impls {
    #![expect(missing_docs, reason = "workflow macros generate undocumented items")]
    #![expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the #[workflow_methods] macro fixes the `run` signature"
    )]
    use super::{FetchBatch, FetchFile, FetchFileTask, FetchSpec, Fetched};
    use jackdaw::prelude::*;

    #[workflow_methods]
    impl FetchFile {
        /// Runs [`FetchFileTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: FetchSpec,
        ) -> WorkflowResult<Fetched> {
            ctx.call(FetchFileTask, &spec).await
        }
    }

    #[workflow_methods]
    impl FetchBatch {
        /// Fetches each [`FetchSpec`] in `specs` via [`FetchFile`] and returns all [`Fetched`]
        /// results in order.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            specs: Vec<FetchSpec>,
        ) -> WorkflowResult<Vec<Fetched>> {
            let mut out = Vec::with_capacity(specs.len());
            for spec in &specs {
                out.push(ctx.run(FetchFile::run, spec).await?);
            }
            Ok(out)
        }
    }
}

/// Registers all `fetch` tasks and workflows onto `builder`.
#[must_use]
pub fn register(builder: EngineBuilder) -> EngineBuilder {
    builder
        .task(FetchFileTask)
        .workflow::<FetchFile>()
        .workflow::<FetchBatch>()
}

#[cfg(test)]
mod tests {
    use super::FetchSpec;

    #[test]
    fn spec_without_a_timeout_should_default_to_five_minutes() {
        let spec: FetchSpec = serde_json::from_str(r#"{"sources":[],"dest":"x"}"#).expect("spec");
        assert_eq!(spec.timeout_s.to_bits(), 300.0_f64.to_bits());
    }
}
