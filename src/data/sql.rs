//! Templated SQL steps, idempotent execution, and Jackdaw data workflows.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::Ordering;

use jackdaw::prelude::*;
use serde::{Deserialize, Serialize};
use tracing::Instrument as _;

use super::duckdb::{
    DuckConfig, Param, Params, QueryError, ScriptError, SessionError, note_start, query_json_rows,
    run_script, run_script_profiled, run_session,
};
use super::obs;
use crate::error::{canonical_error, discard, with_cause};

#[derive(Debug)]
pub(crate) enum RenderKind {
    Missing(String),
    Unused(String),
}

impl std::fmt::Display for RenderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(name) => write!(
                f,
                "the template's placeholder @{name}@ has no value (missing placeholder {name})"
            ),
            Self::Unused(name) => write!(
                f,
                "the value {name} is not used by the template (unused value {name})"
            ),
        }
    }
}

canonical_error!(
    /// A template and its values do not match.
    RenderError,
    RenderKind
);

impl RenderError {
    /// The placeholder without a value, if that is what went wrong.
    #[must_use]
    pub fn missing(&self) -> Option<&str> {
        match &self.kind {
            RenderKind::Missing(name) => Some(name),
            RenderKind::Unused(_) => None,
        }
    }
}

#[derive(Debug)]
pub(crate) enum StepKind {
    NoTemplate(String),
    Render(String),
    Io(PathBuf),
    Run { step: String, permanent: bool },
    MissingOutput { step: String, output: String },
}

impl std::fmt::Display for StepKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTemplate(name) => write!(f, "no SQL template {name}"),
            Self::Render(step) | Self::Run { step, .. } => write!(f, "SQL step {step}"),
            Self::Io(path) => write!(f, "{}", path.display()),
            Self::MissingOutput { step, output } => {
                write!(f, "SQL step {step} finished without writing {output}")
            }
        }
    }
}

canonical_error!(
    /// A SQL step failed.
    StepError,
    StepKind
);
with_cause!(StepError, StepKind);

impl StepError {
    /// Running the same step again may succeed.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self.kind,
            StepKind::Io(_)
                | StepKind::Run {
                    permanent: false,
                    ..
                }
        )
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

/// Why the DuckDB part of a step failed.
enum RunFailure {
    Session(SessionError),
    Script(ScriptError),
}

impl From<SessionError> for RunFailure {
    fn from(e: SessionError) -> Self {
        Self::Session(e)
    }
}

impl std::fmt::Display for RunFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(e) => e.fmt(f),
            Self::Script(e) => e.fmt(f),
        }
    }
}

impl RunFailure {
    fn into_step_error(self, step: &str) -> StepError {
        let step = step.to_string();
        match self {
            Self::Session(e) => StepError::caused_by(
                StepKind::Run {
                    step,
                    permanent: false,
                },
                e,
            ),
            Self::Script(e) => StepError::caused_by(
                StepKind::Run {
                    step,
                    permanent: e.is_bad_param(),
                },
                e,
            ),
        }
    }
}

#[derive(Debug)]
pub(crate) enum QueryJsonKind {
    Query,
}

impl std::fmt::Display for QueryJsonKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("retryable data error")
    }
}

canonical_error!(
    /// [`query_json`] failed. Retrying may succeed.
    QueryJsonError,
    QueryJsonKind
);
with_cause!(QueryJsonError, QueryJsonKind);

impl QueryJsonError {
    /// Converts this error into a retryable [`TaskError`].
    #[must_use]
    pub fn into_task_error(self) -> TaskError {
        TaskError::retryable(self)
    }
}

impl From<SessionError> for QueryJsonError {
    fn from(e: SessionError) -> Self {
        Self::caused_by(QueryJsonKind::Query, e)
    }
}

impl From<QueryError> for QueryJsonError {
    fn from(e: QueryError) -> Self {
        Self::caused_by(QueryJsonKind::Query, e)
    }
}

#[derive(Debug)]
pub(crate) enum FieldKind {
    Missing(String),
    Invalid(String),
}

impl std::fmt::Display for FieldKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "the query result has no {name} column"),
            Self::Invalid(name) => write!(f, "column {name} has the wrong type"),
        }
    }
}

canonical_error!(
    /// A column of a query result could not be read.
    FieldError,
    FieldKind
);
with_cause!(FieldError, FieldKind);

impl FieldError {
    /// The row has no such column.
    #[must_use]
    pub const fn is_missing(&self) -> bool {
        matches!(self.kind, FieldKind::Missing(_))
    }
}

/// Placeholder value substituted into `@NAME@` markers by [`render_sql`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SqlValue {
    /// Substituted verbatim (for numbers or identifiers).
    Raw(String),
    /// Substituted as a SQL-escaped path inside surrounding single quotes.
    Path(String),
    /// Substituted as a comma-separated list of single-quoted paths.
    Files(Vec<String>),
}

/// Source of SQL text for a [`SqlStep`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SqlSource {
    /// Built-in template name (without `.sql`) looked up in a caller-supplied template table.
    Template(String),
    /// Inline SQL script text.
    Inline(String),
}

/// Specification for a single idempotent DuckDB SQL step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SqlStep {
    /// Working directory where the SQL runs and relative paths resolve.
    pub dir: PathBuf,
    /// Step name (used for `logs/<name>.log` and `logs/<name>.running`).
    pub name: String,
    /// SQL template or inline script.
    pub sql: SqlSource,
    /// Values for `@NAME@` template placeholders.
    #[serde(default)]
    pub vars: BTreeMap<String, SqlValue>,
    /// Parameters bound as DuckDB variables `env_<lowercase_name>` (`getvariable('env_...')`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Output files relative to `dir`; when all exist (and no `.running` marker exists), the step is skipped.
    #[serde(default)]
    pub outputs: Vec<String>,
    /// Optional DuckDB memory limit (e.g. `"8GB"`).
    #[serde(default)]
    pub memory: Option<String>,
    /// Optional DuckDB spill directory.
    #[serde(default)]
    pub temp: Option<String>,
}

impl SqlStep {
    /// A step named `name` running `sql` in `dir`, with no values, outputs or limits.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, name: impl Into<String>, sql: SqlSource) -> Self {
        Self {
            dir: dir.into(),
            name: name.into(),
            sql,
            vars: BTreeMap::new(),
            env: BTreeMap::new(),
            outputs: Vec::new(),
            memory: None,
            temp: None,
        }
    }

    /// Sets the output files the step must write.
    #[must_use]
    pub fn with_outputs(mut self, outputs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.outputs = outputs.into_iter().map(Into::into).collect();
        self
    }

    /// Returns a copy of this step using a different named template.
    #[must_use]
    pub fn with_template(mut self, template: &str) -> Self {
        self.sql = SqlSource::Template(template.to_string());
        self
    }
}

/// Outcome of executing a [`SqlStep`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SqlOutcome {
    /// Step name.
    pub step: String,
    /// `true` if all expected outputs already existed cleanly and DuckDB was not invoked.
    pub skipped: bool,
    /// Configured output paths.
    pub outputs: Vec<String>,
    /// Elapsed execution seconds (`0.0` when skipped).
    #[serde(default)]
    pub seconds: f64,
}

/// Converts `(KEY, value)` pairs into DuckDB `Params` named `env_<lowercase_key>`.
#[must_use]
pub fn env_params<'a>(env: impl IntoIterator<Item = (&'a String, &'a String)>) -> Params {
    env.into_iter()
        .map(|(k, v)| (format!("env_{}", k.to_lowercase()), Param::Text(v.clone())))
        .collect()
}

#[expect(
    clippy::expect_used,
    reason = "a constant pattern that fails to compile is a programming bug (M-PANIC-ON-BUG)"
)]
static PLACEHOLDER: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"@([A-Z][A-Z0-9_]*)@").expect("the placeholder pattern is valid")
});

/// Renders `@NAME@` placeholders in `template` using `vars`.
///
/// # Errors
///
/// Returns [`RenderError`] if any `@NAME@` placeholder has no entry in `vars` or any key in
/// `vars` is unused by `template`.
pub fn render_sql(
    template: &str,
    vars: &BTreeMap<String, SqlValue>,
) -> Result<String, RenderError> {
    let quote = |p: &str| p.replace('\'', "''");
    let mut used = std::collections::BTreeSet::new();
    let mut missing = None;
    let rendered = PLACEHOLDER.replace_all(template, |c: &regex::Captures<'_>| {
        let name = c.get(1).map_or("", |m| m.as_str());
        if let Some((key, value)) = vars.get_key_value(name) {
            used.insert(key);
            match value {
                SqlValue::Raw(v) => v.clone(),
                SqlValue::Path(p) => quote(p),
                SqlValue::Files(fs) => fs
                    .iter()
                    .map(|f| format!("'{}'", quote(f)))
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        } else {
            missing.get_or_insert_with(|| name.to_string());
            String::new()
        }
    });
    if let Some(name) = missing {
        return Err(RenderError::new(RenderKind::Missing(name)));
    }
    if let Some(name) = vars.keys().find(|k| !used.contains(k)) {
        return Err(RenderError::new(RenderKind::Unused(name.clone())));
    }
    Ok(rendered.into_owned())
}

fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines.get(start..).unwrap_or(&[]).join("\n")
}

/// Runs a [`SqlStep`] in process on DuckDB, skipping when all outputs exist and no `.running`
/// marker is present.
///
/// # Errors
///
/// Returns [`StepError`]; [`StepError::is_retryable`] holds for DuckDB execution and I/O
/// failures, not for missing templates, bad placeholders, or missing expected outputs.
pub async fn run_sql_step(
    step: &SqlStep,
    templates: &[(&str, &str)],
) -> Result<SqlOutcome, StepError> {
    let span = obs::step_span(&step.name, &step.dir, step.memory.as_deref());
    let r = step_inner(step, templates, &span)
        .instrument(span.clone())
        .await;
    if let Err(e) = &r {
        span.record("failed", true);
        span.in_scope(|| tracing::warn!(error = %tail(&e.to_string(), 2), "sql step failed"));
    }
    r
}

fn skipped(step: &SqlStep, span: &tracing::Span) -> SqlOutcome {
    if obs::active() {
        span.record("skipped", true);
        metrics::counter!(
            "pipeline_sql_steps_skipped_total",
            "step" => obs::step_base(&step.name).to_string()
        )
        .increment(1);
    }
    SqlOutcome {
        step: step.name.clone(),
        skipped: true,
        outputs: step.outputs.clone(),
        seconds: 0.0,
    }
}

fn body_of(step: &SqlStep, templates: &[(&str, &str)]) -> Result<String, StepError> {
    let text = match &step.sql {
        SqlSource::Template(name) => templates
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| *t)
            .ok_or_else(|| StepError::new(StepKind::NoTemplate(name.clone())))?,
        SqlSource::Inline(s) => s.as_str(),
    };
    render_sql(text, &step.vars)
        .map_err(|e| StepError::caused_by(StepKind::Render(step.name.clone()), e))
}

/// Records what a step cost, from the sampler's peaks and the statement profiles.
fn record_telemetry(
    span: &tracing::Span,
    name: &str,
    seconds: f64,
    sampled: (u64, u64),
    stmts: &[obs::StmtProfile],
) {
    let prof = obs::StepProfile::of(stmts);
    let mem = sampled.0.max(prof.peak_buffer_bytes);
    let spill = sampled.1.max(prof.peak_temp_bytes);
    span.record("duckdb_memory_peak_bytes", mem);
    span.record("spill_peak_bytes", spill);
    span.record("cpu_time_s", prof.cpu_s);
    span.record("wall_s", prof.wall_s);
    span.record("parallelism", prof.parallelism());
    span.record("bytes_read", prof.bytes_read);
    span.record("bytes_written", prof.bytes_written);
    span.record("rows_scanned", prof.rows_scanned);
    obs::step_metrics(name, seconds, mem, spill, &prof);
}

fn record_operators(span: &tracing::Span, stmts: &[obs::StmtProfile]) {
    span.in_scope(|| {
        for st in stmts {
            for o in &st.operators {
                tracing::info!(
                    name: "operator",
                    operator = %o.name,
                    seconds = o.seconds,
                    rows = o.rows,
                    statement = u64::try_from(st.statement).unwrap_or(u64::MAX)
                );
            }
        }
    });
}

async fn step_inner(
    step: &SqlStep,
    templates: &[(&str, &str)],
    span: &tracing::Span,
) -> Result<SqlOutcome, StepError> {
    let started = std::time::Instant::now();
    let logs = step.dir.join("logs");
    let running = logs.join(format!("{}.running", step.name));
    if !step.outputs.is_empty()
        && step.outputs.iter().all(|o| step.dir.join(o).exists())
        && !running.exists()
    {
        return Ok(skipped(step, span));
    }

    let io = |path: &Path| {
        let path = path.to_path_buf();
        |e: std::io::Error| StepError::caused_by(StepKind::Io(path), e)
    };
    remove_outputs(&step.dir, &step.outputs);
    std::fs::create_dir_all(&logs).map_err(io(&logs))?;
    std::fs::write(&running, "").map_err(io(&running))?;

    let mut cleanup = Cleanup {
        dir: step.dir.clone(),
        outputs: step.outputs.clone(),
        armed: true,
    };

    let body = body_of(step, templates)?;
    let mut params = env_params(&step.env);
    if let Some(m) = &step.memory {
        params.insert("env_duckdb_memory".into(), Param::Text(m.clone()));
    }
    let temp = step
        .temp
        .as_ref()
        .map_or_else(|| step.dir.join("duckdb_tmp"), PathBuf::from);
    params.insert(
        "env_duckdb_temp".into(),
        Param::Text(temp.display().to_string()),
    );

    note_start(&step.dir);
    let mut cfg = DuckConfig::in_dir(&step.dir);
    cfg.memory_limit.clone_from(&step.memory);
    cfg.temp_directory = Some(temp);
    let (dir, outputs) = (step.dir.clone(), step.outputs.clone());
    let (in_span, name) = (span.clone(), step.name.clone());

    let result = run_session(cfg, move |s, cancelled| {
        let sampler = obs::Sampler::start(s.conn);
        let mut stmts = Vec::new();
        let r = if obs::profiling() {
            run_script_profiled(s.conn, &body, &params, Some(&mut stmts))
        } else {
            run_script(s.conn, &body, &params)
        };
        if let Some(sampler) = sampler {
            let peaks = sampler.finish(s.conn);
            record_telemetry(
                &in_span,
                &name,
                started.elapsed().as_secs_f64(),
                peaks,
                &stmts,
            );
            if r.is_ok() {
                in_span.record("rows_out", obs::parquet_rows(s.conn, &outputs));
                if obs::profile_operators() {
                    record_operators(&in_span, &stmts);
                }
            }
        }
        // The script may have written outputs after the dropped caller cleaned up.
        if cancelled.load(Ordering::SeqCst) {
            remove_outputs(&dir, &outputs);
        }
        r.map_err(RunFailure::Script)
    })
    .await;

    let log = match &result {
        Ok(l) => l.text.clone(),
        Err(e) => e.to_string(),
    };
    let log_path = logs.join(format!("{}.log", step.name));
    std::fs::write(&log_path, log).map_err(io(&log_path))?;
    result.map_err(|e| e.into_step_error(&step.name))?;

    if let Some(missing) = step.outputs.iter().find(|o| !step.dir.join(o).exists()) {
        return Err(StepError::new(StepKind::MissingOutput {
            step: step.name.clone(),
            output: missing.clone(),
        }));
    }

    cleanup.armed = false;
    discard(&running);
    let seconds = started.elapsed().as_secs_f64();
    if obs::active() {
        span.record("seconds", seconds);
    }
    Ok(SqlOutcome {
        step: step.name.clone(),
        skipped: false,
        outputs: step.outputs.clone(),
        seconds,
    })
}

fn remove_outputs(dir: &Path, outputs: &[String]) {
    for o in outputs {
        discard(&dir.join(o));
    }
}

struct Cleanup {
    dir: PathBuf,
    outputs: Vec<String>,
    armed: bool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.armed {
            remove_outputs(&self.dir, &self.outputs);
        }
    }
}

/// Executes a read-only SQL query in `dir` and returns all rows as JSON object maps.
///
/// # Errors
///
/// Returns [`QueryJsonError`] if DuckDB fails to execute the query.
pub async fn query_json(
    dir: &Path,
    sql: &str,
) -> Result<Vec<serde_json::Map<String, serde_json::Value>>, QueryJsonError> {
    let sql = sql.to_string();
    run_session(DuckConfig::in_dir(dir), move |s, _| {
        query_json_rows(s.conn, &sql).map_err(QueryJsonError::from)
    })
    .await
}

/// Extracts and deserializes column `name` from a JSON row returned by [`query_json`].
///
/// # Errors
///
/// Returns [`FieldError`] if the column is missing or cannot be deserialized into `T`.
pub fn field<T: serde::de::DeserializeOwned>(
    row: &serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<T, FieldError> {
    let v = row
        .get(name)
        .cloned()
        .ok_or_else(|| FieldError::new(FieldKind::Missing(name.to_string())))?;
    serde_json::from_value(v)
        .map_err(|e| FieldError::caused_by(FieldKind::Invalid(name.to_string()), e))
}

/// Input for [`QueryJson`] and [`QueryJsonTask`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct QueryJsonInput {
    /// Working directory where relative paths in `sql` resolve.
    pub dir: PathBuf,
    /// SQL query to execute.
    pub sql: String,
}

impl QueryJsonInput {
    /// A query `sql` to run in `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, sql: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            sql: sql.into(),
        }
    }
}

pub use tasks::{QueryJsonTask, RunSqlStepTask, query_json_task, run_sql_step_task};

mod tasks {
    #![expect(
        clippy::exhaustive_structs,
        reason = "the #[task] macro generates an exhaustive unit struct"
    )]
    use super::{QueryJsonError, QueryJsonInput, SqlOutcome, SqlStep, StepError};
    use super::{query_json, run_sql_step};
    use jackdaw::prelude::*;

    /// Jackdaw task that executes an inline [`SqlStep`].
    ///
    /// # Errors
    ///
    /// Returns a [`TaskError`] if the SQL step fails.
    #[task(name = "jwl.run_sql_step")]
    pub async fn run_sql_step_task(step: SqlStep) -> Result<SqlOutcome, TaskError> {
        run_sql_step(&step, &[])
            .await
            .map_err(StepError::into_task_error)
    }

    /// Jackdaw task that executes [`query_json`].
    ///
    /// # Errors
    ///
    /// Returns a [`TaskError`] if the query fails.
    #[task(name = "jwl.query_json")]
    pub async fn query_json_task(
        input: QueryJsonInput,
    ) -> Result<Vec<serde_json::Map<String, serde_json::Value>>, TaskError> {
        query_json(&input.dir, &input.sql)
            .await
            .map_err(QueryJsonError::into_task_error)
    }
}

/// Durable Jackdaw workflow for executing a single inline [`SqlStep`].
#[workflow(namespace = "jwl", name = "run-sql-step", version = "1.0.0")]
#[derive(Debug)]
#[non_exhaustive]
pub struct RunSqlStep;

/// Durable Jackdaw workflow that runs a sequence of [`SqlStep`]s as child [`RunSqlStep`]
/// workflows.
#[workflow(namespace = "jwl", name = "run-sql-pipeline", version = "1.0.0")]
#[derive(Debug)]
#[non_exhaustive]
pub struct RunSqlPipeline;

/// Durable Jackdaw workflow that executes a DuckDB query and returns JSON rows.
#[workflow(namespace = "jwl", name = "query-json", version = "1.0.0")]
#[derive(Debug)]
#[non_exhaustive]
pub struct QueryJson;

mod workflow_impls {
    #![expect(missing_docs, reason = "workflow macros generate undocumented items")]
    #![expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the #[workflow_methods] macro fixes the `run` signature"
    )]
    use super::{
        QueryJson, QueryJsonInput, QueryJsonTask, RunSqlPipeline, RunSqlStep, RunSqlStepTask,
        SqlOutcome, SqlStep,
    };
    use jackdaw::prelude::*;

    #[workflow_methods]
    impl RunSqlStep {
        /// Runs [`RunSqlStepTask`] with `step`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            step: SqlStep,
        ) -> WorkflowResult<SqlOutcome> {
            ctx.call(RunSqlStepTask, &step).await
        }
    }

    #[workflow_methods]
    impl RunSqlPipeline {
        /// Runs each [`SqlStep`] in `steps` sequentially via [`RunSqlStep`].
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            steps: Vec<SqlStep>,
        ) -> WorkflowResult<Vec<SqlOutcome>> {
            let mut out = Vec::with_capacity(steps.len());
            for step in &steps {
                out.push(ctx.run(RunSqlStep::run, step).await?);
            }
            Ok(out)
        }
    }

    #[workflow_methods]
    impl QueryJson {
        /// Runs [`QueryJsonTask`] with `input`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            input: QueryJsonInput,
        ) -> WorkflowResult<Vec<serde_json::Map<String, serde_json::Value>>> {
            ctx.call(QueryJsonTask, &input).await
        }
    }
}

/// Registers all `data` tasks and workflows onto `builder`.
#[must_use]
pub fn register(builder: EngineBuilder) -> EngineBuilder {
    builder
        .task(RunSqlStepTask)
        .task(QueryJsonTask)
        .workflow::<RunSqlStep>()
        .workflow::<RunSqlPipeline>()
        .workflow::<QueryJson>()
}

/// Embeds a directory of `.sql` templates and generates `TEMPLATES`, `template(name)`,
/// `run_sql_step(&step)`, and a Jackdaw `#[task]` (`run_sql`).
#[macro_export]
macro_rules! sql_steps {
    ($($name:literal),+ $(,)?) => {
        $crate::sql_steps!(in "../../sql"; $($name),+);
    };
    (in $dir:literal; $($name:literal),+ $(,)?) => {
        $crate::sql_steps!(in $dir, task "run_sql"; $($name),+);
    };
    (in $dir:literal, task $task:literal; $($name:literal),+ $(,)?) => {
        pub use $crate::data::sql::{SqlOutcome, SqlSource, SqlStep, SqlValue, render_sql};

        /// The SQL templates embedded into the binary.
        pub const TEMPLATES: &[(&str, &str)] = &[
            $(($name, include_str!(concat!($dir, "/", $name, ".sql")))),+
        ];

        /// Returns the text of a built-in template by name.
        #[must_use]
        pub fn template(name: &str) -> Option<&'static str> {
            TEMPLATES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
        }

        /// Runs one SQL step in process on DuckDB using [`TEMPLATES`].
        ///
        /// # Errors
        ///
        /// Returns [`StepError`]($crate::data::sql::StepError) if the step fails.
        pub async fn run_sql_step(
            step: &SqlStep,
        ) -> Result<SqlOutcome, $crate::data::sql::StepError> {
            $crate::data::sql::run_sql_step(step, TEMPLATES).await
        }

        /// Jackdaw task that executes [`run_sql_step`].
        ///
        /// # Errors
        ///
        /// Returns a [`TaskError`](::jackdaw::prelude::TaskError) if the SQL step fails.
        #[::jackdaw::prelude::task(name = $task)]
        pub async fn run_sql(
            step: SqlStep,
        ) -> Result<SqlOutcome, ::jackdaw::prelude::TaskError> {
            run_sql_step(&step)
                .await
                .map_err($crate::data::sql::StepError::into_task_error)
        }
    };
}
