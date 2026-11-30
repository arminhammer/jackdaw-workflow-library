//! A request-recording HTTP server and the steps for the request header scenarios.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::needless_pass_by_value
)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cucumber::{given, then, when};
use jackdaw::testing::TestEngine;
use jackdaw_workflow_library::fetch::{
    FetchError, FetchFile, FetchFileTask, FetchSpec, fetch_file,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::steps::LibraryWorld;

/// Environment variable the scenarios read their API key from; set by the test binary.
pub const KEY_VAR: &str = "JWL_TEST_API_KEY";
/// Not a real key.
pub const KEY: &str = "not-a-real-key-5f3a9c";

/// State of the header scenarios.
#[derive(Default)]
pub struct HeadersState {
    servers: HashMap<String, Recorder>,
    spec: Option<FetchSpec>,
    last: Option<Result<(), FetchError>>,
    history: String,
}

/// One recording server.
#[derive(Clone)]
struct Recorder {
    url: String,
    body: Arc<Vec<u8>>,
    /// request heads, lower-cased
    requests: Arc<Mutex<Vec<String>>>,
    /// path to `Location`
    redirects: Arc<Mutex<HashMap<String, String>>>,
    /// bytes sent before a response stalls (0: never)
    stall_after: Arc<AtomicUsize>,
    mode: Mode,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Serve,
    Unavailable,
    EchoKey,
}

async fn reply(socket: &mut TcpStream, head: &str) {
    let text = format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = socket.write_all(text.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn answer(mut socket: TcpStream, server: Recorder) {
    let mut buf = [0u8; 4096];
    let Ok(n) = socket.read(&mut buf).await else {
        return;
    };
    let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
    let request = raw.to_ascii_lowercase();
    server
        .requests
        .lock()
        .expect("requests")
        .push(request.clone());
    let path = raw.split_whitespace().nth(1).unwrap_or("/").to_string();
    if server.mode == Mode::Unavailable {
        return reply(&mut socket, "503 Service Unavailable").await;
    }
    if server.mode == Mode::EchoKey {
        let key = request
            .lines()
            .find_map(|l| l.strip_prefix("api_key: "))
            .unwrap_or_default();
        // nothing listens on port 1
        let to = format!("302 Found\r\nLocation: http://127.0.0.1:1/{key}?key={key}");
        return reply(&mut socket, &to).await;
    }
    let redirect = server
        .redirects
        .lock()
        .expect("redirects")
        .get(&path)
        .cloned();
    if let Some(to) = redirect {
        return reply(&mut socket, &format!("302 Found\r\nLocation: {to}")).await;
    }
    if path != "/file.bin" {
        return reply(&mut socket, "404 Not Found").await;
    }
    let total = server.body.len();
    let range = range_start(&request);
    let start = range.unwrap_or(0);
    if start >= total {
        let head = format!("416 Range Not Satisfiable\r\nContent-Range: bytes */{total}");
        return reply(&mut socket, &head).await;
    }
    let status = if range.is_some() {
        format!(
            "206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}",
            total - 1
        )
    } else {
        "200 OK".to_string()
    };
    let part = &server.body[start..];
    let head = format!(
        "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        part.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    if request.starts_with("head") {
        return;
    }
    let stall = server.stall_after.load(Ordering::SeqCst);
    if stall > 0 && stall < part.len() {
        let _ = socket.write_all(&part[..stall]).await;
        let _ = socket.flush().await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    } else {
        let _ = socket.write_all(part).await;
    }
    let _ = socket.shutdown().await;
}

fn range_start(request: &str) -> Option<usize> {
    request
        .lines()
        .find_map(|l| l.strip_prefix("range: bytes="))
        .and_then(|r| r.split_once('-')?.0.trim().parse().ok())
}

async fn start(world: &mut LibraryWorld, name: String, size: usize, stall: usize, mode: Mode) {
    capture_logs();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let server = Recorder {
        url: format!("http://{}", listener.local_addr().expect("addr")),
        body: Arc::new((0..=250u8).cycle().take(size).collect()),
        requests: Arc::default(),
        redirects: Arc::default(),
        stall_after: Arc::new(AtomicUsize::new(stall)),
        mode,
    };
    let accepting = server.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, accepting.clone()));
        }
    });
    world.headers.servers.insert(name, server);
}

/// Everything logged by any scenario so far, at every level.
fn logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(Arc::default)
}

struct LogWriter;

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        logs().lock().expect("logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    // only the first call installs it
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
        .with_ansi(false)
        .with_writer(|| LogWriter)
        .try_init();
}

fn server<'a>(world: &'a LibraryWorld, name: &str) -> &'a Recorder {
    world.headers.servers.get(name).expect("a server")
}

fn requests(world: &LibraryWorld, name: &str) -> Vec<String> {
    server(world, name)
        .requests
        .lock()
        .expect("requests")
        .clone()
}

fn keyed(world: &mut LibraryWorld, name: &str, path: &str, rel: &str) -> FetchSpec {
    let url = format!("{}{path}", server(world, name).url);
    let mut spec =
        FetchSpec::new(url, world.work_dir().join(rel)).with_env_header("api_key", KEY_VAR);
    spec.timeout_s = 20.0;
    spec
}

async fn run(world: &mut LibraryWorld, spec: FetchSpec) {
    world.headers.last = Some(fetch_file(&spec).await.map(|_| ()));
    world.headers.spec = Some(spec);
}

async fn run_workflow(world: &mut LibraryWorld, spec: FetchSpec) {
    let engine = TestEngine::builder()
        .task(FetchFileTask)
        .workflow::<FetchFile>()
        .build()
        .expect("engine");
    let handle = engine
        .execute(FetchFile::run, spec.clone())
        .await
        .expect("start");
    let id = handle.id().to_string();
    let outcome = handle.await;
    let history = engine.history(&id).await.expect("history");
    assert!(!history.is_empty());
    world.headers.history = format!("{history:?}");
    world.headers.last = Some(
        outcome
            .map(|_| ())
            .map_err(|e| FetchError::Fatal(e.to_string())),
    );
    world.headers.spec = Some(spec);
}

fn digest(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

#[given(regex = r#"^a recording server "([^"]+)" serving (\d+) bytes$"#)]
async fn serving(world: &mut LibraryWorld, name: String, size: usize) {
    start(world, name, size, 0, Mode::Serve).await;
}

#[given(
    regex = r#"^a recording server "([^"]+)" serving (\d+) bytes that stalls after (\d+) bytes$"#
)]
async fn stalling(world: &mut LibraryWorld, name: String, size: usize, stall: usize) {
    start(world, name, size, stall, Mode::Serve).await;
}

#[given(regex = r#"^a recording server "([^"]+)" answering 503$"#)]
async fn unavailable(world: &mut LibraryWorld, name: String) {
    start(world, name, 0, 0, Mode::Unavailable).await;
}

#[given(
    regex = r#"^a recording server "([^"]+)" that redirects to an unreachable URL holding the key it received$"#
)]
async fn echoing(world: &mut LibraryWorld, name: String) {
    start(world, name, 0, 0, Mode::EchoKey).await;
}

#[given(regex = r#"^"([^"]+)" redirects "([^"]+)" to its own file$"#)]
fn own_redirect(world: &mut LibraryWorld, name: String, path: String) {
    let server = server(world, &name);
    server
        .redirects
        .lock()
        .expect("redirects")
        .insert(path, "/file.bin".into());
}

#[given(
    regex = r#"^"([^"]+)" redirects "([^"]+)" to the file of "([^"]+)" by (address|localhost)$"#
)]
fn other_redirect(
    world: &mut LibraryWorld,
    name: String,
    path: String,
    other: String,
    host: String,
) {
    let mut to = format!("{}/file.bin", server(world, &other).url);
    if host == "localhost" {
        to = to.replace("127.0.0.1", "localhost");
    }
    server(world, &name)
        .redirects
        .lock()
        .expect("redirects")
        .insert(path, to);
}

#[given(regex = r#"^a partial of the first (\d+) served bytes for "([^"]+)"$"#)]
async fn partial(world: &mut LibraryWorld, size: usize, rel: String) {
    let bytes: Vec<u8> = (0..=250u8).cycle().take(size).collect();
    let path = world.work_dir().join(format!("{rel}.part.part"));
    tokio::fs::create_dir_all(path.parent().expect("parent"))
        .await
        .expect("mkdir");
    tokio::fs::write(path, bytes).await.expect("write");
}

#[when(regex = r#"^I fetch "([^"]+)" with the key header to "([^"]+)"$"#)]
async fn fetch_keyed(world: &mut LibraryWorld, name: String, rel: String) {
    let spec = keyed(world, &name, "/file.bin", &rel);
    run(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" path "([^"]+)" with the key header to "([^"]+)"$"#)]
async fn fetch_path(world: &mut LibraryWorld, name: String, path: String, rel: String) {
    let spec = keyed(world, &name, &path, &rel);
    run(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" with the key header and mirror "([^"]+)" to "([^"]+)"$"#)]
async fn fetch_mirror(world: &mut LibraryWorld, name: String, mirror: String, rel: String) {
    let url = format!("{}/file.bin", server(world, &mirror).url);
    let spec = keyed(world, &name, "/file.bin", &rel).with_mirrors([url]);
    run(world, spec).await;
}

#[when(
    regex = r#"^I fetch "([^"]+)" path "([^"]+)" with the key header and mirror "([^"]+)" to "([^"]+)"$"#
)]
async fn fetch_path_mirror(
    world: &mut LibraryWorld,
    name: String,
    path: String,
    mirror: String,
    rel: String,
) {
    let url = format!("{}/file.bin", server(world, &mirror).url);
    let spec = keyed(world, &name, &path, &rel).with_mirrors([url]);
    run(world, spec).await;
}

#[when(regex = r#"^I run the FetchFile workflow for "([^"]+)" with the key header to "([^"]+)"$"#)]
async fn workflow_keyed(world: &mut LibraryWorld, name: String, rel: String) {
    let spec = keyed(world, &name, "/file.bin", &rel);
    run_workflow(world, spec).await;
}

#[when(regex = r#"^I run a stored spec without headers for "([^"]+)" to "([^"]+)"$"#)]
async fn stored(world: &mut LibraryWorld, name: String, rel: String) {
    let url = format!("{}/file.bin", server(world, &name).url);
    let json = serde_json::json!({ "sources": [url], "dest": world.work_dir().join(rel) });
    let spec: FetchSpec = serde_json::from_value(json).expect("an old spec");
    run_workflow(world, spec).await;
}

#[when(
    regex = r#"^I fetch "([^"]+)" with a header from the unset variable "([^"]+)" to "([^"]+)"$"#
)]
async fn unset(world: &mut LibraryWorld, name: String, var: String, rel: String) {
    let url = format!("{}/file.bin", server(world, &name).url);
    let spec = FetchSpec::new(url, world.work_dir().join(rel)).with_env_header("api_key", var);
    run(world, spec).await;
}

#[when(
    regex = r#"^I fetch "([^"]+)" with the key header to "([^"]+)" with a (\d+) second timeout$"#
)]
async fn timed(world: &mut LibraryWorld, name: String, rel: String, seconds: u32) {
    let mut spec = keyed(world, &name, "/file.bin", &rel);
    spec.timeout_s = f64::from(seconds);
    run(world, spec).await;
}

#[when(
    regex = r#"^"([^"]+)" stops stalling and I fetch it with the key header to "([^"]+)" again$"#
)]
async fn unstall(world: &mut LibraryWorld, name: String, rel: String) {
    server(world, &name).stall_after.store(0, Ordering::SeqCst);
    fetch_keyed(world, name, rel).await;
}

#[when(
    regex = r#"^I fetch "([^"]+)" with the key header and the (right|wrong) sha256 to "([^"]+)"$"#
)]
async fn right_sha(world: &mut LibraryWorld, name: String, which: String, rel: String) {
    let sha = if which == "right" {
        digest(&server(world, &name).body)
    } else {
        "0".repeat(64)
    };
    let spec = keyed(world, &name, "/file.bin", &rel).with_sha256(sha);
    run(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" with the key header and a wrong sha256 to "([^"]+)"$"#)]
async fn wrong_sha(world: &mut LibraryWorld, name: String, rel: String) {
    right_sha(world, name, "wrong".into(), rel).await;
}

#[when(regex = r#"^I fetch "([^"]+)" with the key header over (\d+) connections to "([^"]+)"$"#)]
async fn many(world: &mut LibraryWorld, name: String, n: usize, rel: String) {
    let mut spec = keyed(world, &name, "/file.bin", &rel);
    spec.max_connections = Some(n);
    run(world, spec).await;
}

#[then(regex = r#"^the keyed fetch succeeds and "([^"]+)" holds the served bytes$"#)]
async fn succeeds(world: &mut LibraryWorld, rel: String) {
    assert_eq!(world.headers.last, Some(Ok(())));
    let got = tokio::fs::read(world.work_dir().join(rel))
        .await
        .expect("read");
    let first = world.headers.servers.values().map(|s| s.body.clone());
    assert!(
        first.into_iter().any(|body| *body == got),
        "{} bytes differ from what was served",
        got.len()
    );
}

#[then(regex = r#"^every request to "([^"]+)" carried the key$"#)]
fn all_keyed(world: &mut LibraryWorld, name: String) {
    let got = requests(world, &name);
    let line = format!("\r\napi_key: {KEY}\r\n");
    assert!(
        !got.is_empty() && got.iter().all(|r| r.contains(&line)),
        "{got:?}"
    );
}

#[then(regex = r#"^no request to "([^"]+)" carried the key$"#)]
fn none_keyed(world: &mut LibraryWorld, name: String) {
    let got = requests(world, &name);
    assert!(
        !got.is_empty()
            && got
                .iter()
                .all(|r| !r.contains(KEY) && !r.contains("api_key")),
        "{got:?}"
    );
}

#[then(regex = r#"^"([^"]+)" got no request$"#)]
fn untouched(world: &mut LibraryWorld, name: String) {
    assert_eq!(requests(world, &name), Vec::<String>::new());
}

#[then(regex = r#"^"([^"]+)" got exactly (\d+) request$"#)]
fn count(world: &mut LibraryWorld, name: String, n: usize) {
    let got = requests(world, &name);
    assert_eq!(got.len(), n, "{got:?}");
}

#[then(regex = r#"^the last request to "([^"]+)" asked only for the missing bytes$"#)]
fn missing_only(world: &mut LibraryWorld, name: String) {
    let got = requests(world, &name);
    let last = got.last().expect("a request");
    assert!(range_start(last).is_some_and(|s| s > 0), "{last}");
}

#[then(regex = r"^the serialized spec names the variable but not the key$")]
fn serialized(world: &mut LibraryWorld) {
    let spec = world.headers.spec.as_ref().expect("a spec");
    for text in [
        serde_json::to_string(spec).expect("json"),
        format!("{spec:?}"),
    ] {
        assert!(text.contains(KEY_VAR) && !text.contains(KEY), "{text}");
    }
}

#[then(regex = r"^the workflow history does not hold the key$")]
fn history(world: &mut LibraryWorld) {
    let history = &world.headers.history;
    assert!(
        history.contains(KEY_VAR) && !history.contains(KEY),
        "{history}"
    );
}

#[then(regex = r"^no log line holds the key$")]
fn unlogged(_world: &mut LibraryWorld) {
    let logged = String::from_utf8_lossy(&logs().lock().expect("logs")).into_owned();
    assert!(!logged.is_empty(), "nothing was captured");
    let leaks: Vec<&str> = logged.lines().filter(|l| l.contains(KEY)).collect();
    assert!(leaks.is_empty(), "{leaks:?}");
}

#[then(regex = r#"^the keyed fetch fails for good, naming "([^"]+)"$"#)]
fn fatal(world: &mut LibraryWorld, text: String) {
    let last = world.headers.last.clone().expect("a fetch");
    let Err(FetchError::Fatal(message)) = last else {
        unreachable!("expected a fatal error, got {last:?}");
    };
    assert!(
        message.contains(&text) && !message.contains(KEY),
        "{message}"
    );
}

#[then(regex = r"^the keyed fetch fails with a retryable error$")]
fn retryable(world: &mut LibraryWorld) {
    let last = world.headers.last.clone().expect("a fetch");
    assert!(matches!(last, Err(FetchError::Retryable(_))), "{last:?}");
}

#[then(regex = r"^the keyed fetch fails with an error that does not hold the key$")]
fn clean_error(world: &mut LibraryWorld) {
    let last = world.headers.last.clone().expect("a fetch");
    let err = last.expect_err("a failure");
    let text = format!("{err} {err:?}");
    assert!(!text.contains(KEY), "{text}");
    // the fetch must have got as far as following the redirect
    assert!(!requests(world, "api").is_empty());
    assert!(requests(world, "api")[0].contains(KEY), "never sent");
}

#[then(regex = r#"^"([^"]+)" does not exist$"#)]
fn absent(world: &mut LibraryWorld, rel: String) {
    assert!(!world.work_dir().join(rel).exists());
}

#[then(regex = r"^a spec without headers serializes without a headers field$")]
fn unchanged(world: &mut LibraryWorld) {
    let spec = world.headers.spec.as_ref().expect("a spec");
    let json = serde_json::to_value(spec).expect("json");
    assert!(json.get("headers").is_none(), "{json}");
}
