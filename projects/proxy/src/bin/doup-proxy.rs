//! The sidecar proxy run beside every container a plugin runs, see `doup_proxy::spec` for how it's driven.

use doup_proxy::ca::CertAuthority;
use doup_proxy::cache::ResponseCache;
use doup_proxy::fetch::{DirectFetch, Fetch};
use doup_proxy::oidc::{GithubActions, IdTokenSource};
use doup_proxy::session::{Session, SessionOptions, error_chain};
use doup_proxy::spec::{LogEntry, ProxyConfig, ProxyEvent};
use doup_proxy::{CACHE_DIR, VERSION, server};
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpListener;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[tokio::main]
async fn main() -> ExitCode {
  match run().await {
    Ok(()) => ExitCode::SUCCESS,
    Err(err) => {
      emit(&ProxyEvent::Error { message: error_chain(err.as_ref()) });
      ExitCode::FAILURE
    }
  }
}

/// stdout carries the events, one line of JSON each.
fn emit(event: &ProxyEvent) {
  let mut out = std::io::stdout().lock();
  let _ = serde_json::to_writer(&mut out, event);
  let _ = out.write_all(b"\n");
  let _ = out.flush();
}

async fn run() -> Result<(), BoxError> {
  // The config holds secrets, so it only ever arrives on stdin, never in the env or args.
  let mut stdin = BufReader::new(tokio::io::stdin());
  let mut line = String::new();
  stdin.read_line(&mut line).await?;
  let config: ProxyConfig = serde_json::from_str(&line).map_err(|err| format!("invalid config: {err}"))?;
  line.clear();

  let ca = Arc::new(CertAuthority::new()?);
  let cache = match config.cache {
    Some(options) => match ResponseCache::open(Path::new(CACHE_DIR), options) {
      Ok(cache) => Some(cache),
      Err(err) => {
        eprintln!("doup-proxy: the response cache is off, {CACHE_DIR} can't be used: {err}");
        None
      }
    },
    None => None,
  };
  let fetch: Arc<dyn Fetch> = Arc::new(DirectFetch::default());
  let id_tokens =
    config.id_token.map(|id_token| Arc::new(GithubActions::new(id_token, fetch.clone())) as Arc<dyn IdTokenSource>);
  let options = SessionOptions {
    cache,
    id_tokens,
    fetch,
    log: Arc::new(|entry: LogEntry| emit(&ProxyEvent::Log(entry))),
    ..SessionOptions::default()
  };
  let session = Arc::new(Session::new(config.session, options)?);

  let listener = TcpListener::bind((config.listen_address, config.port)).await?;
  emit(&ProxyEvent::Ready { version: VERSION.to_string(), ca_cert_pem: ca.cert_pem().to_string() });

  // Runs until the host closes stdin, so the proxy never outlives it.
  let mut rest = Vec::new();
  tokio::select! {
    served = server::serve(listener, session, ca) => served?,
    _ = stdin.read_to_end(&mut rest) => {}
  }
  Ok(())
}
