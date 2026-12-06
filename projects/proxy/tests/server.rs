//! Drives the MITM proxy server end to end: a client talks to it through `HTTP_PROXY` & `CONNECT`, it talks to a
//! local upstream that echoes back what it received.

#![cfg(feature = "server")]

use bytes::Bytes;
use doup_proxy::ca::CertAuthority;
use doup_proxy::cache::ResponseCache;
use doup_proxy::policy::Resolver;
use doup_proxy::server;
use doup_proxy::session::{Session, SessionOptions};
use doup_proxy::spec::{CacheOptions, CacheStatus, Decision, LogEntry, SecretSource, SessionSecret, SessionSpec};
use doup_proxy::upstream::Upstream;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PLACEHOLDER: &str = "doup_0123456789abcdef0123456789abcdef01234567";
const SECRET: &str = "ghp_real_secret";

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
  Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// An upstream that echoes the `Authorization` it got in a header & its body, & counts its requests & connections.
/// Over TLS it speaks HTTP/2 when the client offers it.
struct Echo {
  addr: SocketAddr,
  hits: Arc<AtomicUsize>,
  connections: Arc<AtomicUsize>,
}

async fn echo(request: Request<Incoming>, hits: Arc<AtomicUsize>) -> Result<Response<Full<Bytes>>, Infallible> {
  hits.fetch_add(1, Ordering::SeqCst);
  let header = |name| request.headers().get(name).map(|v: &http::HeaderValue| v.to_str().unwrap().to_string());
  let auth = header("authorization").unwrap_or_default();
  // HTTP/2 requests have `:authority` rather than `Host`.
  let host = header("host").or_else(|| Some(request.uri().authority()?.to_string())).unwrap_or_default();
  let mut response = Response::new(Full::new(Bytes::from(format!("auth={auth};host={host}"))));
  response.headers_mut().insert("x-echo", auth.parse().unwrap());
  if request.uri().path() == "/cached" {
    response.headers_mut().insert("cache-control", "public, max-age=60".parse().unwrap());
  }
  // Always stale, & a revalidation's 304 doesn't repeat `Last-Modified`, so the cached response can't be reused.
  if request.uri().path() == "/revalidate" {
    if request.headers().contains_key("if-modified-since") {
      *response.status_mut() = StatusCode::NOT_MODIFIED;
      *response.body_mut() = Full::new(Bytes::new());
      response.headers_mut().clear();
      return Ok(response);
    }
    response.headers_mut().insert("cache-control", "public, no-cache".parse().unwrap());
    response.headers_mut().insert("last-modified", "Mon, 01 Jan 2024 00:00:00 GMT".parse().unwrap());
  }
  Ok(response)
}

async fn start_upstream(tls: Option<Arc<rustls::ServerConfig>>) -> Echo {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = listener.local_addr().unwrap();
  let (hits, connections) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
  let (counter, accepted) = (hits.clone(), connections.clone());
  tokio::spawn(async move {
    loop {
      let (stream, _) = listener.accept().await.unwrap();
      accepted.fetch_add(1, Ordering::SeqCst);
      let (hits, tls) = (counter.clone(), tls.clone());
      tokio::spawn(async move {
        let service = service_fn(move |request| echo(request, hits.clone()));
        let builder = hyper::server::conn::http1::Builder::new();
        match tls {
          Some(tls) => {
            let stream = tokio_rustls::TlsAcceptor::from(tls).accept(stream).await.unwrap();
            if stream.get_ref().1.alpn_protocol() == Some(b"h2") {
              let builder = hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new());
              let _ = builder.serve_connection(TokioIo::new(stream), service).await;
            } else {
              let _ = builder.serve_connection(TokioIo::new(stream), service).await;
            }
          }
          None => {
            let _ = builder.serve_connection(TokioIo::new(stream), service).await;
          }
        }
      });
    }
  });
  Echo { addr, hits, connections }
}

/// A CA & a TLS config for `localhost` signed by it, for the upstream.
fn upstream_tls() -> (String, Arc<rustls::ServerConfig>) {
  let ca_key = KeyPair::generate().unwrap();
  let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
  ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
  let ca_cert = ca_params.self_signed(&ca_key).unwrap();
  let issuer = Issuer::new(ca_params, ca_key);
  let leaf_key = KeyPair::generate().unwrap();
  let leaf = CertificateParams::new(vec!["localhost".to_string()]).unwrap().signed_by(&leaf_key, &issuer).unwrap();
  let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
  let mut config = rustls::ServerConfig::builder_with_provider(provider())
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![leaf.der().clone()], key)
    .unwrap();
  config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
  (ca_cert.pem(), Arc::new(config))
}

struct Proxy {
  addr: SocketAddr,
  ca_pem: String,
  logs: Arc<Mutex<Vec<LogEntry>>>,
}

async fn start_proxy(spec: SessionSpec, upstream_ca: Option<&str>, cache: Option<ResponseCache>) -> Proxy {
  let logs = Arc::new(Mutex::new(Vec::new()));
  let sink = logs.clone();
  let resolver: Resolver = Arc::new(|host: String| {
    Box::pin(async move {
      assert_eq!(host, "localhost");
      Ok(vec!["127.0.0.1".parse().unwrap()])
    })
  });
  let roots: Vec<&str> = upstream_ca.into_iter().collect();
  let options = SessionOptions {
    cache,
    resolver,
    upstream: Upstream::with_roots(&roots).unwrap(),
    log: Arc::new(move |entry: LogEntry| sink.lock().unwrap().push(entry)),
    ..SessionOptions::default()
  };
  let session = Arc::new(Session::new(spec, options).unwrap());
  let ca = Arc::new(CertAuthority::new().unwrap());
  let ca_pem = ca.cert_pem().to_string();
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = listener.local_addr().unwrap();
  tokio::spawn(server::serve(listener, session, ca));
  Proxy { addr, ca_pem, logs }
}

fn spec(allow: &[&str], deny: &[&str], cache: bool) -> SessionSpec {
  SessionSpec {
    id: "test".into(),
    allow: allow.iter().map(ToString::to_string).collect(),
    deny: deny.iter().map(ToString::to_string).collect(),
    bot_allow: vec![],
    cache,
    secrets: vec![SessionSecret {
      name: "token".into(),
      placeholder: PLACEHOLDER.into(),
      hosts: vec!["localhost".into()],
      source: SecretSource::Value(SECRET.into()),
    }],
  }
}

/// Sends `request` over `io`, returning the status, headers & body.
async fn send<IO>(io: IO, request: Request<Empty<Bytes>>) -> (StatusCode, http::HeaderMap, String)
where
  IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
  let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await.unwrap();
  tokio::spawn(connection);
  let response = sender.send_request(request).await.unwrap();
  let (head, body) = response.into_parts();
  let body = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
  (head.status, head.headers, body)
}

/// A plain HTTP request through the proxy, in absolute-form.
async fn http_get(proxy: &Proxy, url: &str, auth: &str) -> (StatusCode, http::HeaderMap, String) {
  let stream = TcpStream::connect(proxy.addr).await.unwrap();
  let request = Request::get(url).header("authorization", auth).body(Empty::new()).unwrap();
  send(stream, request).await
}

/// Opens a `CONNECT` tunnel through the proxy, returning its status & the stream.
async fn connect(proxy: &Proxy, authority: &str) -> (u16, TcpStream) {
  let mut stream = TcpStream::connect(proxy.addr).await.unwrap();
  stream.write_all(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes()).await.unwrap();
  let mut head = Vec::new();
  while !head.ends_with(b"\r\n\r\n") {
    let mut byte = [0];
    if stream.read(&mut byte).await.unwrap() == 0 {
      break;
    }
    head.push(byte[0]);
  }
  let status = String::from_utf8(head).unwrap().split(' ').nth(1).unwrap().parse().unwrap();
  (status, stream)
}

/// A TLS connection through a `CONNECT` tunnel, trusting the proxy's CA & offering `alpn`.
async fn tunnel(proxy: &Proxy, authority: &str, alpn: &[&[u8]]) -> tokio_rustls::client::TlsStream<TcpStream> {
  let (status, stream) = connect(proxy, authority).await;
  assert_eq!(status, 200);
  let mut roots = rustls::RootCertStore::empty();
  roots.add(CertificateDer::from_pem_slice(proxy.ca_pem.as_bytes()).unwrap()).unwrap();
  let mut config = rustls::ClientConfig::builder_with_provider(provider())
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
  config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
  let name = ServerName::try_from(authority.split(':').next().unwrap().to_string()).unwrap();
  tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, stream).await.unwrap()
}

/// An HTTPS request through a `CONNECT` tunnel, trusting the proxy's CA.
async fn https_get(proxy: &Proxy, authority: &str, path: &str, host: &str) -> (StatusCode, http::HeaderMap, String) {
  let tls = tunnel(proxy, authority, &[]).await;
  let request = Request::get(path)
    .header("host", host)
    .header("authorization", format!("Bearer {PLACEHOLDER}"))
    .body(Empty::new())
    .unwrap();
  send(tls, request).await
}

#[tokio::test]
async fn plain_http_gets_its_secrets_injected_and_scrubbed() {
  let upstream = start_upstream(None).await;
  let proxy = start_proxy(spec(&["localhost"], &[], false), None, None).await;
  let url = format!("http://localhost:{}/echo", upstream.addr.port());

  let (status, headers, body) = http_get(&proxy, &url, &format!("Bearer {PLACEHOLDER}")).await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(body, format!("auth=Bearer {SECRET};host=localhost:{}", upstream.addr.port()));
  // The echoed secret is swapped back before the plugin sees it.
  assert_eq!(headers["x-echo"], format!("Bearer {PLACEHOLDER}").as_str());

  let logs = proxy.logs.lock().unwrap();
  assert_eq!(logs[0].decision, Decision::Allowed);
  assert_eq!(logs[0].secrets_used, vec!["token"]);
  assert_eq!(logs[0].url, url);
}

#[tokio::test]
async fn secrets_are_never_sent_to_other_hosts() {
  let upstream = start_upstream(None).await;
  let proxy = start_proxy(spec(&["127.0.0.1"], &[], false), None, None).await;
  let url = format!("http://127.0.0.1:{}/echo", upstream.addr.port());

  let (status, headers, _) = http_get(&proxy, &url, &format!("Bearer {PLACEHOLDER}")).await;
  assert_eq!(status, StatusCode::FORBIDDEN);
  let reason = format!("secret token may not be sent to 127.0.0.1:{}", upstream.addr.port());
  assert_eq!(headers["x-doup-reason"], reason.as_str());
  assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);

  // Without the placeholder it's fine.
  let (status, _, body) = http_get(&proxy, &url, "Bearer other").await;
  assert_eq!(status, StatusCode::OK);
  assert!(body.starts_with("auth=Bearer other;"), "{body}");
}

#[tokio::test]
async fn non_public_and_denied_destinations_are_refused() {
  let upstream = start_upstream(None).await;
  let port = upstream.addr.port();

  // Loopback isn't public, so an open allow list doesn't let a plugin reach it. (The hosts of a secret could.)
  let mut open = spec(&[], &[], false);
  open.secrets.clear();
  let open = start_proxy(open, None, None).await;
  let (status, headers, _) = http_get(&open, &format!("http://localhost:{port}/"), "x").await;
  assert_eq!(status, StatusCode::FORBIDDEN);
  assert!(headers["x-doup-reason"].to_str().unwrap().contains("not a public address"));

  let denied = start_proxy(spec(&["localhost"], &["localhost"], false), None, None).await;
  let (status, ..) = http_get(&denied, &format!("http://localhost:{port}/"), "x").await;
  assert_eq!(status, StatusCode::FORBIDDEN);
  // A CONNECT is refused before any TLS, & logged.
  let (status, _) = connect(&denied, &format!("localhost:{port}")).await;
  assert_eq!(status, 403);
  let logs = denied.logs.lock().unwrap();
  assert!(logs.iter().any(|entry| entry.method == "CONNECT" && entry.decision == Decision::Denied));
  assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_bots_allow_list_limits_what_a_plugins_allow_list_permits() {
  let upstream = start_upstream(None).await;
  let port = upstream.addr.port();

  let mut limited = spec(&["localhost"], &[], false);
  limited.bot_allow = vec!["example.com".into()];
  let limited = start_proxy(limited, None, None).await;
  let (status, headers, _) = http_get(&limited, &format!("http://localhost:{port}/"), "x").await;
  assert_eq!(status, StatusCode::FORBIDDEN);
  assert!(headers["x-doup-reason"].to_str().unwrap().contains("bot's allow list"));
  assert_eq!(upstream.hits.load(Ordering::SeqCst), 0);

  let mut allowed = spec(&["localhost"], &[], false);
  allowed.bot_allow = vec!["localhost".into()];
  let allowed = start_proxy(allowed, None, None).await;
  let (status, ..) = http_get(&allowed, &format!("http://localhost:{port}/"), "x").await;
  assert_eq!(status, StatusCode::OK);
  assert_eq!(upstream.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn https_is_intercepted() {
  let (upstream_ca, tls) = upstream_tls();
  let upstream = start_upstream(Some(tls)).await;
  let proxy = start_proxy(spec(&["localhost"], &[], false), Some(&upstream_ca), None).await;
  let authority = format!("localhost:{}", upstream.addr.port());

  let (status, headers, body) = https_get(&proxy, &authority, "/echo", &authority).await;
  assert_eq!(status, StatusCode::OK, "{body}");
  assert_eq!(body, format!("auth=Bearer {SECRET};host={authority}"));
  assert_eq!(headers["x-echo"], format!("Bearer {PLACEHOLDER}").as_str());
  assert_eq!(proxy.logs.lock().unwrap()[0].url, format!("https://{authority}/echo"));

  // A request within the tunnel can't claim to be for another host.
  let (status, ..) = https_get(&proxy, &authority, "/echo", "evil.com").await;
  assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn http2_clients_multiplex_their_requests_on_one_tunnel() {
  let (upstream_ca, tls) = upstream_tls();
  let upstream = start_upstream(Some(tls)).await;
  let proxy = start_proxy(spec(&["localhost"], &[], false), Some(&upstream_ca), None).await;
  let authority = format!("localhost:{}", upstream.addr.port());

  let tls = tunnel(&proxy, &authority, &[b"h2", b"http/1.1"]).await;
  assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
  let (sender, connection) =
    hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), TokioIo::new(tls)).await.unwrap();
  tokio::spawn(connection);
  let get = |authority: String| {
    let mut sender = sender.clone();
    async move {
      let request = Request::get(format!("https://{authority}/echo"))
        .header("authorization", format!("Bearer {PLACEHOLDER}"))
        .body(Empty::<Bytes>::new())
        .unwrap();
      let response = sender.send_request(request).await.unwrap();
      let status = response.status();
      (status, String::from_utf8(response.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
    }
  };
  let responses = futures_util::future::join_all((0..5).map(|_| get(authority.clone()))).await;
  for (status, body) in responses {
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, format!("auth=Bearer {SECRET};host={authority}"));
  }

  // `:authority` is checked like `Host`.
  let (status, _) = get(format!("evil.com:{}", upstream.addr.port())).await;
  assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn connections_to_the_upstream_are_reused() {
  // HTTP/1: one request at a time, each on the connection the last one finished with.
  let upstream = start_upstream(None).await;
  let proxy = start_proxy(spec(&["localhost"], &[], false), None, None).await;
  let url = format!("http://localhost:{}/echo", upstream.addr.port());
  for _ in 0..3 {
    assert_eq!(http_get(&proxy, &url, "x").await.0, StatusCode::OK);
    // The connection goes back to the pool once the proxy sees the response has been read.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
  }
  assert_eq!((upstream.hits.load(Ordering::SeqCst), upstream.connections.load(Ordering::SeqCst)), (3, 1));

  // HTTP/2: requests made at once share one connection.
  let (upstream_ca, tls) = upstream_tls();
  let upstream = start_upstream(Some(tls)).await;
  let proxy = start_proxy(spec(&["localhost"], &[], false), Some(&upstream_ca), None).await;
  let authority = format!("localhost:{}", upstream.addr.port());
  let gets = (0..5).map(|_| https_get(&proxy, &authority, "/echo", &authority));
  for (status, ..) in futures_util::future::join_all(gets).await {
    assert_eq!(status, StatusCode::OK);
  }
  assert_eq!((upstream.hits.load(Ordering::SeqCst), upstream.connections.load(Ordering::SeqCst)), (5, 1));
}

#[tokio::test]
async fn responses_are_cached() {
  let upstream = start_upstream(None).await;
  let dir = tempfile::tempdir().unwrap();
  let cache = ResponseCache::open(dir.path(), CacheOptions::default()).unwrap();
  let proxy = start_proxy(spec(&["localhost"], &[], true), None, Some(cache)).await;
  let url = format!("http://localhost:{}/cached", upstream.addr.port());

  let first = http_get(&proxy, &url, &format!("Bearer {PLACEHOLDER}")).await;
  let second = http_get(&proxy, &url, &format!("Bearer {PLACEHOLDER}")).await;
  assert_eq!(first.2, second.2);
  assert_eq!(upstream.hits.load(Ordering::SeqCst), 1);
  let statuses: Vec<_> = proxy.logs.lock().unwrap().iter().map(|entry| entry.cache).collect();
  assert_eq!(statuses, vec![CacheStatus::Miss, CacheStatus::Hit]);

  // The cache only ever holds placeholders.
  for file in std::fs::read_dir(dir.path().join("entries")).unwrap() {
    let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
    assert!(!text.contains(SECRET), "{text}");
  }
}

#[tokio::test]
async fn a_revalidation_the_cache_cant_use_is_retried_as_the_plugin_asked() {
  let upstream = start_upstream(None).await;
  let dir = tempfile::tempdir().unwrap();
  let cache = ResponseCache::open(dir.path(), CacheOptions::default()).unwrap();
  let proxy = start_proxy(spec(&["localhost"], &[], true), None, Some(cache)).await;
  let url = format!("http://localhost:{}/revalidate", upstream.addr.port());

  let first = http_get(&proxy, &url, "x").await;
  let second = http_get(&proxy, &url, "x").await;
  assert_eq!((first.0, second.0), (StatusCode::OK, StatusCode::OK));
  assert_eq!(first.2, second.2);
  // The first, then the revalidation & the retry of the second.
  assert_eq!(upstream.hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn secrets_never_cross_the_internet_in_plain_text() {
  let logs = Arc::new(Mutex::new(Vec::new()));
  let sink = logs.clone();
  let resolver: Resolver = Arc::new(|_| Box::pin(async { Ok(vec!["93.184.216.34".parse().unwrap()]) }));
  let mut spec = spec(&[], &[], false);
  spec.secrets[0].hosts = vec!["example.com".into()];
  let options = SessionOptions {
    resolver,
    log: Arc::new(move |entry: LogEntry| sink.lock().unwrap().push(entry)),
    ..SessionOptions::default()
  };
  let session = Session::new(spec, options).unwrap();
  let request =
    Request::get("/").header("authorization", format!("Bearer {PLACEHOLDER}")).body(Empty::<Bytes>::new()).unwrap();
  let target = doup_proxy::upstream::Target::new(doup_proxy::upstream::Scheme::Http, "example.com", 80);
  let err = session.send(target, request, Default::default()).await.unwrap_err();
  assert_eq!(err.to_string(), "secrets are only sent to example.com over https");
  assert_eq!(logs.lock().unwrap()[0].decision, Decision::Denied);
}
