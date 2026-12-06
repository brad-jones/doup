//! Benchmarks the in process proxy (what WASM plugins' `wasi:http` requests go through) against the real crates.io
//! sparse index, fetching the index file of every crate in the repo's `Cargo.lock`. Needs the network, so it's ignored:
//!
//! ```sh
//! pixi run -- mbx test -p doup-proxy --test bench -- --ignored --nocapture
//! ```
//!
//! `DOUP_BENCH_CONCURRENCY` (default 8) sets how many requests are in flight at once.

#![cfg(feature = "server")]

use bytes::Bytes;
use doup_proxy::cache::ResponseCache;
use doup_proxy::session::{Session, SessionOptions};
use doup_proxy::spec::{CacheOptions, CacheStatus, LogEntry, SessionSpec};
use doup_proxy::upstream::{Target, Timeouts};
use futures_util::StreamExt;
use http_body_util::{BodyExt, Empty};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The sparse index URL of every crates.io package in the repo's `Cargo.lock`.
fn index_urls() -> Vec<String> {
  let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
  let mut names: Vec<String> =
    lock.lines().filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"')).map(str::to_lowercase).collect();
  names.sort();
  names.dedup();
  names
    .into_iter()
    .map(|name| {
      let path = match name.len() {
        1 => format!("1/{name}"),
        2 => format!("2/{name}"),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
      };
      format!("https://index.crates.io/{path}")
    })
    .collect()
}

struct Run {
  wall: Duration,
  durations: Vec<f64>,
  statuses: Vec<CacheStatus>,
}

async fn run(session: Arc<Session>, logs: Arc<Mutex<Vec<LogEntry>>>, urls: &[String], concurrency: usize) -> Run {
  logs.lock().unwrap().clear();
  let started = Instant::now();
  futures_util::stream::iter(urls.iter().cloned())
    .for_each_concurrent(concurrency, |url| {
      let session = session.clone();
      async move {
        let uri: http::Uri = url.parse().unwrap();
        let target = Target::from_uri(&uri).unwrap();
        let request = http::Request::get(uri).body(Empty::<Bytes>::new()).unwrap();
        let response = session.send(target, request, Timeouts::default()).await.unwrap();
        // 404s are fine, eg: crates from git.
        let _ = response.into_body().collect().await.unwrap();
      }
    })
    .await;
  let wall = started.elapsed();
  let logs = logs.lock().unwrap();
  Run {
    wall,
    durations: logs.iter().map(|entry| entry.duration_ms).collect(),
    statuses: logs.iter().map(|entry| entry.cache).collect(),
  }
}

fn report(name: &str, mut run: Run) {
  run.durations.sort_by(f64::total_cmp);
  let pick = |q: f64| run.durations.get(((run.durations.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0.0);
  let count = |status| run.statuses.iter().filter(|s| **s == status).count();
  println!(
    "{name:<28} n={:<4} wall={:>7.2}s p50={:>6.1}ms p90={:>6.1}ms max={:>6.1}ms hit={} revalidated={} miss={} bypass={}",
    run.durations.len(),
    run.wall.as_secs_f64(),
    pick(0.5),
    pick(0.9),
    pick(1.0),
    count(CacheStatus::Hit),
    count(CacheStatus::Revalidated),
    count(CacheStatus::Miss),
    count(CacheStatus::Bypass),
  );
}

fn session(cache: Option<ResponseCache>) -> (Arc<Session>, Arc<Mutex<Vec<LogEntry>>>) {
  let logs = Arc::new(Mutex::new(Vec::new()));
  let sink = logs.clone();
  let spec = SessionSpec {
    id: "bench".into(),
    allow: vec![],
    deny: vec![],
    bot_allow: vec![],
    cache: cache.is_some(),
    secrets: vec![],
  };
  let options = SessionOptions {
    cache,
    log: Arc::new(move |entry: LogEntry| sink.lock().unwrap().push(entry)),
    ..Default::default()
  };
  (Arc::new(Session::new(spec, options).unwrap()), logs)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the network"]
async fn in_process_session_against_the_crates_io_index() {
  let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
  let urls = index_urls();
  let concurrency = std::env::var("DOUP_BENCH_CONCURRENCY").ok().and_then(|c| c.parse().ok()).unwrap_or(8);
  println!("{} index files, {concurrency} at a time", urls.len());

  let (uncached, logs) = session(None);
  report("no cache, 1st", run(uncached.clone(), logs.clone(), &urls, concurrency).await);
  report("no cache, 2nd (same session)", run(uncached, logs, &urls, concurrency).await);

  let dir = tempfile::tempdir().unwrap();
  let cache = ResponseCache::open(dir.path(), CacheOptions::default()).unwrap();
  let (cached, logs) = session(Some(cache.clone()));
  report("cold cache", run(cached.clone(), logs.clone(), &urls, concurrency).await);
  report("warm cache", run(cached, logs, &urls, concurrency).await);
  // A new session, as every run of doup gets, on the same cache.
  let (fresh, logs) = session(Some(cache));
  report("warm cache, new session", run(fresh, logs, &urls, concurrency).await);
}
