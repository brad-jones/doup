//! The proxy server that the containers a plugin runs talk to, through `HTTP(S)_PROXY`.
//!
//! Plain HTTP requests arrive in absolute-form. HTTPS is intercepted: every `CONNECT` is answered with a certificate
//! minted by the proxy's [`CertAuthority`], so that the requests within can be checked & have secrets injected
//! exactly like plain HTTP. Every request goes through the one [`Session`] the server was started with.

use crate::ca::CertAuthority;
use crate::rules::normalize_host;
use crate::session::{ProxyBody, Session, error_response};
use crate::upstream::{Scheme, Target, Timeouts};
use http::header::HOST;
use http::{Method, Request, Response, StatusCode, Version};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

/// Serves every connection accepted by `listener`, forever.
///
/// # Errors
///
/// When accepting a connection fails for a reason other than the client going away.
pub async fn serve(listener: TcpListener, session: Arc<Session>, ca: Arc<CertAuthority>) -> io::Result<()> {
  loop {
    let (stream, _) = match listener.accept().await {
      Ok(accepted) => accepted,
      Err(err) if is_transient(&err) => continue,
      Err(err) => return Err(err),
    };
    let _ = stream.set_nodelay(true);
    tokio::spawn(serve_connection(stream, session.clone(), ca.clone()));
  }
}

fn is_transient(err: &io::Error) -> bool {
  matches!(err.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted)
}

async fn serve_connection(stream: TcpStream, session: Arc<Session>, ca: Arc<CertAuthority>) {
  let service = service_fn(move |request| {
    let (session, ca) = (session.clone(), ca.clone());
    async move { Ok::<_, Infallible>(outer(request, session, ca).await) }
  });
  let _ =
    hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).with_upgrades().await;
}

/// Handles a request to the proxy itself: a `CONNECT`, or a plain HTTP request in absolute-form.
async fn outer(request: Request<Incoming>, session: Arc<Session>, ca: Arc<CertAuthority>) -> Response<ProxyBody> {
  if request.method() == Method::CONNECT {
    return connect(request, session, ca);
  }
  let Some(target) = Target::from_uri(request.uri()) else {
    return error_response(StatusCode::BAD_REQUEST, "expected a request in absolute-form, ie: through HTTP_PROXY");
  };
  if target.scheme != Scheme::Http {
    return error_response(StatusCode::BAD_REQUEST, "https must be tunnelled with CONNECT, ie: through HTTPS_PROXY");
  }
  session.send(target, request, Timeouts::default()).await.unwrap_or_else(|err| err.into_response())
}

/// Answers a `CONNECT` & intercepts the TLS connection within.
fn connect(request: Request<Incoming>, session: Arc<Session>, ca: Arc<CertAuthority>) -> Response<ProxyBody> {
  let Some((host, port)) =
    request.uri().authority().and_then(|authority| Some((authority.host(), authority.port_u16()?)))
  else {
    return error_response(StatusCode::BAD_REQUEST, "expected host:port");
  };
  let target = Target::new(Scheme::Https, host, port);
  if let Some(reason) = session.precheck(&target) {
    return error_response(StatusCode::FORBIDDEN, &reason);
  }
  let config = match ca.server_config(&target.host) {
    Ok(config) => config,
    Err(err) => return error_response(StatusCode::BAD_GATEWAY, &err.to_string()),
  };

  tokio::spawn(async move {
    let Ok(upgraded) = hyper::upgrade::on(request).await else { return };
    let Ok(tls) = TlsAcceptor::from(config).accept(TokioIo::new(upgraded)).await else { return };
    // Clients that speak HTTP/2 (eg: cargo, through curl) multiplex their requests on the one tunnel.
    let http2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
    let service = service_fn(move |request| {
      let (session, target) = (session.clone(), target.clone());
      async move { Ok::<_, Infallible>(inner(request, session, target).await) }
    });
    let io = TokioIo::new(tls);
    let _ = if http2 {
      hyper::server::conn::http2::Builder::new(TokioExecutor::new()).serve_connection(io, service).await
    } else {
      hyper::server::conn::http1::Builder::new().serve_connection(io, service).await
    };
  });
  Response::new(ProxyBody::default())
}

/// Handles a request within an intercepted `CONNECT` tunnel to `target`.
async fn inner(request: Request<Incoming>, session: Arc<Session>, target: Target) -> Response<ProxyBody> {
  // HTTP/2 requests always have their host in the URI (from `:authority`), HTTP/1 ones only in `Host`.
  let host = match request.uri().authority() {
    Some(authority) if request.version() == Version::HTTP_2 => Some(authority.host()),
    Some(_) => return error_response(StatusCode::BAD_REQUEST, "expected a request in origin-form"),
    None => request.headers().get(HOST).and_then(|host| host.to_str().ok()).map(|host| {
      host.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h)
    }),
  };
  if let Some(host) = host
    && normalize_host(host) != target.host
  {
    return error_response(StatusCode::MISDIRECTED_REQUEST, &format!("{host} is not {}", target.host));
  }
  if !request.uri().path().starts_with('/') {
    return error_response(StatusCode::BAD_REQUEST, "expected a request in origin-form");
  }
  session.send(target, request, Timeouts::default()).await.unwrap_or_else(|err| err.into_response())
}
