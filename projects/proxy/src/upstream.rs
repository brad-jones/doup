//! Sends a request on to where it's going, connecting to exactly the IP address the policy allowed.
//!
//! Connections are kept & reused, per destination (the target & the IP address), as a new one costs a TCP & a TLS
//! handshake, often more than the request itself. HTTP/2 is used where the server offers it, so requests made at once
//! share one connection rather than each needing their own.

use bytes::Bytes;
use http::header::HOST;
use http::{Request, Response, Uri};
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::ClientConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};
use tokio_rustls::TlsConnector;

/// How long a connection may sit idle before it's no longer reused. Servers close idle connections too, usually after
/// a minute or more.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// The most idle HTTP/1 connections kept per destination.
const MAX_IDLE: usize = 32;

/// Any error, boxed.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Whether a request is sent over TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scheme {
  Http,
  Https,
}

impl Scheme {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Http => "http",
      Self::Https => "https",
    }
  }

  pub fn default_port(self) -> u16 {
    match self {
      Self::Http => 80,
      Self::Https => 443,
    }
  }
}

/// Where a request is going.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
  pub scheme: Scheme,
  /// Lower case, without IPv6 brackets or a trailing dot.
  pub host: String,
  pub port: u16,
}

impl Target {
  pub fn new(scheme: Scheme, host: &str, port: u16) -> Self {
    Self { scheme, host: crate::rules::normalize_host(host), port }
  }

  /// The target of an absolute URI, eg: `https://example.com/a`. `None` for any other scheme, or no host.
  pub fn from_uri(uri: &Uri) -> Option<Self> {
    let scheme = match uri.scheme_str()? {
      "http" => Scheme::Http,
      "https" => Scheme::Https,
      _ => return None,
    };
    let host = uri.host().filter(|host| !host.is_empty())?;
    Some(Self::new(scheme, host, uri.port_u16().unwrap_or(scheme.default_port())))
  }

  /// `host[:port]`, the port only when it isn't the scheme's default. An IPv6 host is put in brackets.
  pub fn authority(&self) -> String {
    let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
    if self.port == self.scheme.default_port() { host } else { format!("{host}:{}", self.port) }
  }

  /// The absolute URL of `path_and_query` at this target.
  pub fn url(&self, path_and_query: &str) -> String {
    format!("{}://{}{path_and_query}", self.scheme.as_str(), self.authority())
  }
}

impl fmt::Display for Target {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}://{}", self.scheme.as_str(), self.authority())
  }
}

/// How long each part of a request may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
  /// Up to a usable connection: the TCP connect, the TLS handshake & the HTTP handshake.
  pub connect: Duration,
  /// Until the response's headers.
  pub first_byte: Duration,
  /// Between each part of the response's body.
  pub between_bytes: Duration,
}

impl Default for Timeouts {
  fn default() -> Self {
    Self {
      connect: Duration::from_secs(30),
      first_byte: Duration::from_secs(300),
      between_bytes: Duration::from_secs(300),
    }
  }
}

/// Every way sending a request upstream can fail.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
  #[error("failed to connect")]
  Connect(#[source] io::Error),

  #[error("the TLS handshake failed")]
  Tls(#[source] io::Error),

  #[error("'{0}' is not a valid TLS server name")]
  ServerName(String),

  #[error("timed out connecting")]
  ConnectTimeout,

  #[error("timed out waiting for the response")]
  ResponseTimeout,

  #[error("the HTTP exchange failed")]
  Http(#[source] hyper::Error),
}

/// Sends requests on, trusting the bundled Mozilla roots (plus any given to [`Self::with_roots`]). Cheap to clone,
/// clones share their connections.
#[derive(Clone)]
pub struct Upstream {
  tls: TlsConnector,
  pool: Arc<Pool>,
}

impl fmt::Debug for Upstream {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("Upstream").finish_non_exhaustive()
  }
}

impl Default for Upstream {
  fn default() -> Self {
    Self::with_roots(&[]).expect("the bundled roots are valid")
  }
}

impl Upstream {
  /// Also trusts the PEM certificates in `extra_roots`, eg: a test server's.
  ///
  /// # Errors
  ///
  /// When a certificate can't be parsed.
  pub fn with_roots(extra_roots: &[&str]) -> Result<Self, rustls::Error> {
    let mut roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.into() };
    for pem in extra_roots {
      for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
        let cert = cert.map_err(|err| rustls::Error::General(format!("invalid PEM certificate: {err}")))?;
        roots.add(cert)?;
      }
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
      .with_safe_default_protocol_versions()?
      .with_root_certificates(roots)
      .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Self { tls: TlsConnector::from(Arc::new(config)), pool: Arc::default() })
  }

  /// Sends `request` to `target`, connecting to `ip`, on a connection that's reused when there's one. Only the path &
  /// query of the request's URI are used, its `Host` header (which it must have) is the authority. The response's body
  /// times out after `timeouts.between_bytes` without data.
  ///
  /// # Errors
  ///
  /// [`UpstreamError`] when there's no response.
  pub async fn send<B>(
    &self,
    target: &Target,
    ip: IpAddr,
    request: Request<B>,
    timeouts: Timeouts,
  ) -> Result<Response<UpstreamBody>, UpstreamError>
  where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
  {
    let key = Key { target: target.clone(), ip };
    let path = request.uri().path_and_query().map_or("/", |path| path.as_str()).to_string();
    let mut request = request.map(|body| body.map_err(Into::into).boxed_unsync());
    loop {
      let (sender, reused) = self.sender(&key, timeouts.connect).await?;
      match self.dispatch(&key, sender, &path, request, timeouts.first_byte).await {
        Ok(response) => return Ok(response.map(|body| UpstreamBody::new(body, timeouts.between_bytes))),
        // A reused connection may have been closed by the server while it sat idle, the request was never sent so
        // it's safe to send it again. Each attempt takes another connection out of the pool, until a new one is made.
        Err(Dispatch::Unsent(unsent, _)) if reused => request = *unsent,
        Err(Dispatch::Unsent(_, err)) => return Err(UpstreamError::Http(err)),
        Err(Dispatch::Failed(err)) => return Err(err),
      }
    }
  }

  /// A connection to `key`, from the pool when there's one (`true`), else a new one.
  async fn sender(&self, key: &Key, connect_timeout: Duration) -> Result<(Sender, bool), UpstreamError> {
    if let Some(sender) = self.pool.checkout(key) {
      return Ok((sender, true));
    }
    let guard = match self.pool.connect_lock(key) {
      Some(lock) => Some(lock.lock_owned().await),
      None => None,
    };
    if guard.is_some()
      && let Some(sender) = self.pool.checkout(key)
    {
      return Ok((sender, true));
    }
    // Connections to a server that turned out to only speak HTTP/1 are made in parallel.
    let guard = guard.filter(|_| !self.pool.is_http1(key));
    let sender =
      tokio::time::timeout(connect_timeout, self.connect(key)).await.map_err(|_| UpstreamError::ConnectTimeout)??;
    self.pool.connected(key, &sender);
    drop(guard);
    Ok((sender, false))
  }

  async fn connect(&self, key: &Key) -> Result<Sender, UpstreamError> {
    let tcp = TcpStream::connect((key.ip, key.target.port)).await.map_err(UpstreamError::Connect)?;
    let _ = tcp.set_nodelay(true);
    if key.target.scheme == Scheme::Http {
      return http1_handshake(tcp).await;
    }
    let host = &key.target.host;
    let name = match host.parse::<IpAddr>() {
      Ok(ip) => ServerName::from(ip),
      Err(_) => ServerName::try_from(host.clone()).map_err(|_| UpstreamError::ServerName(host.clone()))?,
    };
    let tls = self.tls.connect(name, tcp).await.map_err(UpstreamError::Tls)?;
    if tls.get_ref().1.alpn_protocol() != Some(b"h2") {
      return http1_handshake(tls).await;
    }
    let (sender, connection) =
      http2::handshake(TokioExecutor::new(), TokioIo::new(tls)).await.map_err(UpstreamError::Http)?;
    tokio::spawn(async move {
      let _ = connection.await;
    });
    Ok(Sender::Http2(sender))
  }

  /// Sends `request` on `sender`. An HTTP/1 connection goes back to the pool once its response has been read.
  async fn dispatch(
    &self,
    key: &Key,
    sender: Sender,
    path: &str,
    mut request: Request<PoolBody>,
    first_byte: Duration,
  ) -> Result<Response<hyper::body::Incoming>, Dispatch> {
    let timed_out = |_| Dispatch::Failed(UpstreamError::ResponseTimeout);
    let sent = match sender {
      Sender::Http1(mut sender) => {
        *request.uri_mut() = path.parse().unwrap_or_else(|_| Uri::from_static("/"));
        let sent = tokio::time::timeout(first_byte, sender.try_send_request(request)).await.map_err(timed_out)?;
        if sent.is_ok() {
          let (pool, key) = (self.pool.clone(), key.clone());
          tokio::spawn(async move {
            if sender.ready().await.is_ok() {
              pool.idle(key, sender);
            }
          });
        }
        sent
      }
      Sender::Http2(mut sender) => {
        // HTTP/2 has `:authority` rather than `Host`.
        *request.uri_mut() = key.target.url(path).parse().unwrap_or_else(|_| Uri::from_static("/"));
        request.headers_mut().remove(HOST);
        tokio::time::timeout(first_byte, sender.try_send_request(request)).await.map_err(timed_out)?
      }
    };
    sent.map_err(|mut err| match err.take_message() {
      Some(mut unsent) => {
        // Put back what was taken off for HTTP/2, in case it's sent again on an HTTP/1 connection.
        if let Ok(host) = http::HeaderValue::from_str(&key.target.authority()) {
          unsent.headers_mut().entry(HOST).or_insert(host);
        }
        Dispatch::Unsent(Box::new(unsent), err.into_error())
      }
      None => Dispatch::Failed(UpstreamError::Http(err.into_error())),
    })
  }
}

async fn http1_handshake(io: impl Io) -> Result<Sender, UpstreamError> {
  let (sender, connection) = http1::handshake(TokioIo::new(io)).await.map_err(UpstreamError::Http)?;
  // Drives the connection for as long as there's a sender for it.
  tokio::spawn(async move {
    let _ = connection.await;
  });
  Ok(Sender::Http1(sender))
}

trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

type PoolBody = UnsyncBoxBody<Bytes, BoxError>;

/// Why [`Upstream::dispatch`] has no response.
enum Dispatch {
  /// The request was never sent, eg: the connection had closed.
  Unsent(Box<Request<PoolBody>>, hyper::Error),
  Failed(UpstreamError),
}

/// Where a connection goes: the IP address as well as the target, as the policy may pick another one next time.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
  target: Target,
  ip: IpAddr,
}

enum Sender {
  Http1(http1::SendRequest<PoolBody>),
  Http2(http2::SendRequest<PoolBody>),
}

/// The connections that can be reused.
#[derive(Default)]
struct Pool {
  slots: Mutex<HashMap<Key, Slot>>,
}

#[derive(Default)]
struct Slot {
  /// Idle HTTP/1 connections, with when each became idle.
  http1: Vec<(http1::SendRequest<PoolBody>, Instant)>,
  /// The HTTP/2 connection, shared by every request.
  http2: Option<http2::SendRequest<PoolBody>>,
  /// Whether the server speaks HTTP/2, `None` until a connection has been made.
  is_http2: Option<bool>,
  /// Held while connecting to a server that may speak HTTP/2, so that requests made at once share one connection.
  connecting: Arc<tokio::sync::Mutex<()>>,
}

impl Pool {
  fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Slot>> {
    self.slots.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// A connection that's ready for a request, if there's one.
  fn checkout(&self, key: &Key) -> Option<Sender> {
    let mut slots = self.slots();
    let slot = slots.get_mut(key)?;
    if let Some(sender) = &slot.http2 {
      if !sender.is_closed() {
        return Some(Sender::Http2(sender.clone()));
      }
      slot.http2 = None;
    }
    while let Some((sender, since)) = slot.http1.pop() {
      if since.elapsed() < IDLE_TIMEOUT && sender.is_ready() {
        return Some(Sender::Http1(sender));
      }
    }
    None
  }

  /// The lock to hold while connecting to `key`, `None` when its server is known to only speak HTTP/1.
  fn connect_lock(&self, key: &Key) -> Option<Arc<tokio::sync::Mutex<()>>> {
    if key.target.scheme == Scheme::Http {
      return None;
    }
    let mut slots = self.slots();
    let slot = slots.entry(key.clone()).or_default();
    (slot.is_http2 != Some(false)).then(|| slot.connecting.clone())
  }

  fn is_http1(&self, key: &Key) -> bool {
    key.target.scheme == Scheme::Http || self.slots().get(key).is_some_and(|slot| slot.is_http2 == Some(false))
  }

  /// Remembers which protocol `key` speaks & shares an HTTP/2 connection.
  fn connected(&self, key: &Key, sender: &Sender) {
    let mut slots = self.slots();
    let slot = slots.entry(key.clone()).or_default();
    match sender {
      Sender::Http1(_) => slot.is_http2 = Some(false),
      Sender::Http2(sender) => {
        slot.is_http2 = Some(true);
        slot.http2 = Some(sender.clone());
      }
    }
  }

  /// Puts back an HTTP/1 connection that's done with its request, closing those that have been idle too long.
  fn idle(&self, key: Key, sender: http1::SendRequest<PoolBody>) {
    let mut slots = self.slots();
    for slot in slots.values_mut() {
      slot.http1.retain(|(sender, since)| since.elapsed() < IDLE_TIMEOUT && !sender.is_closed());
    }
    let slot = slots.entry(key).or_default();
    if slot.http1.len() < MAX_IDLE {
      slot.http1.push((sender, Instant::now()));
    }
  }
}

/// Why the body of a response failed part way.
#[derive(Debug, thiserror::Error)]
pub enum BodyError {
  #[error("reading the response failed")]
  Http(#[from] hyper::Error),

  #[error("timed out waiting for more of the response")]
  Timeout,

  #[error("reading a cached response failed")]
  Cache(#[from] io::Error),
}

/// The body of an upstream response, failing once it's idle for too long.
pub struct UpstreamBody {
  inner: hyper::body::Incoming,
  idle: Duration,
  timer: Pin<Box<Sleep>>,
}

impl UpstreamBody {
  fn new(inner: hyper::body::Incoming, idle: Duration) -> Self {
    // Tokio's timer can't take a zero duration.
    let idle = idle.max(Duration::from_nanos(1));
    Self { inner, idle, timer: Box::pin(tokio::time::sleep(idle)) }
  }
}

impl Body for UpstreamBody {
  type Data = Bytes;
  type Error = BodyError;

  fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BodyError>>> {
    match Pin::new(&mut self.inner).poll_frame(cx) {
      Poll::Ready(frame) => {
        let deadline = Instant::now() + self.idle;
        self.timer.as_mut().reset(deadline);
        Poll::Ready(frame.map(|frame| frame.map_err(BodyError::Http)))
      }
      Poll::Pending => {
        ready!(self.timer.as_mut().poll(cx));
        Poll::Ready(Some(Err(BodyError::Timeout)))
      }
    }
  }

  fn is_end_stream(&self) -> bool {
    self.inner.is_end_stream()
  }

  fn size_hint(&self) -> SizeHint {
    self.inner.size_hint()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn targets_come_from_absolute_uris() {
    let target = Target::from_uri(&"https://Example.COM/a?b".parse().unwrap()).unwrap();
    assert_eq!(target, Target { scheme: Scheme::Https, host: "example.com".into(), port: 443 });
    assert_eq!(target.authority(), "example.com");
    assert_eq!(target.url("/a?b"), "https://example.com/a?b");

    let target = Target::from_uri(&"http://[::1]:8080/".parse().unwrap()).unwrap();
    assert_eq!(target.host, "::1");
    assert_eq!(target.authority(), "[::1]:8080");

    assert_eq!(Target::from_uri(&"ftp://example.com/".parse().unwrap()), None);
    assert_eq!(Target::from_uri(&"/relative".parse().unwrap()), None);
  }
}
