//! Steps for connections, scripts and sessions.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

use cucumber::{gherkin::Step, then, when};
use jackdaw_workflow_library::data::duckdb::{
    ConnectError, CopyError, DuckConfig, Extension, Param, Params, QueryError, ScriptError,
    ScriptLog, Session, SessionError, bind_params, connect, copy_to_parquet, extension_cache,
    library_version, note_start, run_script, run_script_file, run_session, run_session_blocking,
    split_statements, starts_in, stream_batches,
};
use jackdaw_workflow_library::data::{SqlSource, SqlStep, run_sql_step};

use crate::steps::{Failure, LibraryWorld};

const SLOW_QUERY: &str = "SELECT count(*) FROM range(100000000) a, range(100000000) b \
                          WHERE a.range + b.range = 1";

#[derive(Debug, Default)]
pub(crate) struct State {
    conn: Option<std::sync::Mutex<duckdb::Connection>>,
    log: Option<ScriptLog>,
    statements: Vec<String>,
    batches: Vec<usize>,
    copied: usize,
    read: String,
    cwd: Option<PathBuf>,
    interrupted: Option<mpsc::Receiver<bool>>,
}

fn record_connect(world: &mut LibraryWorld, e: &ConnectError) {
    world.failure = Some(Failure::of(
        e,
        e.backtrace(),
        &[(e.is_extension(), "extension")],
    ));
}

fn record_script(world: &mut LibraryWorld, e: &ScriptError) {
    world.failure = Some(Failure::of(
        e,
        e.backtrace(),
        &[
            (e.is_bad_param(), "bad param"),
            (e.is_cancelled(), "cancelled"),
        ],
    ));
}

fn record_copy(world: &mut LibraryWorld, e: &CopyError) {
    world.failure = Some(Failure::of(
        e,
        e.backtrace(),
        &[(e.is_invalid_compression(), "compression")],
    ));
}

fn open(world: &mut LibraryWorld, cfg: &DuckConfig) {
    match connect(cfg) {
        Ok(conn) => world.session.conn = Some(std::sync::Mutex::new(conn)),
        Err(e) => record_connect(world, &e),
    }
}

fn with_conn<T>(world: &mut LibraryWorld, f: impl FnOnce(&duckdb::Connection) -> T) -> T {
    if world.session.conn.is_none() {
        // Relative paths in scripts must not land in the repository.
        let dir = world.work_dir();
        open(world, &DuckConfig::default());
        let conn = world.session.conn.as_mut().expect("conn");
        conn.get_mut()
            .expect("lock")
            .execute_batch(&format!("SET file_search_path = '{}'", dir.display()))
            .expect("search path");
    }
    let conn = world.session.conn.as_mut().expect("conn");
    f(conn.get_mut().expect("lock"))
}

fn setting(world: &mut LibraryWorld, name: &str) -> String {
    with_conn(world, |c| {
        c.query_row(
            &format!("SELECT current_setting('{name}')::VARCHAR"),
            [],
            |r| r.get(0),
        )
        .expect("setting")
    })
}

#[when(
    regex = r#"^I connect with (\d+) threads, a "([^"]+)" memory limit and a spill directory "([^"]+)"$"#
)]
fn when_connect(world: &mut LibraryWorld, threads: usize, memory: String, spill: String) {
    let mut cfg = DuckConfig::default();
    cfg.threads = Some(threads);
    cfg.memory_limit = Some(memory);
    cfg.temp_directory = Some(world.path(&spill));
    open(world, &cfg);
}

#[then(regex = r#"^the setting "([^"]+)" (is|ends with) "([^"]+)"$"#)]
fn then_setting(world: &mut LibraryWorld, name: String, how: String, expected: String) {
    let got = setting(world, &name);
    if how == "is" {
        assert_eq!(got, expected);
    } else {
        assert!(got.ends_with(&expected), "{got}");
    }
}

#[when(regex = r"^I connect with a bad (memory limit|spill directory|extension directory)$")]
fn when_bad_setting(world: &mut LibraryWorld, which: String) {
    let mut cfg = DuckConfig::default();
    if which == "extension directory" {
        cfg.extension_directory = Some("nul\0byte".into());
    } else if which == "memory limit" {
        cfg.memory_limit = Some("lots".into());
    } else {
        let blocker = world.path("blocker");
        std::fs::write(&blocker, "x").expect("write");
        cfg.temp_directory = Some(blocker.join("sub"));
    }
    open(world, &cfg);
}

#[then(regex = r#"^connecting fails mentioning "([^"]+)"$"#)]
fn then_connect_fails(world: &mut LibraryWorld, text: String) {
    let failure = world.failed();
    failure.assert_mentions(&text);
    assert_eq!(failure.flags, [""; 0], "{failure:?}");
}

#[when(regex = r#"^I connect with the extension "([^"]+)" into an unusable directory$"#)]
fn when_extension(world: &mut LibraryWorld, name: String) {
    let extension = match name.as_str() {
        "spatial" => Extension::Spatial,
        "httpfs" => Extension::Httpfs,
        _ => Extension::H3,
    };
    assert_eq!(extension.name(), name);
    let mut cfg = DuckConfig::default();
    let blocker = world.path("blocker");
    std::fs::write(&blocker, "x").expect("write");
    cfg.extension_directory = Some(blocker.join("extensions"));
    cfg.extensions = vec![extension];
    open(world, &cfg);
}

#[then(regex = r#"^connecting fails as an extension error mentioning "([^"]+)"$"#)]
fn then_extension_fails(world: &mut LibraryWorld, text: String) {
    let failure = world.failed();
    failure.assert_mentions(&text);
    assert_eq!(failure.flags, ["extension"]);
}

#[when(regex = r#"^I connect with the extension "spatial" from an empty repository$"#)]
fn when_repository(world: &mut LibraryWorld) {
    let mut cfg = DuckConfig::default();
    cfg.extension_directory = Some(world.path("extensions"));
    cfg.extension_repository = Some(world.path("empty-repo").display().to_string());
    cfg.extensions = vec![Extension::Spatial];
    open(world, &cfg);
}

#[then(regex = r#"^with HOME "([^"]+)" the extension cache is "([^"]+)"$"#)]
fn then_home_cache(_world: &mut LibraryWorld, home: String, expected: String) {
    temp_env::with_var("HOME", Some(home), || {
        assert_eq!(extension_cache(&DuckConfig::default()), expected);
    });
}

#[then(regex = r"^a configured extension directory is used as the cache$")]
fn then_configured_cache(_world: &mut LibraryWorld) {
    let mut cfg = DuckConfig::default();
    cfg.extension_directory = Some("/somewhere".into());
    assert_eq!(extension_cache(&cfg), "/somewhere");
}

#[then(regex = r#"^the DuckDB version starts with "([^"]+)"$"#)]
fn then_version(_world: &mut LibraryWorld, prefix: String) {
    assert!(library_version().expect("version").starts_with(&prefix));
}

fn script(world: &mut LibraryWorld, sql: &str, params: &Params) {
    match with_conn(world, |c| run_script(c, sql, params)) {
        Ok(log) => world.session.log = Some(log),
        Err(e) => record_script(world, &e),
    }
}

#[when(regex = r"^I run a script reading the parameters back$")]
fn when_params(world: &mut LibraryWorld, step: &Step) {
    let params = Params::from([
        ("t".to_string(), Param::from("ab")),
        ("o".to_string(), Param::from(String::from("cd"))),
        ("i".to_string(), Param::from(41_i64)),
        ("d".to_string(), Param::from(1.5_f64)),
        ("b".to_string(), Param::from(true)),
    ]);
    script(world, step.docstring().expect("sql"), &params);
}

#[when(regex = r#"^I bind a parameter named "([^"]*)"$"#)]
fn when_bind(world: &mut LibraryWorld, name: String) {
    let params = Params::from([(name, Param::from(1_i64))]);
    if let Err(e) = with_conn(world, |c| bind_params(c, &params)) {
        record_script(world, &e);
    }
}

#[then(regex = r"^the script fails as a bad parameter$")]
fn then_bad_param(world: &mut LibraryWorld) {
    assert_eq!(world.failed().flags, ["bad param"]);
    world.failed().assert_mentions("bad parameter name");
}

#[then(regex = r"^the script succeeds$")]
fn then_script_ok(world: &mut LibraryWorld) {
    assert!(world.failure.is_none(), "{:?}", world.failure);
}

#[when(regex = r#"^I split the script "(.*)"$"#)]
fn when_split(world: &mut LibraryWorld, script: String) {
    // Examples write newlines and quotes as JSON escapes.
    let script: String = serde_json::from_str(&format!("\"{script}\"")).expect("json string");
    world.session.statements = split_statements(&script);
}

#[then(regex = r"^the statements are (\[.*\])$")]
fn then_statements(world: &mut LibraryWorld, expected: String) {
    let expected: Vec<String> = serde_json::from_str(&expected).expect("json");
    assert_eq!(world.session.statements, expected);
}

#[when(regex = r"^I run the script$")]
fn when_script(world: &mut LibraryWorld, step: &Step) {
    let dir = world.work_dir();
    let sql = step
        .docstring()
        .expect("sql")
        .replace("'t.csv'", &format!("'{}'", dir.join("t.csv").display()));
    script(world, &sql, &Params::new());
}

const fn log(world: &LibraryWorld) -> &ScriptLog {
    world.session.log.as_ref().expect("script log")
}

#[then(regex = r"^the script ran (\d+) statements$")]
fn then_count(world: &mut LibraryWorld, count: usize) {
    assert_eq!(log(world).statements, count);
}

#[then(regex = r#"^the log shows "([^"]+)" once$"#)]
fn then_log_once(world: &mut LibraryWorld, text: String) {
    assert_eq!(
        log(world).text.matches(&text).count(),
        1,
        "{}",
        log(world).text
    );
    assert!(log(world).text.ends_with('\n'));
}

#[then(regex = r#"^the log does not show "([^"]+)"$"#)]
fn then_log_lacks(world: &mut LibraryWorld, text: String) {
    assert!(!log(world).text.contains(&text), "{}", log(world).text);
}

#[then(regex = r#"^the last rows are "([^"]+)"$"#)]
fn then_last_rows(world: &mut LibraryWorld, expected: String) {
    let rows: Vec<String> = log(world).last_rows.iter().map(|r| r.join(",")).collect();
    assert_eq!(rows.join(";"), expected);
}

#[then(regex = r"^(\d+) rows are kept$")]
fn then_kept(world: &mut LibraryWorld, count: usize) {
    assert_eq!(log(world).last_rows.len(), count);
}

#[when(regex = r#"^I run the script file "([^"]+)"$"#)]
fn when_script_file(world: &mut LibraryWorld, rel: String) {
    let path = world.path(&rel);
    match with_conn(world, |c| run_script_file(c, &path, &Params::new())) {
        Ok(log) => world.session.log = Some(log),
        Err(e) => record_script(world, &e),
    }
}

#[then(regex = r#"^the script fails mentioning "([^"]+)"$"#)]
fn then_script_fails(world: &mut LibraryWorld, text: String) {
    world.failed().assert_mentions(&text);
    assert_eq!(world.failed().flags, [""; 0]);
}

#[when(regex = r"^I run a failing statement of (\d+) characters$")]
fn when_long(world: &mut LibraryWorld, length: usize) {
    let sql = format!("SELECT {} FROM nowhere", "é".repeat(length));
    script(world, &sql, &Params::new());
}

#[then(regex = r"^the script fails with the statement cut to (\d+) characters$")]
fn then_cut(world: &mut LibraryWorld, length: usize) {
    let kept = "é".repeat(length.saturating_sub("SELECT ".len()));
    world
        .failed()
        .assert_mentions(&format!("statement failed: SELECT {kept}...: "));
}

#[when(regex = r#"^I stream "([^"]+)"$"#)]
fn when_stream(world: &mut LibraryWorld, sql: String) {
    let mut batches = Vec::new();
    let result: Result<usize, QueryError> = with_conn(world, |c| {
        stream_batches(c, &sql, |b| {
            batches.push(b.num_rows());
            Ok(())
        })
    });
    world.session.batches = batches;
    match result {
        Ok(rows) => world.session.copied = rows,
        Err(e) => {
            world.failure = Some(Failure::of(
                &e,
                e.backtrace(),
                &[(e.is_cancelled(), "cancelled")],
            ));
        }
    }
}

#[then(regex = r"^(\d+) rows arrived in several batches$")]
fn then_batches(world: &mut LibraryWorld, rows: usize) {
    assert!(world.session.batches.len() > 1);
    assert_eq!(world.session.batches.iter().sum::<usize>(), rows);
    assert_eq!(world.session.copied, rows);
}

#[then(regex = r#"^streaming fails mentioning "([^"]+)"$"#)]
fn then_stream_fails(world: &mut LibraryWorld, text: String) {
    world.failed().assert_mentions(&text);
    assert_eq!(world.failed().flags, [""; 0]);
}

#[when(regex = r#"^I copy "([^"]+)" to "([^"]+)" with compression "([^"]+)"$"#)]
fn when_copy(world: &mut LibraryWorld, select: String, rel: String, compression: String) {
    let path = world.path(&rel);
    match with_conn(world, |c| copy_to_parquet(c, &select, &path, &compression)) {
        Ok(rows) => world.session.copied = rows,
        Err(e) => record_copy(world, &e),
    }
}

#[then(regex = r"^(\d+) rows were copied$")]
fn then_copied(world: &mut LibraryWorld, rows: usize) {
    assert_eq!(world.session.copied, rows);
}

#[then(regex = r"^the copy is rejected for its compression$")]
fn then_compression(world: &mut LibraryWorld) {
    assert_eq!(world.failed().flags, ["compression"]);
    world.failed().assert_mentions("bad compression");
}

#[then(regex = r#"^the copy fails mentioning "([^"]+)"$"#)]
fn then_copy_fails(world: &mut LibraryWorld, text: String) {
    world.failed().assert_mentions(&text);
    assert_eq!(world.failed().flags, [""; 0]);
}

#[then(
    regex = r"^starts noted twice in one directory are counted as (\d+) and elsewhere as (\d+)$"
)]
fn then_starts(world: &mut LibraryWorld, here: usize, elsewhere: usize) {
    let dir = world.work_dir();
    note_start(&dir);
    note_start(&dir);
    assert_eq!(starts_in(&dir), here);
    assert_eq!(starts_in(&dir.join("other")), elsewhere);
}

fn read_text(session: &Session<'_>, file: &str) -> String {
    assert!(format!("{session:?}").contains("Session"));
    session
        .conn
        .query_row(
            &format!("SELECT content FROM read_text('{file}')"),
            [],
            |r| r.get(0),
        )
        .expect("read_text")
}

#[when(regex = r#"^I read "([^"]+)" through a blocking session$"#)]
fn when_session_read(world: &mut LibraryWorld, file: String) {
    world.session.cwd = std::env::current_dir().ok();
    let cfg = DuckConfig::in_dir(world.work_dir());
    world.session.read = run_session_blocking::<_, SessionError>(&cfg, |s| Ok(read_text(s, &file)))
        .expect("session");
}

#[cfg(target_os = "linux")]
fn forbid_unshare() {
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};
    let errno = u32::try_from(libc::EPERM).expect("errno");
    let filter: BpfProgram = SeccompFilter::new(
        std::iter::once((libc::SYS_unshare, Vec::new())).collect(),
        SeccompAction::Allow,
        SeccompAction::Errno(errno),
        std::env::consts::ARCH.try_into().expect("arch"),
    )
    .expect("filter")
    .try_into()
    .expect("bpf");
    seccompiler::apply_filter(&filter).expect("seccomp");
}

#[cfg(not(target_os = "linux"))]
fn forbid_unshare() {}

#[when(regex = r#"^I read "([^"]+)" through a session in a sandbox that forbids unshare$"#)]
fn when_sandboxed_read(world: &mut LibraryWorld, file: String) {
    world.session.cwd = std::env::current_dir().ok();
    let cfg = DuckConfig::in_dir(world.work_dir());
    // The filter applies to this new thread and the session thread it spawns.
    world.session.read = std::thread::spawn(move || {
        forbid_unshare();
        run_session_blocking::<_, SessionError>(&cfg, |s| Ok(read_text(s, &file))).expect("session")
    })
    .join()
    .expect("sandbox thread");
}

#[then(regex = r#"^the session read "([^"]+)"$"#)]
fn then_read(world: &mut LibraryWorld, expected: String) {
    assert_eq!(world.session.read, expected);
}

#[then(regex = r"^the process working directory is unchanged$")]
fn then_cwd(world: &mut LibraryWorld) {
    assert_eq!(std::env::current_dir().ok(), world.session.cwd);
}

#[when(regex = r"^a (blocking|async) session closure panics$")]
async fn when_panics(world: &mut LibraryWorld, kind: String) {
    let result: Result<(), SessionError> = if kind == "blocking" {
        run_session_blocking(&DuckConfig::default(), |_| panic!("boom"))
    } else {
        run_session(DuckConfig::default(), |_, _| panic!("boom")).await
    };
    let e = result.expect_err("panic");
    world.failure = Some(Failure::of(&e, e.backtrace(), &[(e.is_panic(), "panic")]));
}

#[then(regex = r"^the session fails as a panic$")]
fn then_panic(world: &mut LibraryWorld) {
    assert_eq!(world.failed().flags, ["panic"]);
    world.failed().assert_mentions("panicked");
}

/// Starts `work` in a session, then drops the session once it is under way.
async fn drop_while_running(
    world: &mut LibraryWorld,
    work: impl FnOnce(&Session<'_>) -> bool + Send + 'static,
) {
    let (started, mut running) = tokio::sync::oneshot::channel();
    let (done, interrupted) = mpsc::channel();
    let session =
        run_session::<(), SessionError>(DuckConfig::default(), move |s, cancelled: &AtomicBool| {
            started.send(()).expect("test is waiting");
            let was_interrupted = work(s);
            let flagged = cancelled.load(std::sync::atomic::Ordering::SeqCst);
            done.send(was_interrupted && flagged)
                .expect("test is waiting");
            Ok(())
        });
    tokio::select! {
        _ = session => panic!("the query finished before it could be dropped"),
        () = async {
            (&mut running).await.expect("started");
            tokio::time::sleep(Duration::from_millis(300)).await;
        } => {}
    }
    world.session.interrupted = Some(interrupted);
}

#[when(regex = r"^I drop a session while its query is running$")]
async fn when_drop_query(world: &mut LibraryWorld) {
    drop_while_running(world, |s| {
        run_script(s.conn, SLOW_QUERY, &Params::new())
            .is_err_and(|e| e.is_cancelled() && e.to_string().contains("interrupted"))
    })
    .await;
}

#[when(regex = r"^I drop a session while it is streaming$")]
async fn when_drop_stream(world: &mut LibraryWorld) {
    drop_while_running(world, |s| {
        let result: Result<usize, QueryError> = stream_batches(s.conn, SLOW_QUERY, |_| Ok(()));
        result.is_err_and(|e| e.is_cancelled() && e.to_string().contains("interrupted"))
    })
    .await;
}

#[then(regex = r"^the query reports that it was interrupted$")]
fn then_interrupted(world: &mut LibraryWorld) {
    let interrupted = world.session.interrupted.take().expect("session");
    let got = interrupted.recv_timeout(Duration::from_secs(60));
    assert_eq!(got, Ok(true));
}

#[when(regex = r"^I drop a session before it opens$")]
async fn when_drop_early(world: &mut LibraryWorld) {
    let (ran, interrupted) = mpsc::channel();
    let session = run_session::<(), SessionError>(DuckConfig::default(), move |_, _| {
        ran.send(true).expect("test is waiting");
        Ok(())
    });
    // Poll once, which starts the session thread, then drop it.
    tokio::select! {
        biased;
        result = session => panic!("finished in one poll: {result:?}"),
        () = std::future::ready(()) => {}
    }
    world.session.interrupted = Some(interrupted);
}

#[then(regex = r"^its closure never runs$")]
fn then_never_runs(world: &mut LibraryWorld) {
    let ran = world.session.interrupted.take().expect("session");
    // The channel closes when the session thread ends without having called the closure.
    assert_eq!(
        ran.recv_timeout(Duration::from_secs(60)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[then(regex = r"^the log is empty$")]
fn then_log_empty(world: &mut LibraryWorld) {
    assert_eq!(log(world).text, "");
}

#[then(regex = r#"^the log does not contain "([^"]+)"$"#)]
fn then_log_omits(world: &mut LibraryWorld, text: String) {
    assert!(!log(world).text.contains(&text), "{}", log(world).text);
}

#[when(regex = r"^I drop a SQL step while its query is running$")]
async fn when_drop_step(world: &mut LibraryWorld) {
    let dir = world.work_dir();
    let sql = format!("COPY (SELECT 1) TO 'partial.csv'; {SLOW_QUERY}");
    let step = SqlStep::new(&dir, "dropped", SqlSource::Inline(sql)).with_outputs(["partial.csv"]);
    let written = dir.join("partial.csv");
    tokio::select! {
        result = run_sql_step(&step, &[]) => panic!("finished before the drop: {result:?}"),
        () = async {
            let deadline = tokio::time::Instant::now().checked_add(Duration::from_secs(30));
            while !written.exists() {
                assert!(Some(tokio::time::Instant::now()) < deadline, "no partial output");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
    }
    // The step's thread writes its log only for a live caller; give it time to stop.
    tokio::time::sleep(Duration::from_millis(500)).await;
}
