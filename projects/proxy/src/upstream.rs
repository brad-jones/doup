//! Sends a request on to where it's going, connecting to exactly the IP address the policy allowed.

use bytes::Bytes;
use http::{Request, Response, Uri};
use http_body::{Body, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use rustls::ClientConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::{Instant, Sleep};
use tokio_rustls::TlsConnector;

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

/// Sends requests on, trusting the bundled Mozilla roots (plus any given to [`Self::with_roots`]).
#[derive(Clone)]
pub struct Upstream {
  tls: TlsConnector,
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
    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
      .with_safe_default_protocol_versions()?
      .with_root_certificates(roots)
      .with_no_client_auth();
    Ok(Self { tls: TlsConnector::from(Arc::new(config)) })
  }

  /// Sends `request` to `target`, connecting to `ip`. The request's URI is sent in origin-form, so it must already
  /// have a `Host` header. The response's body times out after `timeouts.between_bytes` without data.
  ///
  /// # Errors
  ///
  /// [`UpstreamError`] when there's no response.
  pub async fn send<B>(
    &self,
    target: &Target,
    ip: IpAddr,
    mut request: Request<B>,
    timeouts: Timeouts,
  ) -> Result<Response<UpstreamBody>, UpstreamError>
  where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
  {
    let connect = async {
      let tcp = TcpStream::connect((ip, target.port)).await.map_err(UpstreamError::Connect)?;
      let _ = tcp.set_nodelay(true);
      let io: Box<dyn Io> = match target.scheme {
        Scheme::Http => Box::new(tcp),
        Scheme::Https => {
          let name = match target.host.parse::<IpAddr>() {
            Ok(ip) => ServerName::from(ip),
            Err(_) => {
              ServerName::try_from(target.host.clone()).map_err(|_| UpstreamError::ServerName(target.host.clone()))?
            }
          };
          Box::new(self.tls.connect(name, tcp).await.map_err(UpstreamError::Tls)?)
        }
      };
      hyper::client::conn::http1::handshake(TokioIo::new(io)).await.map_err(UpstreamError::Http)
    };
    let (mut sender, connection) =
      tokio::time::timeout(timeouts.connect, connect).await.map_err(|_| UpstreamError::ConnectTimeout)??;
    // Drives the connection until the response's body has been read.
    tokio::spawn(async move {
      let _ = connection.await;
    });

    let path = request.uri().path_and_query().map_or("/", |path| path.as_str()).to_string();
    *request.uri_mut() = path.parse().unwrap_or_else(|_| Uri::from_static("/"));
    let response = tokio::time::timeout(timeouts.first_byte, sender.send_request(request))
      .await
      .map_err(|_| UpstreamError::ResponseTimeout)?
      .map_err(UpstreamError::Http)?;
    Ok(response.map(|body| UpstreamBody::new(body, timeouts.between_bytes)))
  }
}

trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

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
