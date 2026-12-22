//! In-process DuckDB connection management, script execution, Arrow streaming, and
//! cancellation-safe async sessions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub use duckdb;
pub use duckdb::arrow;
use duckdb::{Connection, InterruptHandle};

use crate::error::{canonical_error, discard, with_cause};

#[derive(Debug)]
pub(crate) enum ConnectKind {
    Open,
    Configure(&'static str),
    Extension { name: &'static str, cache: String },
    Io(PathBuf),
}

impl std::fmt::Display for ConnectKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open => f.write_str("cannot open DuckDB"),
            Self::Configure(what) => write!(f, "cannot configure DuckDB ({what})"),
            Self::Extension { name, cache } => write!(
                f,
                "DuckDB extension {name} could not be installed or loaded (INSTALL needs the \
                 network once; extensions are cached in {cache})"
            ),
            Self::Io(path) => write!(f, "{}", path.display()),
        }
    }
}

canonical_error!(
    /// Opening or configuring a connection failed.
    ConnectError,
    ConnectKind
);
with_cause!(ConnectError, ConnectKind);

impl ConnectError {
    /// An extension could not be installed or loaded.
    #[must_use]
    pub const fn is_extension(&self) -> bool {
        matches!(self.kind, ConnectKind::Extension { .. })
    }
}

fn open_err(e: duckdb::Error) -> ConnectError {
    ConnectError::caused_by(ConnectKind::Open, e)
}

#[derive(Debug)]
pub(crate) enum ScriptKind {
    Statement(String),
    Cancelled,
    BadParam(String),
    Read(PathBuf),
}

impl std::fmt::Display for ScriptKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Statement(statement) => write!(f, "statement failed: {statement}"),
            Self::Cancelled => f.write_str("DuckDB was interrupted"),
            Self::BadParam(name) => write!(
                f,
                "bad parameter name {name:?}: letters, digits and underscores only"
            ),
            Self::Read(path) => write!(f, "cannot read {}", path.display()),
        }
    }
}

canonical_error!(
    /// Binding parameters or running a SQL script failed.
    ScriptError,
    ScriptKind
);
with_cause!(ScriptError, ScriptKind);

impl ScriptError {
    /// The script was interrupted.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind, ScriptKind::Cancelled)
    }

    /// A parameter name is not a valid SQL identifier.
    #[must_use]
    pub const fn is_bad_param(&self) -> bool {
        matches!(self.kind, ScriptKind::BadParam(_))
    }
}

/// Wraps an upstream failure that needs no inspection.
fn script_caused<E: std::error::Error + Send + Sync + 'static>(
    kind: ScriptKind,
) -> impl FnOnce(E) -> ScriptError {
    |e| ScriptError::caused_by(kind, e)
}

fn interrupted(e: &duckdb::Error) -> bool {
    e.to_string().contains("INTERRUPT")
}

fn script_err(statement: &str) -> impl Fn(duckdb::Error) -> ScriptError {
    move |e| {
        let kind = if interrupted(&e) {
            ScriptKind::Cancelled
        } else {
            ScriptKind::Statement(shorten(statement))
        };
        ScriptError::caused_by(kind, e)
    }
}

#[derive(Debug)]
pub(crate) enum QueryKind {
    Statement(String),
    Cancelled,
}

impl std::fmt::Display for QueryKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Statement(statement) => write!(f, "query failed: {statement}"),
            Self::Cancelled => f.write_str("DuckDB was interrupted"),
        }
    }
}

canonical_error!(
    /// Running a single query failed.
    QueryError,
    QueryKind
);
with_cause!(QueryError, QueryKind);

impl QueryError {
    /// The query was interrupted.
    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind, QueryKind::Cancelled)
    }
}

fn query_err(sql: &str) -> impl Fn(duckdb::Error) -> QueryError {
    move |e| {
        let kind = if interrupted(&e) {
            QueryKind::Cancelled
        } else {
            QueryKind::Statement(shorten(sql))
        };
        QueryError::caused_by(kind, e)
    }
}

#[derive(Debug)]
pub(crate) enum CopyKind {
    Compression(String),
    Statement(String),
}

impl std::fmt::Display for CopyKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Compression(name) => write!(f, "bad compression {name:?}"),
            Self::Statement(statement) => write!(f, "copy failed: {statement}"),
        }
    }
}

canonical_error!(
    /// Writing a query result to Parquet failed.
    CopyError,
    CopyKind
);
with_cause!(CopyError, CopyKind);

impl CopyError {
    /// The compression name was rejected before any SQL ran.
    #[must_use]
    pub const fn is_invalid_compression(&self) -> bool {
        matches!(self.kind, CopyKind::Compression(_))
    }
}

#[derive(Debug)]
pub(crate) enum SessionKind {
    Directory(PathBuf),
    Connect,
    Panicked,
}

impl std::fmt::Display for SessionKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Directory(dir) => write!(f, "cannot enter {}", dir.display()),
            Self::Connect => f.write_str("cannot start a DuckDB session"),
            Self::Panicked => f.write_str("the DuckDB thread panicked"),
        }
    }
}

canonical_error!(
    /// A session could not be run.
    SessionError,
    SessionKind
);
with_cause!(SessionError, SessionKind);

impl SessionError {
    /// The session closure panicked.
    #[must_use]
    pub const fn is_panic(&self) -> bool {
        matches!(self.kind, SessionKind::Panicked)
    }
}

/// DuckDB extensions commonly used by data workflows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Extension {
    /// DuckDB `spatial` extension.
    Spatial,
    /// DuckDB `httpfs` extension.
    Httpfs,
    /// DuckDB `h3` community extension.
    H3,
}

impl Extension {
    /// Returns the extension name as used in `INSTALL`/`LOAD`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Spatial => "spatial",
            Self::Httpfs => "httpfs",
            Self::H3 => "h3",
        }
    }

    fn install_sql(self) -> String {
        match self {
            Self::H3 => "INSTALL h3 FROM community; LOAD h3;".into(),
            Self::Spatial | Self::Httpfs => format!("INSTALL {n}; LOAD {n};", n = self.name()),
        }
    }
}

/// Configuration for opening an in-memory DuckDB connection.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct DuckConfig {
    /// Worker thread count (`SET threads`).
    pub threads: Option<usize>,
    /// Memory ceiling (e.g. `"8GB"`).
    pub memory_limit: Option<String>,
    /// Spill directory (`SET temp_directory`, created if missing).
    pub temp_directory: Option<PathBuf>,
    /// Directory where DuckDB caches downloaded extensions.
    pub extension_directory: Option<PathBuf>,
    /// Custom extension repository URL or local directory.
    pub extension_repository: Option<String>,
    /// Extensions to install and load immediately after opening.
    pub extensions: Vec<Extension>,
    /// Working directory for relative SQL paths (honored by [`run_session`]).
    pub dir: Option<PathBuf>,
}

impl DuckConfig {
    /// Creates a [`DuckConfig`] with [`DuckConfig::dir`] set to `dir`.
    #[must_use]
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: Some(dir.into()),
            ..Default::default()
        }
    }
}

/// Returns the extension cache directory path as a display string.
#[must_use]
pub fn extension_cache(cfg: &DuckConfig) -> String {
    cfg.extension_directory
        .clone()
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".duckdb")
                .join("extensions")
        })
        .display()
        .to_string()
}

static STARTS: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());
static INSTALL: Mutex<()> = Mutex::new(());

/// Records a session start in `dir` (for diagnostics and testing).
pub fn note_start(dir: &Path) {
    let dir = dir.to_path_buf();
    STARTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(dir)
        .and_modify(|count| *count = count.saturating_add(1))
        .or_insert(1);
}

/// Returns how many times [`note_start`] was called for `dir`.
#[must_use]
pub fn starts_in(dir: &Path) -> usize {
    STARTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(dir)
        .copied()
        .unwrap_or(0)
}

const STATEMENT_CHARS: usize = 300;

fn shorten(sql: &str) -> String {
    let one = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(STATEMENT_CHARS) {
        Some((end, _)) => format!("{}...", one.get(..end).unwrap_or(&one)),
        None => one,
    }
}

/// Wraps `text` in SQL single quotes, doubling any embedded single quotes.
#[must_use]
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn configure(conn: &Connection, what: &'static str, value: &str) -> Result<(), ConnectError> {
    conn.execute_batch(&format!("SET {what} = {value};"))
        .map_err(|e| ConnectError::caused_by(ConnectKind::Configure(what), e))
}

/// Opens an in-memory DuckDB connection configured according to `cfg`.
///
/// # Errors
///
/// Returns [`ConnectError`] if opening or configuring the connection, or loading an extension,
/// fails.
pub fn connect(cfg: &DuckConfig) -> Result<Connection, ConnectError> {
    let mut c = duckdb::Config::default();
    if let Some(dir) = &cfg.extension_directory {
        c = c
            .with("extension_directory", dir.display().to_string())
            .map_err(open_err)?;
    }
    let conn = Connection::open_in_memory_with_flags(c).map_err(open_err)?;
    if let Some(n) = cfg.threads {
        configure(&conn, "threads", &n.to_string())?;
    }
    if let Some(m) = &cfg.memory_limit {
        configure(&conn, "memory_limit", &quote(m))?;
    }
    if let Some(t) = &cfg.temp_directory {
        std::fs::create_dir_all(t)
            .map_err(|e| ConnectError::caused_by(ConnectKind::Io(t.clone()), e))?;
        configure(&conn, "temp_directory", &quote(&t.display().to_string()))?;
    }
    if let Some(repo) = &cfg.extension_repository {
        configure(&conn, "custom_extension_repository", &quote(repo))?;
    }
    for ext in &cfg.extensions {
        let _guard = INSTALL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        conn.execute_batch(&ext.install_sql()).map_err(|e| {
            let kind = ConnectKind::Extension {
                name: ext.name(),
                cache: extension_cache(cfg),
            };
            ConnectError::caused_by(kind, e)
        })?;
    }
    Ok(conn)
}

/// Returns the version string of the linked DuckDB library (for example, `"v2.0.0"`).
///
/// # Errors
///
/// Returns [`ConnectError`] if opening a connection or querying the version fails.
pub fn library_version() -> Result<String, ConnectError> {
    let conn = connect(&DuckConfig::default())?;
    conn.version().map_err(open_err)
}

/// A parameter value bound into a DuckDB session via `SET VARIABLE`.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Param {
    /// Text string.
    Text(String),
    /// 64-bit signed integer.
    Int(i64),
    /// 64-bit floating-point number.
    Double(f64),
    /// Boolean value.
    Bool(bool),
}

impl From<&str> for Param {
    fn from(v: &str) -> Self {
        Self::Text(v.to_string())
    }
}
impl From<String> for Param {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<i64> for Param {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<f64> for Param {
    fn from(v: f64) -> Self {
        Self::Double(v)
    }
}
impl From<bool> for Param {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

/// Named parameters bound as DuckDB session variables (`getvariable('name')`).
pub type Params = BTreeMap<String, Param>;

fn is_ident(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Binds each `(name, value)` pair in `params` via `SET VARIABLE`.
///
/// # Errors
///
/// Returns [`ScriptError`] if a key is not a valid identifier or binding fails.
pub fn bind_params(conn: &Connection, params: &Params) -> Result<(), ScriptError> {
    for (name, value) in params {
        if !is_ident(name) {
            return Err(ScriptError::new(ScriptKind::BadParam(name.clone())));
        }
        let stmt = format!("SET VARIABLE {name} = ?");
        let r = match value {
            Param::Text(v) => conn.execute(&stmt, [v]),
            Param::Int(v) => conn.execute(&stmt, [v]),
            Param::Double(v) => conn.execute(&stmt, [v]),
            Param::Bool(v) => conn.execute(&stmt, [v]),
        };
        r.map_err(script_err(&stmt))?;
    }
    Ok(())
}

/// The byte length of the token starting `rest`, and whether it is code rather than blank space
/// or a comment.
fn token(rest: &str) -> (usize, bool) {
    // The end of the first `close` after `open` bytes, or of the whole text when unterminated.
    let through = |open: usize, close: &str| {
        rest.get(open..)
            .and_then(|tail| tail.find(close))
            .map_or(rest.len(), |at| {
                at.saturating_add(open).saturating_add(close.len())
            })
    };
    if rest.starts_with("--") {
        (through(2, "\n"), false)
    } else if rest.starts_with("/*") {
        (through(2, "*/"), false)
    } else if rest.starts_with("$$") {
        (through(2, "$$"), true)
    } else if rest.starts_with('\'') {
        // A doubled quote reads as two adjacent strings, which splits the same way.
        (through(1, "'"), true)
    } else if rest.starts_with('"') {
        (through(1, "\""), true)
    } else {
        let first = rest.chars().next();
        (
            first.map_or(1, char::len_utf8),
            first.is_some_and(|c| !c.is_whitespace()),
        )
    }
}

/// Splits a SQL script into non-empty statements on `;` outside quotes, comments, and `$$`
/// blocks.
#[must_use]
pub fn split_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut statement = String::new();
    let mut has_code = false;
    let mut rest = sql;
    while !rest.is_empty() {
        let (len, code) = token(rest);
        // Every turn consumes something, so the loop ends.
        let (head, tail) = rest.split_at_checked(len.max(1)).unwrap_or((rest, ""));
        rest = tail;
        if head == ";" {
            if has_code {
                out.push(statement.trim().to_string());
            }
            statement.clear();
            has_code = false;
        } else {
            statement.push_str(head);
            has_code |= code;
        }
    }
    if has_code {
        out.push(statement.trim().to_string());
    }
    out
}

/// Output captured from running a SQL script.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ScriptLog {
    /// Number of statements executed.
    pub statements: usize,
    /// Pretty-formatted result tables from row-returning statements.
    pub text: String,
    /// Stringified rows (up to [`LOG_ROWS`]) of the last row-returning statement.
    pub last_rows: Vec<Vec<String>>,
}

/// Maximum number of rows per statement formatted into [`ScriptLog`].
pub const LOG_ROWS: usize = 200;

/// Executes `sql` statement-by-statement on `conn` after binding `params`.
///
/// # Errors
///
/// Returns [`ScriptError`] on parameter binding or statement execution failure.
pub fn run_script(conn: &Connection, sql: &str, params: &Params) -> Result<ScriptLog, ScriptError> {
    run_script_profiled(conn, sql, params, None)
}

static PROFILE_FILES: AtomicU64 = AtomicU64::new(0);

fn prints(statement: &str) -> bool {
    let head = statement.trim_start().to_ascii_lowercase();
    !["copy", "set ", "create", "insert", "drop"]
        .iter()
        .any(|quiet| head.starts_with(quiet))
}

fn stringify(batches: &[arrow::record_batch::RecordBatch]) -> Vec<Vec<String>> {
    batches
        .iter()
        .flat_map(|b| {
            (0..b.num_rows()).map(move |r| {
                b.columns()
                    .iter()
                    .map(|c| arrow::util::display::array_value_to_string(c, r).unwrap_or_default())
                    .collect::<Vec<_>>()
            })
        })
        .take(LOG_ROWS)
        .collect()
}

fn run_statement(conn: &Connection, stmt: &str, log: &mut ScriptLog) -> Result<(), ScriptError> {
    let mut prepared = conn.prepare(stmt).map_err(script_err(stmt))?;
    let batches = prepared.stream_arrow([]).map_err(script_err(stmt))?;
    let mut kept = Vec::new();
    let mut rows = 0usize;
    for b in batches {
        let b = b.map_err(script_err(stmt))?;
        if rows < LOG_ROWS {
            rows = rows.saturating_add(b.num_rows());
            kept.push(b);
        }
    }
    if prints(stmt) && !kept.is_empty() {
        let table = arrow::util::pretty::pretty_format_batches(&kept)
            .map_err(script_caused(ScriptKind::Statement(shorten(stmt))))?;
        log.text.push_str(&table.to_string());
        log.text.push('\n');
        log.last_rows = stringify(&kept);
    }
    Ok(())
}

/// Executes `sql` statement-by-statement on `conn`, optionally collecting statement profiles.
///
/// # Errors
///
/// Returns [`ScriptError`] on parameter binding, statement execution, or formatting failure.
pub fn run_script_profiled(
    conn: &Connection,
    sql: &str,
    params: &Params,
    mut profile: Option<&mut Vec<super::obs::StmtProfile>>,
) -> Result<ScriptLog, ScriptError> {
    bind_params(conn, params)?;
    let mut log = ScriptLog::default();
    let prof_file = std::env::temp_dir().join(format!(
        "duckdb-profile-{}-{}.json",
        std::process::id(),
        PROFILE_FILES.fetch_add(1, Ordering::Relaxed)
    ));
    if profile.is_some() {
        let on = "SET enable_profiling = 'json'; SET profiling_coverage = 'ALL'; \
                  SET profiling_output = ";
        let on = format!("{on}{}", quote(&prof_file.display().to_string()));
        conn.execute_batch(&on).map_err(script_err(&on))?;
    }
    for stmt in split_statements(sql) {
        if profile.is_some() {
            discard(&prof_file);
        }
        run_statement(conn, &stmt, &mut log)?;
        if let Some(out) = profile.as_deref_mut()
            && let Some(json) = std::fs::read(&prof_file)
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        {
            out.extend(super::obs::parse_profile(log.statements, &json));
        }
        log.statements = log.statements.saturating_add(1);
    }
    if profile.is_some() {
        discard(&prof_file);
        let off = "PRAGMA disable_profiling";
        conn.execute_batch(off).map_err(script_err(off))?;
    }
    Ok(log)
}

/// Reads and executes a `.sql` file via [`run_script`].
///
/// # Errors
///
/// Returns [`ScriptError`] if the file cannot be read, or from [`run_script`].
pub fn run_script_file(
    conn: &Connection,
    path: &Path,
    params: &Params,
) -> Result<ScriptLog, ScriptError> {
    let sql = std::fs::read_to_string(path)
        .map_err(script_caused(ScriptKind::Read(path.to_path_buf())))?;
    run_script(conn, &sql, params)
}

/// Streams Arrow [`arrow::record_batch::RecordBatch`]es for `sql` to `each` without collecting.
///
/// # Errors
///
/// Returns [`QueryError`] (converted into `E`) if preparing or executing fails, or the error
/// `each` returns.
pub fn stream_batches<E: From<QueryError>>(
    conn: &Connection,
    sql: &str,
    mut each: impl FnMut(arrow::record_batch::RecordBatch) -> Result<(), E>,
) -> Result<usize, E> {
    let mut stmt = conn.prepare(sql).map_err(query_err(sql))?;
    let batches = stmt.stream_arrow([]).map_err(query_err(sql))?;
    let mut rows = 0usize;
    for b in batches {
        let b = b.map_err(query_err(sql))?;
        rows = rows.saturating_add(b.num_rows());
        each(b)?;
    }
    Ok(rows)
}

/// Executes `COPY (<select>) TO '<path>' (FORMAT parquet, COMPRESSION <compression>)`.
///
/// # Errors
///
/// Returns [`CopyError`] for an invalid compression name, or on query failure (removing any
/// partial output file).
pub fn copy_to_parquet(
    conn: &Connection,
    select: &str,
    path: &Path,
    compression: &str,
) -> Result<usize, CopyError> {
    if !compression.chars().all(|c| c.is_ascii_alphanumeric()) {
        let kind = CopyKind::Compression(compression.to_string());
        return Err(CopyError::new(kind));
    }
    let sql = format!(
        "COPY ({select}) TO {} (FORMAT parquet, COMPRESSION {compression})",
        quote(&path.display().to_string())
    );
    let n = conn
        .query_row(&sql, [], |r| r.get::<_, i64>(0))
        .map_err(|e| {
            discard(path);
            CopyError::caused_by(CopyKind::Statement(shorten(&sql)), e)
        })?;
    Ok(usize::try_from(n).unwrap_or(0))
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "duckdb::types::ValueRef is #[non_exhaustive]"
)]
fn json_of(v: duckdb::types::ValueRef<'_>) -> serde_json::Value {
    use duckdb::types::ValueRef as V;
    use serde_json::Value as J;
    match v {
        V::Null => J::Null,
        V::Boolean(b) => J::Bool(b),
        V::TinyInt(n) => J::from(n),
        V::SmallInt(n) => J::from(n),
        V::Int(n) => J::from(n),
        V::BigInt(n) => J::from(n),
        V::UTinyInt(n) => J::from(n),
        V::USmallInt(n) => J::from(n),
        V::UInt(n) => J::from(n),
        V::UBigInt(n) => J::from(n),
        V::HugeInt(n) => i64::try_from(n).map_or_else(|_| J::String(n.to_string()), J::from),
        V::UHugeInt(n) => u64::try_from(n).map_or_else(|_| J::String(n.to_string()), J::from),
        V::Float(f) => serde_json::Number::from_f64(f64::from(f)).map_or(J::Null, J::Number),
        V::Double(f) => serde_json::Number::from_f64(f).map_or(J::Null, J::Number),
        V::Text(t) => J::String(String::from_utf8_lossy(t).into_owned()),
        other => J::String(format!("{other:?}")),
    }
}

/// Executes `sql` and returns all rows as JSON object maps.
///
/// # Errors
///
/// Returns [`QueryError`] if preparing or reading rows fails.
pub fn query_json_rows(
    conn: &Connection,
    sql: &str,
) -> Result<Vec<serde_json::Map<String, serde_json::Value>>, QueryError> {
    let mut stmt = conn.prepare(sql).map_err(query_err(sql))?;
    let mut rows = stmt.query([]).map_err(query_err(sql))?;
    let names: Vec<String> = rows
        .as_ref()
        .map(duckdb::Statement::column_names)
        .unwrap_or_default();
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(query_err(sql))? {
        let mut m = serde_json::Map::new();
        for (i, n) in names.iter().enumerate() {
            m.insert(n.clone(), json_of(row.get_ref(i).map_err(query_err(sql))?));
        }
        out.push(m);
    }
    Ok(out)
}

/// Active DuckDB connection and interrupt handle passed to [`run_session`] closures.
#[non_exhaustive]
pub struct Session<'a> {
    /// Open DuckDB connection.
    pub conn: &'a Connection,
    /// Handle used to interrupt an in-flight query.
    pub interrupt: Arc<InterruptHandle>,
}

impl std::fmt::Debug for Session<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("conn", &self.conn)
            .finish_non_exhaustive()
    }
}

mod cwd {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard};

    static PROCESS_CWD: Mutex<()> = Mutex::new(());

    pub(super) struct Entered {
        restore: Option<PathBuf>,
        _guard: Option<MutexGuard<'static, ()>>,
    }

    impl Drop for Entered {
        fn drop(&mut self) {
            if let Some(p) = &self.restore {
                // The previous directory may be gone; there is nowhere else to report it.
                drop(std::env::set_current_dir(p));
            }
        }
    }

    /// Changes this thread's working directory, or, where the platform or sandbox cannot, the
    /// process's, one session at a time.
    pub(super) fn enter(dir: &Path) -> std::io::Result<Entered> {
        #[cfg(target_os = "linux")]
        if nix::sched::unshare(nix::sched::CloneFlags::CLONE_FS).is_ok() {
            std::env::set_current_dir(dir)?;
            return Ok(Entered {
                restore: None,
                _guard: None,
            });
        }
        let guard = PROCESS_CWD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let restore = std::env::current_dir().ok();
        std::env::set_current_dir(dir)?;
        Ok(Entered {
            restore,
            _guard: Some(guard),
        })
    }
}

fn enter_dir(dir: &Path) -> Result<cwd::Entered, SessionError> {
    cwd::enter(dir)
        .map_err(|e| SessionError::caused_by(SessionKind::Directory(dir.to_path_buf()), e))
}

/// Opens a connection on the current thread and hands it to `f`.
fn open_session<T, E: From<SessionError>>(
    cfg: &DuckConfig,
    publish: impl FnOnce(Arc<InterruptHandle>),
    f: impl FnOnce(&Session<'_>) -> Result<T, E>,
) -> Result<T, E> {
    let _cwd = cfg.dir.as_deref().map(enter_dir).transpose()?;
    let conn = connect(cfg).map_err(|e| SessionError::caused_by(SessionKind::Connect, e))?;
    let interrupt = conn.interrupt_handle();
    publish(Arc::clone(&interrupt));
    f(&Session {
        conn: &conn,
        interrupt,
    })
}

/// Runs `f` synchronously on a dedicated thread with a connection configured from `cfg`.
///
/// # Errors
///
/// Returns [`SessionError`] (converted into `E`) if the session cannot be run or `f` panics, or
/// the error `f` returns.
pub fn run_session_blocking<T: Send, E: From<SessionError> + Send>(
    cfg: &DuckConfig,
    f: impl FnOnce(&Session<'_>) -> Result<T, E> + Send,
) -> Result<T, E> {
    std::thread::scope(|s| {
        s.spawn(|| open_session(cfg, |_| {}, f))
            .join()
            .unwrap_or_else(|_| Err(SessionError::new(SessionKind::Panicked).into()))
    })
}

#[derive(Default)]
struct Cancel {
    interrupt: Mutex<Option<Arc<InterruptHandle>>>,
    cancelled: AtomicBool,
}

impl Cancel {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Arc<InterruptHandle>>> {
        self.interrupt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Interrupts the session when the future awaiting it is dropped.
struct StopOnDrop(Arc<Cancel>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        // Also runs after completion, when there is nothing left to interrupt.
        let slot = self.0.slot();
        self.0.cancelled.store(true, Ordering::SeqCst);
        if let Some(h) = slot.as_ref() {
            h.interrupt();
        }
    }
}

/// Runs `f` on a dedicated thread without blocking the Tokio runtime, interrupting the DuckDB
/// connection if the returned future is dropped.
///
/// # Errors
///
/// Returns [`SessionError`] (converted into `E`) if the session cannot be run or `f` panics, or
/// the error `f` returns.
pub async fn run_session<T, E>(
    cfg: DuckConfig,
    f: impl FnOnce(&Session<'_>, &AtomicBool) -> Result<T, E> + Send + 'static,
) -> Result<T, E>
where
    T: Send + 'static,
    E: From<SessionError> + Send + 'static,
{
    let cancel = Arc::new(Cancel::default());
    let _stop = StopOnDrop(Arc::clone(&cancel));
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let publish = |h| *cancel.slot() = Some(h);
        let result = open_session(&cfg, publish, |s| {
            // Dropped while the connection was opening: nobody is left to run this for.
            let wanted = !cancel.cancelled.load(Ordering::SeqCst);
            wanted.then(|| f(s, &cancel.cancelled)).transpose()
        });
        if let Some(result) = result.transpose() {
            // A dropped receiver means the caller no longer wants the result.
            drop(tx.send(result));
        }
    });
    // The sender is only dropped without sending when the thread unwinds.
    rx.await
        .unwrap_or_else(|_| Err(SessionError::new(SessionKind::Panicked).into()))
}

#[cfg(test)]
mod tests {
    use super::{SessionError, SessionKind};

    #[test]
    fn a_session_that_could_not_connect_should_not_report_a_panic() {
        assert!(!SessionError::new(SessionKind::Connect).is_panic());
    }
}
