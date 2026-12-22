//! Steps for `fetch` workflows, against an in-process HTTP server.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use cucumber::{gherkin::Step, given, then, when};
use jackdaw::testing::TestEngine;
use jackdaw_workflow_library::data::{QueryJson, QueryJsonInput};
use jackdaw_workflow_library::fetch::{
    FetchBatch, FetchFile, FetchFileTask, FetchSpec, Fetched, fetch_file,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::steps::{Failure, LibraryWorld};

#[derive(Debug, Clone)]
enum Route {
    Status(u16, Vec<u8>),
    Stall,
}

#[derive(Debug, Default)]
struct Served {
    routes: Mutex<HashMap<String, Route>>,
    requests: Mutex<Vec<String>>,
}

#[derive(Debug, Default)]
pub(crate) struct State {
    served: Arc<Served>,
    base_url: Option<String>,
    fetched: Option<Fetched>,
    batch: Vec<Fetched>,
}

async fn answer(mut socket: tokio::net::TcpStream, served: Arc<Served>) {
    let mut buf = [0u8; 4096];
    let Ok(n) = socket.read(&mut buf).await else {
        return;
    };
    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
    let mut words = request.split_whitespace();
    let method = words.next().unwrap_or("GET").to_string();
    let path = words.next().unwrap_or("/").to_string();
    served
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(request.to_ascii_lowercase());
    let route = served
        .routes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&path)
        .cloned();
    let (status, body) = match route {
        Some(Route::Status(status, body)) => (status, body),
        Some(Route::Stall) => return std::future::pending().await,
        None => (404, b"not found".to_vec()),
    };
    let header = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // The client may hang up early; that is its business.
    drop(socket.write_all(header.as_bytes()).await);
    if method != "HEAD" {
        drop(socket.write_all(&body).await);
    }
    drop(socket.shutdown().await);
}

async fn serve(world: &mut LibraryWorld, path: String, route: Route) {
    if world.fetch.base_url.is_none() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        world.fetch.base_url = Some(format!("http://{}", listener.local_addr().expect("addr")));
        let served = Arc::clone(&world.fetch.served);
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(answer(socket, Arc::clone(&served)));
            }
        });
    }
    world
        .fetch
        .served
        .routes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(path, route);
}

fn url(world: &LibraryWorld, path: &str) -> String {
    format!("{}{path}", world.fetch.base_url.as_ref().expect("server"))
}

/// Runs `spec` directly, keeping the typed error.
async fn fetch(world: &mut LibraryWorld, spec: FetchSpec) {
    match fetch_file(&spec).await {
        Ok(fetched) => world.fetch.fetched = Some(fetched),
        Err(e) => {
            world.failure = Some(Failure::of(
                &e,
                e.backtrace(),
                &[
                    (e.is_retryable(), "retryable"),
                    (e.is_invalid_input(), "invalid"),
                ],
            ));
        }
    }
}

/// Runs `spec` as a workflow, falling back to the direct call to inspect a failure.
async fn fetch_workflow(world: &mut LibraryWorld, mut spec: FetchSpec) {
    // A download that never reports back should fail the scenario, not stall the run.
    spec.timeout_s = 20.0;
    let engine = TestEngine::builder()
        .task(FetchFileTask)
        .workflow::<FetchFile>()
        .build()
        .expect("engine");
    let handle = engine
        .execute(FetchFile::run, spec.clone())
        .await
        .expect("start");
    match handle.await {
        Ok(fetched) => world.fetch.fetched = Some(fetched),
        Err(_) => fetch(world, spec).await,
    }
}

#[given(regex = r#"^the server serves "([^"]+)" as "([^"]*)"$"#)]
async fn given_serves(world: &mut LibraryWorld, path: String, body: String) {
    serve(world, path, Route::Status(200, body.into_bytes())).await;
}

#[given(regex = r#"^the server answers "([^"]+)" with status (\d+)$"#)]
async fn given_status(world: &mut LibraryWorld, path: String, status: u16) {
    serve(world, path, Route::Status(status, b"unavailable".to_vec())).await;
}

#[given(regex = r#"^the server never answers "([^"]+)"$"#)]
async fn given_stall(world: &mut LibraryWorld, path: String) {
    serve(world, path, Route::Stall).await;
}

#[when(regex = r#"^I fetch "([^"]+)" into "([^"]+)"$"#)]
async fn when_fetch(world: &mut LibraryWorld, path: String, dest: String) {
    let spec = FetchSpec::new(url(world, &path), world.path(&dest));
    fetch_workflow(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" into "([^"]+)" with$"#)]
async fn when_fetch_with(world: &mut LibraryWorld, path: String, dest: String, step: &Step) {
    let mut json: serde_json::Value =
        serde_json::from_str(step.docstring().expect("options")).expect("json");
    json["sources"] = serde_json::json!([url(world, &path)]);
    json["dest"] = serde_json::json!(world.path(&dest));
    fetch(world, serde_json::from_value(json).expect("spec")).await;
}

#[when(regex = r"^I fetch the specification$")]
async fn when_fetch_spec(world: &mut LibraryWorld, step: &Step) {
    let mut spec: FetchSpec =
        serde_json::from_str(step.docstring().expect("spec")).expect("spec json");
    if spec.dest.as_os_str() != ".." {
        spec.dest = world.work_dir().join(&spec.dest);
    }
    fetch(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" mirrored at "([^"]+)" into "([^"]+)"$"#)]
async fn when_mirrored(world: &mut LibraryWorld, primary: String, mirror: String, dest: String) {
    let spec =
        FetchSpec::new(url(world, &primary), world.path(&dest)).with_mirrors([url(world, &mirror)]);
    fetch_workflow(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" into "([^"]+)" expecting an all-zero sha256$"#)]
async fn when_bad_sha(world: &mut LibraryWorld, path: String, dest: String) {
    let spec = FetchSpec::new(url(world, &path), world.path(&dest)).with_sha256("0".repeat(64));
    fetch_workflow(world, spec).await;
}

#[when(regex = r#"^I fetch "([^"]+)" into "([^"]+)" expecting the sha256 "([^"]+)"$"#)]
async fn when_good_sha(world: &mut LibraryWorld, path: String, dest: String, sha: String) {
    let spec = FetchSpec::new(url(world, &path), world.path(&dest)).with_sha256(sha);
    fetch_workflow(world, spec).await;
}

#[when(regex = r#"^I fetch the local file "([^"]+)" as "(file URI|path)" into "([^"]+)"$"#)]
async fn when_local(world: &mut LibraryWorld, src: String, form: String, dest: String) {
    let path = world.path(&src).display().to_string();
    let uri = if form == "path" {
        path
    } else {
        format!("file://{path}")
    };
    let spec = FetchSpec::new(uri, world.path(&dest));
    fetch(world, spec).await;
}

#[when(regex = r#"^I fetch the batch "([^"]+)" and "([^"]+)" into "([^"]+)"$"#)]
async fn when_batch(world: &mut LibraryWorld, a: String, b: String, dir: String) {
    let dir = world.path(&dir);
    let specs: Vec<FetchSpec> = [a, b]
        .iter()
        .map(|p| FetchSpec::new(url(world, p), dir.join(p.trim_start_matches('/'))))
        .collect();
    let engine = TestEngine::builder()
        .task(FetchFileTask)
        .workflow::<FetchFile>()
        .workflow::<FetchBatch>()
        .build()
        .expect("engine");
    let handle = engine.execute(FetchBatch::run, specs).await.expect("start");
    world.fetch.batch = handle.await.expect("batch");
}

#[then(regex = r"^the fetch (transfers|reuses) (\d+) bytes$")]
fn then_fetched(world: &mut LibraryWorld, how: String, bytes: u64) {
    let fetched = world.fetch.fetched.as_ref().expect("fetch succeeded");
    assert_eq!(fetched.bytes, bytes);
    assert_eq!(fetched.skipped, how == "reuses");
    assert_eq!(fetched.seconds > 0.0, how == "transfers");
}

#[then(regex = r#"^the server saw the user agent "([^"]+)"$"#)]
fn then_user_agent(world: &mut LibraryWorld, agent: String) {
    let requests = world
        .fetch
        .served
        .requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let header = format!("user-agent: {agent}");
    assert!(
        !requests.is_empty() && requests.iter().all(|r| r.contains(&header)),
        "{requests:?}"
    );
}

#[then(regex = r#"^the fetch fails (retryably|permanently) mentioning "([^"]+)"$"#)]
fn then_fetch_fails(world: &mut LibraryWorld, how: String, text: String) {
    let failure = world.failed();
    failure.assert_mentions(&text);
    assert_eq!(
        failure.flags.contains(&"retryable"),
        how == "retryably",
        "{failure:?}"
    );
    assert!(!failure.flags.contains(&"invalid"), "{failure:?}");
}

#[then(regex = r#"^the fetch is rejected as invalid mentioning "([^"]+)"$"#)]
fn then_invalid(world: &mut LibraryWorld, text: String) {
    let failure = world.failed();
    failure.assert_mentions(&text);
    assert_eq!(failure.flags, ["invalid"]);
}

#[then(regex = r"^the batch returns (\d+) files$")]
fn then_batch(world: &mut LibraryWorld, count: usize) {
    assert_eq!(world.fetch.batch.len(), count);
}

#[then(regex = r"^an engine built with the library's registration runs a fetch and a query$")]
async fn then_registered(world: &mut LibraryWorld) {
    let engine = jackdaw_workflow_library::register(jackdaw::prelude::Engine::builder())
        .build()
        .expect("engine");
    let spec = FetchSpec::new(
        world.path("src/local.txt").display().to_string(),
        world.path("copied"),
    );
    let fetched = engine
        .execute(FetchFile::run, spec)
        .await
        .expect("start")
        .await
        .expect("fetch");
    assert_eq!(fetched.bytes, 11);
    let rows = engine
        .execute(
            QueryJson::run,
            QueryJsonInput::new(world.work_dir(), "SELECT 1 AS one"),
        )
        .await
        .expect("start")
        .await
        .expect("query");
    assert_eq!(rows[0].get("one"), Some(&serde_json::json!(1)));
}
