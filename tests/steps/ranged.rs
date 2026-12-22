//! A range-capable HTTP server that can stall mid-body, and the steps for the resume scenarios.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cucumber::{given, then, when};
use jackdaw_workflow_library::fetch::{FetchSpec, fetch_file};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::steps::{Failure, LibraryWorld};

/// State of the range-capable server of one scenario.
#[derive(Debug)]
pub(crate) struct Ranged {
    url: String,
    body: Arc<Vec<u8>>,
    /// bytes sent before a response stalls (0: never)
    stall_after: Arc<AtomicUsize>,
    /// the start of every ranged or whole `GET`
    starts: Arc<Mutex<Vec<usize>>>,
    last: Option<Result<(), Failure>>,
}

async fn answer(
    mut socket: TcpStream,
    body: Arc<Vec<u8>>,
    stall_after: Arc<AtomicUsize>,
    starts: Arc<Mutex<Vec<usize>>>,
) {
    let mut buf = [0u8; 4096];
    let Ok(n) = socket.read(&mut buf).await else {
        return;
    };
    let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
    let head = request.starts_with("head");
    let range = request
        .lines()
        .find_map(|l| l.strip_prefix("range: bytes="))
        .and_then(|r| {
            let (a, b) = r.trim().split_once('-')?;
            Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()))
        });
    let total = body.len();
    let (start, end) = range.map_or((0, total), |(a, b)| {
        (a, b.map_or(total, |b| (b + 1).min(total)))
    });
    if !head {
        starts.lock().expect("starts").push(start);
    }
    if start >= total {
        let header = format!(
            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        drop(socket.write_all(header.as_bytes()).await);
        return;
    }
    let status = if range.is_some() {
        format!(
            "206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}",
            end - 1
        )
    } else {
        "200 OK".to_string()
    };
    let part = &body[start..end];
    let header = format!(
        "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        part.len()
    );
    drop(socket.write_all(header.as_bytes()).await);
    if head {
        return;
    }
    let stall = stall_after.load(Ordering::SeqCst);
    if stall > 0 && stall < part.len() {
        drop(socket.write_all(&part[..stall]).await);
        drop(socket.flush().await);
        tokio::time::sleep(Duration::from_secs(30)).await;
    } else {
        drop(socket.write_all(part).await);
    }
    drop(socket.shutdown().await);
}

async fn serve(size: usize, stall: usize) -> Ranged {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/file.bin", listener.local_addr().expect("addr"));
    let body: Arc<Vec<u8>> = Arc::new((0..=250u8).cycle().take(size).collect());
    let stall_after = Arc::new(AtomicUsize::new(stall));
    let starts = Arc::new(Mutex::new(Vec::new()));
    let (b, s, r) = (body.clone(), stall_after.clone(), starts.clone());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, b.clone(), s.clone(), r.clone()));
        }
    });
    Ranged {
        url,
        body,
        stall_after,
        starts,
        last: None,
    }
}

const fn ranged(world: &mut LibraryWorld) -> &mut Ranged {
    world.ranged.as_mut().expect("ranged server")
}

async fn run(world: &mut LibraryWorld, rel: &str, change: impl FnOnce(&mut FetchSpec)) {
    let dest = world.work_dir().join(rel);
    let server = ranged(world);
    let mut spec = FetchSpec::new(server.url.clone(), dest);
    spec.timeout_s = 20.0;
    change(&mut spec);
    server.last = Some(
        fetch_file(&spec)
            .await
            .map(drop)
            .map_err(|e| Failure::of_fetch(&e)),
    );
}

fn digest(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

#[given(regex = r"^a range-capable server serving (\d+) bytes$")]
async fn plain(world: &mut LibraryWorld, size: usize) {
    world.ranged = Some(serve(size, 0).await);
}

#[given(regex = r"^a range-capable server serving (\d+) bytes that stalls after (\d+) bytes$")]
async fn stalling(world: &mut LibraryWorld, size: usize, stall: usize) {
    world.ranged = Some(serve(size, stall).await);
}

#[given(regex = r#"^a leftover partial of (\d+) junk bytes for "([^"]+)"$"#)]
async fn leftover(world: &mut LibraryWorld, size: usize, rel: String) {
    let path = world.work_dir().join(format!("{rel}.part.part"));
    tokio::fs::create_dir_all(path.parent().expect("parent"))
        .await
        .expect("mkdir");
    tokio::fs::write(path, vec![0xAA; size])
        .await
        .expect("write");
}

#[when(regex = r#"^I fetch it to "([^"]+)" with a (\d+) second timeout$"#)]
async fn with_timeout(world: &mut LibraryWorld, rel: String, seconds: u32) {
    run(world, &rel, |s| s.timeout_s = f64::from(seconds)).await;
}

#[when(regex = r#"^the server stops stalling and I fetch it to "([^"]+)" again$"#)]
async fn again(world: &mut LibraryWorld, rel: String) {
    let server = ranged(world);
    server.stall_after.store(0, Ordering::SeqCst);
    server.starts.lock().expect("starts").clear();
    run(world, &rel, |_| {}).await;
}

#[when(regex = r#"^I fetch it to "([^"]+)" with a wrong sha256$"#)]
async fn wrong(world: &mut LibraryWorld, rel: String) {
    run(world, &rel, |s| s.sha256 = Some("0".repeat(64))).await;
}

#[when(regex = r#"^I fetch it to "([^"]+)" with the right sha256$"#)]
async fn right(world: &mut LibraryWorld, rel: String) {
    let sha = digest(&ranged(world).body);
    run(world, &rel, |s| s.sha256 = Some(sha)).await;
}

#[when(regex = r#"^I fetch it to "([^"]+)" over (\d+) connections$"#)]
async fn connections(world: &mut LibraryWorld, rel: String, n: usize) {
    run(world, &rel, |s| s.max_connections = Some(n)).await;
}

#[when(regex = r#"^I fetch it to "([^"]+)" with a failing primary and that server as mirror$"#)]
async fn mirrored(world: &mut LibraryWorld, rel: String) {
    run(world, &rel, |s| {
        // nothing listens on port 1
        s.sources.insert(0, "http://127.0.0.1:1/file.bin".into());
    })
    .await;
}

#[then(regex = r"^the fetch fails with a retryable error$")]
fn retryable(world: &mut LibraryWorld) {
    let last = ranged(world).last.clone().expect("a fetch");
    assert!(
        matches!(&last, Err(failure) if failure.flags.contains(&"retryable")),
        "{last:?}"
    );
}

#[then(regex = r"^the ranged fetch fails with a checksum error$")]
fn checksum(world: &mut LibraryWorld) {
    let last = ranged(world).last.clone().expect("a fetch");
    let text = format!("{last:?}").to_ascii_lowercase();
    assert!(text.contains("checksum"), "{text}");
}

#[then(regex = r#"^the file "([^"]+)" holds the served bytes$"#)]
async fn holds(world: &mut LibraryWorld, rel: String) {
    let path = world.work_dir().join(rel);
    let server = ranged(world);
    assert!(matches!(server.last, Some(Ok(()))), "{:?}", server.last);
    let body = server.body.clone();
    let got = tokio::fs::read(path).await.expect("read");
    assert!(
        got == *body,
        "{} bytes differ from the served {}",
        got.len(),
        body.len()
    );
}

#[then(regex = r"^the second run asked only for the bytes it did not have$")]
fn only_rest(world: &mut LibraryWorld) {
    let starts = ranged(world).starts.lock().expect("starts").clone();
    assert!(
        !starts.is_empty() && starts.iter().all(|s| *s > 0),
        "starts: {starts:?}"
    );
}
