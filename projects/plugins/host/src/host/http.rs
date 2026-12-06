use doup_proxy::session::{SendError, Session};
use doup_proxy::upstream::{BodyError, Target, Timeouts, UpstreamError};
use http_body_util::BodyExt;
use std::fmt;
use std::sync::{Arc, Once};
use wasmtime_wasi_http::{Error as HttpError, RequestOptions, WasiBody, WasiHttpHooks};

/// How a session's guest's outbound `wasi:http` requests are sent.
#[derive(Clone, Default)]
pub enum HttpPolicy {
  /// Every outbound request is rejected with `HTTP-request-denied`.
  #[default]
  Denied,

  /// Requests are sent through doup's proxy, see [`crate::network`]. Its rules decide where they may go, it swaps the
  /// placeholders of secrets for the real values & answers from the shared response cache.
  Proxied(Arc<Session>),

  /// Requests are sent straight to their destination: no rules, no secret swapping, no cache. Only for when the bot
  /// config has disabled the proxy.
  Direct,
}

impl fmt::Debug for HttpPolicy {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::Denied => f.write_str("Denied"),
      Self::Direct => f.write_str("Direct"),
      Self::Proxied(session) => f.debug_tuple("Proxied").field(&session.id()).finish(),
    }
  }
}

impl PartialEq for HttpPolicy {
  fn eq(&self, other: &Self) -> bool {
    match (self, other) {
      (Self::Denied, Self::Denied) | (Self::Direct, Self::Direct) => true,
      (Self::Proxied(a), Self::Proxied(b)) => Arc::ptr_eq(a, b),
      _ => false,
    }
  }
}

/// Enforces a session's [`HttpPolicy`] on every outbound `wasi:http` request.
pub struct HttpHooks {
  pub http_policy: HttpPolicy,
}

impl WasiHttpHooks for HttpHooks {
  fn send_request(
    &mut self,
    request: http::Request<WasiBody>,
    options: Option<RequestOptions>,
    _fut: Box<dyn Future<Output = Result<(), HttpError>> + Send>,
  ) -> Box<
    dyn Future<
        Output = Result<(http::Response<WasiBody>, Box<dyn Future<Output = Result<(), HttpError>> + Send>), HttpError>,
      > + Send,
  > {
    let http_policy = self.http_policy.clone();
    Box::new(async move {
      let session = match http_policy {
        HttpPolicy::Denied => return Err(HttpError::HttpRequestDenied),
        HttpPolicy::Direct => {
          install_crypto_provider();
          let (response, io) = wasmtime_wasi_http::default_send_request(request, options).await?;
          return Ok((response.map(|body| body.boxed_unsync()), Box::new(io) as Box<_>));
        }
        HttpPolicy::Proxied(session) => session,
      };
      install_crypto_provider();
      let target = Target::from_uri(request.uri()).ok_or(HttpError::HttpRequestUriInvalid)?;
      let response = match session.send(target, request, timeouts(options)).await {
        Ok(response) => response,
        // The guest gets the proxy's explanation, as it would through the sidecar proxy.
        Err(err @ SendError::Denied { .. }) => err.into_response(),
        Err(SendError::Failed { source: Some(err), .. }) => return Err(upstream_error(err)),
        Err(SendError::Failed { reason, source: None }) => return Err(HttpError::InternalError(Some(reason))),
      };
      let response = response.map(|body| body.map_err(body_error).boxed_unsync());
      // The proxy drives the upstream connection itself, there's nothing left to do once the response is read.
      Ok((response, Box::new(async { Ok(()) }) as Box<_>))
    })
  }
}

/// The guest's timeouts, where it gave any.
fn timeouts(options: Option<RequestOptions>) -> Timeouts {
  let defaults = Timeouts::default();
  let options = options.unwrap_or_default();
  Timeouts {
    connect: options.connect_timeout.unwrap_or(defaults.connect),
    first_byte: options.first_byte_timeout.unwrap_or(defaults.first_byte),
    between_bytes: options.between_bytes_timeout.unwrap_or(defaults.between_bytes),
  }
}

fn upstream_error(err: UpstreamError) -> HttpError {
  match err {
    UpstreamError::Connect(err) => HttpError::Connect(err),
    UpstreamError::Tls(err) => HttpError::Tls(err),
    UpstreamError::ServerName(_) => HttpError::HttpRequestUriInvalid,
    UpstreamError::ConnectTimeout => HttpError::ConnectionTimeout,
    UpstreamError::ResponseTimeout => HttpError::ConnectionReadTimeout,
    UpstreamError::Http(err) => HttpError::from(err),
  }
}

fn body_error(err: BodyError) -> HttpError {
  match err {
    BodyError::Http(err) => HttpError::from(err),
    BodyError::Timeout => HttpError::ConnectionReadTimeout,
    BodyError::Cache(err) => HttpError::InternalError(Some(format!("reading a cached response failed: {err}"))),
  }
}

/// Selects rustls' process-wide crypto provider. Both `aws-lc-rs` and `ring` are in the dependency
/// tree, so rustls can't choose one itself and would panic on the first TLS connection.
fn install_crypto_provider() {
  static INSTALL: Once = Once::new();
  // An Err only means another provider was installed first, which is just as good.
  INSTALL.call_once(|| _ = rustls::crypto::aws_lc_rs::default_provider().install_default());
}

#[cfg(test)]
mod tests {
  use super::*;
  use doup_proxy::session::SessionOptions;
  use doup_proxy::spec::{SecretSource, SessionSecret, SessionSpec};
  use tokio::io::{AsyncReadExt, AsyncWriteExt};

  const PLACEHOLDER: &str = "doup_0123456789abcdef0123456789abcdef01234567";

  fn proxied(allow: &[&str]) -> HttpPolicy {
    let spec = SessionSpec {
      id: "test".into(),
      allow: allow.iter().map(ToString::to_string).collect(),
      deny: vec![],
      bot_allow: vec![],
      cache: false,
      secrets: vec![SessionSecret {
        name: "token".into(),
        placeholder: PLACEHOLDER.into(),
        hosts: vec!["127.0.0.1".into()],
        source: SecretSource::Value("real".into()),
      }],
    };
    HttpPolicy::Proxied(Arc::new(Session::new(spec, SessionOptions::default()).unwrap()))
  }

  async fn send(policy: HttpPolicy, url: &str) -> Result<http::Response<WasiBody>, HttpError> {
    let body = http_body_util::Empty::new().map_err(|never| match never {}).boxed_unsync();
    let request =
      http::Request::builder().uri(url).header("authorization", format!("Bearer {PLACEHOLDER}")).body(body).unwrap();
    let mut hooks = HttpHooks { http_policy: policy };
    let sent = Box::into_pin(hooks.send_request(request, None, Box::new(async { Ok(()) })));
    sent.await.map(|(response, _)| response)
  }

  async fn text(response: http::Response<WasiBody>) -> String {
    String::from_utf8(response.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
  }

  /// Answers one request with the `Authorization` header it got.
  async fn echo() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
      let (mut stream, _) = listener.accept().await.unwrap();
      let mut request = Vec::new();
      while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).await.unwrap();
        request.push(byte[0]);
      }
      let request = String::from_utf8(request).unwrap();
      let auth = request.lines().find_map(|line| line.strip_prefix("authorization: ")).unwrap_or_default();
      let response = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{auth}", auth.len());
      stream.write_all(response.as_bytes()).await.unwrap();
    });
    port
  }

  #[tokio::test]
  async fn requests_are_denied_without_a_proxy() {
    let err = send(HttpPolicy::Denied, "https://example.com/").await.unwrap_err();
    assert!(matches!(err, HttpError::HttpRequestDenied), "{err:?}");
  }

  #[tokio::test]
  async fn direct_requests_get_no_rules_and_no_secrets() {
    let port = echo().await;
    // A loopback address, which the proxy would refuse.
    let response = send(HttpPolicy::Direct, &format!("http://127.0.0.1:{port}/")).await.unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(text(response).await, format!("Bearer {PLACEHOLDER}"));
  }

  #[tokio::test]
  async fn the_proxy_explains_what_it_denies() {
    let response = send(proxied(&[]), "http://127.0.0.2:1/").await.unwrap();
    assert_eq!(response.status(), http::StatusCode::FORBIDDEN);
    let reason = response.headers()["x-doup-reason"].to_str().unwrap().to_string();
    assert!(reason.contains("not a public address"), "{reason}");
    assert!(text(response).await.starts_with("doup proxy: "));
  }

  #[tokio::test]
  async fn allowed_requests_get_their_secrets() {
    let port = echo().await;
    let response = send(proxied(&["127.0.0.1"]), &format!("http://127.0.0.1:{port}/")).await.unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(text(response).await, "Bearer real");
  }

  #[tokio::test]
  async fn failures_are_wasi_errors() {
    let unused = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let err = send(proxied(&["127.0.0.1"]), &format!("http://127.0.0.1:{unused}/")).await.unwrap_err();
    assert!(matches!(err, HttpError::Connect(_)), "{err:?}");
  }
}
