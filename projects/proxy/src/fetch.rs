//! A minimal HTTP client for the proxy's own requests, eg: to exchange an OIDC token. These aren't a plugin's
//! requests, so no policy applies to them.

use crate::policy::{DNS_CACHE_TTL, Resolver, caching_resolver, system_resolver};
use crate::upstream::{Target, Timeouts, Upstream, UpstreamError};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::header::{HOST, HeaderValue, USER_AGENT};
use http::{Request, Response};
use http_body_util::{BodyExt, Full, Limited};

/// The most of a response body [`DirectFetch`] reads.
const MAX_BODY: usize = 10 * 1024 * 1024;

/// Every way a fetch can fail.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
  #[error("'{0}' is not an absolute http(s) URL")]
  InvalidUrl(String),

  #[error("could not resolve {host}")]
  Resolve { host: String, source: std::io::Error },

  #[error("the request to {target} failed")]
  Upstream { target: String, source: UpstreamError },

  #[error("reading the response from {target} failed")]
  Body { target: String, source: Box<dyn std::error::Error + Send + Sync> },
}

/// Sends a request & reads the whole response.
pub trait Fetch: Send + Sync {
  fn fetch(&self, request: Request<Bytes>) -> BoxFuture<'_, Result<Response<Bytes>, FetchError>>;
}

/// Fetches straight from the network, resolving hosts with the OS.
#[derive(Clone)]
pub struct DirectFetch {
  upstream: Upstream,
  resolver: Resolver,
}

impl Default for DirectFetch {
  fn default() -> Self {
    Self::new(Upstream::default(), caching_resolver(system_resolver(), DNS_CACHE_TTL))
  }
}

impl DirectFetch {
  pub fn new(upstream: Upstream, resolver: Resolver) -> Self {
    Self { upstream, resolver }
  }

  async fn send(&self, request: Request<Bytes>) -> Result<Response<Bytes>, FetchError> {
    let target = Target::from_uri(request.uri()).ok_or_else(|| FetchError::InvalidUrl(request.uri().to_string()))?;
    let ip = match target.host.parse() {
      Ok(ip) => ip,
      Err(_) => {
        let resolve = |source| FetchError::Resolve { host: target.host.clone(), source };
        let ips = (self.resolver)(target.host.clone()).await.map_err(resolve)?;
        *ips.first().ok_or_else(|| resolve(std::io::ErrorKind::NotFound.into()))?
      }
    };
    let (mut parts, body) = request.into_parts();
    let host = HeaderValue::from_str(&target.authority()).map_err(|_| FetchError::InvalidUrl(target.to_string()))?;
    parts.headers.insert(HOST, host);
    parts
      .headers
      .entry(USER_AGENT)
      .or_insert(HeaderValue::from_static(concat!("doup-proxy/", env!("CARGO_PKG_VERSION"))));
    let request = Request::from_parts(parts, Full::new(body));

    let response = self
      .upstream
      .send(&target, ip, request, Timeouts::default())
      .await
      .map_err(|source| FetchError::Upstream { target: target.to_string(), source })?;
    let (parts, body) = response.into_parts();
    let body = Limited::new(body, MAX_BODY)
      .collect()
      .await
      .map_err(|source| FetchError::Body { target: target.to_string(), source })?
      .to_bytes();
    Ok(Response::from_parts(parts, body))
  }
}

impl Fetch for DirectFetch {
  fn fetch(&self, request: Request<Bytes>) -> BoxFuture<'_, Result<Response<Bytes>, FetchError>> {
    Box::pin(self.send(request))
  }
}
