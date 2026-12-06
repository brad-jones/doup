//! A plugin's view of the network: where it may go, its secrets & whether it may use the cache. Every request it makes
//! goes through [`Session::send`], whether it came from a WASM plugin or a container through the sidecar proxy.

use crate::cache::{CacheWriter, Cached, Lookup, ResponseCache};
use crate::fetch::{DirectFetch, Fetch};
use crate::oidc::{IdTokenSource, OidcToken};
use crate::policy::{DNS_CACHE_TTL, Policy, Resolver, caching_resolver, system_resolver};
use crate::rules::{Destination, Rule, RuleError, is_non_public_ip, parse_rules};
use crate::secrets::{self, Placeholder};
use crate::spec::{CacheStatus, Decision, LogEntry, SecretSource, SessionSpec};
use crate::upstream::{BodyError, BoxError, Scheme, Target, Timeouts, Upstream, UpstreamBody, UpstreamError};
use crate::util::{random_hex, rfc3339};
use bytes::Bytes;
use http::header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue, UPGRADE};
use http::{Method, Request, Response, StatusCode};
use http_body::{Body, Frame, SizeHint};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Instant, SystemTime};
use tokio_util::io::ReaderStream;

/// The body of a response from [`Session::send`].
pub type ProxyBody = BoxBody<Bytes, BodyError>;

/// Called with every request a session's plugin made, once its response's headers are known.
pub trait LogSink: Send + Sync {
  fn log(&self, entry: LogEntry);
}

impl<F: Fn(LogEntry) + Send + Sync> LogSink for F {
  fn log(&self, entry: LogEntry) {
    self(entry)
  }
}

/// Emits `entry` as a tracing event on the `doup::proxy` target, `debug` when allowed, `warn` otherwise.
pub fn trace(plugin: &str, entry: &LogEntry) {
  let status = entry.status.map(|status| status.to_string()).unwrap_or_default();
  let secrets = entry.secrets_used.join(",");
  let cache = format!("{:?}", entry.cache).to_lowercase();
  let reason = entry.reason.as_deref().unwrap_or_default();
  macro_rules! event {
    ($level:ident, $message:literal) => {
      tracing::$level!(
        target: "doup::proxy",
        plugin,
        method = %entry.method,
        url = %entry.url,
        status,
        cache,
        duration_ms = entry.duration_ms,
        secrets_used = secrets,
        reason,
        $message
      )
    };
  }
  match entry.decision {
    Decision::Allowed => event!(debug, "request"),
    Decision::Denied => event!(warn, "request denied"),
    Decision::Error => event!(warn, "request failed"),
  }
}

/// Every way [`Session::new`] can fail. Never holds a secret.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
  #[error("invalid network rule")]
  Rule(#[from] RuleError),

  #[error("secret {name} has no hosts, it would never be sent anywhere")]
  NoHosts { name: String },

  #[error("the placeholder of secret {name} must be at least 16 of `A-Z a-z 0-9 _ -`")]
  Placeholder { name: String },
}

/// Why [`Session::send`] sent nothing on.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
  /// The request is not allowed, the plugin should get `status`.
  #[error("{reason}")]
  Denied { status: StatusCode, reason: String },

  /// Sending the request failed.
  #[error("{reason}")]
  Failed { reason: String, source: Option<UpstreamError> },
}

impl SendError {
  /// What the plugin gets instead of a response, a `text/plain` explanation.
  pub fn into_response(self) -> Response<ProxyBody> {
    let (status, reason) = match self {
      Self::Denied { status, reason } => (status, reason),
      Self::Failed { reason, .. } => (StatusCode::BAD_GATEWAY, reason),
    };
    error_response(status, &reason)
  }
}

/// A `text/plain` response from the proxy itself.
pub fn error_response(status: StatusCode, reason: &str) -> Response<ProxyBody> {
  let mut response = Response::new(full(format!("doup proxy: {reason}\n")));
  *response.status_mut() = status;
  response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
  if let Ok(value) = HeaderValue::from_str(reason) {
    response.headers_mut().insert(HeaderName::from_static("x-doup-reason"), value);
  }
  response
}

fn full(body: impl Into<Bytes>) -> ProxyBody {
  Full::new(body.into()).map_err(|never| match never {}).boxed()
}

/// What a [`Session`] needs besides its [`SessionSpec`].
pub struct SessionOptions {
  /// The shared response cache, `None` turns it off.
  pub cache: Option<ResponseCache>,
  pub resolver: Resolver,
  pub upstream: Upstream,
  /// Where ID tokens for OIDC secrets come from.
  pub id_tokens: Option<Arc<dyn IdTokenSource>>,
  /// Sends the proxy's own requests, eg: to exchange OIDC tokens.
  pub fetch: Arc<dyn Fetch>,
  pub log: Arc<dyn LogSink>,
}

impl Default for SessionOptions {
  fn default() -> Self {
    Self {
      cache: None,
      resolver: caching_resolver(system_resolver(), DNS_CACHE_TTL),
      upstream: Upstream::default(),
      id_tokens: None,
      fetch: Arc::new(DirectFetch::default()),
      log: Arc::new(|entry: LogEntry| trace("", &entry)),
    }
  }
}

struct Secret {
  name: String,
  placeholder: String,
  hosts: Vec<Rule>,
  source: Source,
}

enum Source {
  Value(String),
  Oidc(Box<OidcToken>),
}

impl Placeholder for Secret {
  fn name(&self) -> &str {
    &self.name
  }
  fn placeholder(&self) -> &str {
    &self.placeholder
  }
  fn hosts(&self) -> &[Rule] {
    &self.hosts
  }
}

/// One plugin's view of the network, see the [module docs](self).
pub struct Session {
  id: String,
  policy: Policy,
  secrets: Vec<Secret>,
  /// Real values that have been resolved so far, with their placeholders, to scrub from responses.
  reals: Mutex<Vec<(String, String)>>,
  cache: Option<ResponseCache>,
  resolver: Resolver,
  upstream: Upstream,
  log: Arc<dyn LogSink>,
}

impl fmt::Debug for Session {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let secrets: Vec<_> = self.secrets.iter().map(|secret| &secret.name).collect();
    f.debug_struct("Session").field("id", &self.id).field("policy", &self.policy).field("secrets", &secrets).finish()
  }
}

const HOP_BY_HOP: [&str; 10] = [
  "connection",
  "proxy-connection",
  "keep-alive",
  "proxy-authorization",
  "proxy-authenticate",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "expect",
];

/// `headers` without hop-by-hop ones, which are only meant for the connection they arrived on.
fn end_to_end(headers: &HeaderMap) -> HeaderMap {
  let listed: Vec<String> = headers
    .get_all(CONNECTION)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .flat_map(|value| value.split(',').map(|name| name.trim().to_ascii_lowercase()))
    .collect();
  let mut out = HeaderMap::with_capacity(headers.len());
  for (name, value) in headers {
    if !HOP_BY_HOP.contains(&name.as_str()) && !listed.iter().any(|listed| listed == name.as_str()) {
      out.append(name.clone(), value.clone());
    }
  }
  out
}

impl Session {
  /// # Errors
  ///
  /// [`SessionError`] when a rule or secret is invalid.
  pub fn new(spec: SessionSpec, options: SessionOptions) -> Result<Self, SessionError> {
    let secrets: Vec<Secret> = spec
      .secrets
      .into_iter()
      .map(|secret| {
        if secret.hosts.is_empty() {
          return Err(SessionError::NoHosts { name: secret.name });
        }
        let valid = secret.placeholder.len() >= 16
          && secret.placeholder.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
          return Err(SessionError::Placeholder { name: secret.name });
        }
        let source = match secret.source {
          SecretSource::Value(value) => Source::Value(value),
          SecretSource::Oidc(credential) => {
            Source::Oidc(Box::new(OidcToken::new(credential, options.id_tokens.clone(), options.fetch.clone())))
          }
        };
        Ok(Secret { hosts: parse_rules(&secret.hosts)?, name: secret.name, placeholder: secret.placeholder, source })
      })
      .collect::<Result<_, _>>()?;
    // The bot config gives a secret's hosts, so they may be reached even on a private network, eg: GitHub Enterprise.
    let policy = Policy::new(&spec.allow, &spec.deny)?
      .with_bot_allow(&spec.bot_allow)?
      .trusting(secrets.iter().flat_map(|secret| secret.hosts.iter().cloned()));
    Ok(Self {
      id: spec.id,
      policy,
      secrets,
      reals: Mutex::default(),
      cache: options.cache.filter(|_| spec.cache),
      resolver: options.resolver,
      upstream: options.upstream,
      log: options.log,
    })
  }

  pub fn id(&self) -> &str {
    &self.id
  }

  /// Checks what can be checked before resolving `host`, see [`Policy::precheck`]. A denial is logged.
  pub fn precheck(&self, target: &Target) -> Option<String> {
    let reason = self.policy.precheck(&target.host, target.port)?;
    let mut entry = self.entry(&Method::CONNECT, target.url(""));
    entry.decision = Decision::Denied;
    entry.status = Some(StatusCode::FORBIDDEN.as_u16());
    entry.reason = Some(reason.clone());
    self.log.log(entry);
    Some(reason)
  }

  fn entry(&self, method: &Method, url: String) -> LogEntry {
    LogEntry {
      session_id: self.id.clone(),
      request_id: random_hex(8),
      time: rfc3339(SystemTime::now()),
      method: method.to_string(),
      url,
      status: None,
      decision: Decision::Allowed,
      reason: None,
      cache: CacheStatus::Bypass,
      duration_ms: 0.0,
      secrets_used: Vec::new(),
    }
  }

  /// Sends `request` to `target`, if the session allows it. Its URI may be in origin or absolute form, only the path
  /// & query are used. Placeholders in its headers are swapped for their secrets & secrets in the response's headers
  /// back for their placeholders. Every request is logged.
  ///
  /// # Errors
  ///
  /// [`SendError`] when the request is denied, or there's no response.
  pub async fn send<B>(
    &self,
    target: Target,
    request: Request<B>,
    timeouts: Timeouts,
  ) -> Result<Response<ProxyBody>, SendError>
  where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
  {
    let started = Instant::now();
    let path = request.uri().path_and_query().map_or("/", |path| path.as_str()).to_string();
    let mut entry = self.entry(request.method(), target.url(&path));
    let result = self.forward(&target, &path, request, timeouts, &mut entry).await;
    entry.duration_ms = (started.elapsed().as_secs_f64() * 1_000_000.0).round() / 1000.0;
    match &result {
      Ok(response) => entry.status = Some(response.status().as_u16()),
      Err(SendError::Denied { status, reason }) => {
        entry.decision = Decision::Denied;
        entry.status = Some(status.as_u16());
        entry.reason = Some(reason.clone());
      }
      Err(SendError::Failed { reason, .. }) => {
        entry.decision = Decision::Error;
        entry.reason = Some(reason.clone());
      }
    }
    self.log.log(entry);
    result
  }

  async fn forward<B>(
    &self,
    target: &Target,
    path: &str,
    request: Request<B>,
    timeouts: Timeouts,
    entry: &mut LogEntry,
  ) -> Result<Response<ProxyBody>, SendError>
  where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
  {
    let deny = |status, reason: String| Err(SendError::Denied { status, reason });
    let (parts, body) = request.into_parts();
    if parts.headers.contains_key(UPGRADE) {
      return deny(StatusCode::NOT_IMPLEMENTED, "upgrading connections is not supported".into());
    }
    // Only one Host may reach the upstream & it must be the one the request was checked against.
    if parts.headers.get_all(HOST).iter().count() > 1 {
      return deny(StatusCode::BAD_REQUEST, "more than one Host header".into());
    }

    let ip = match self.policy.resolve(&target.host, target.port, &self.resolver).await {
      Ok(ip) => ip,
      Err(reason) => return deny(StatusCode::FORBIDDEN, reason),
    };
    let dest = Destination { host: &target.host, port: target.port, ip: Some(ip) };

    let mut headers = end_to_end(&parts.headers);
    headers.remove(HOST);
    let host = HeaderValue::from_str(&target.authority())
      .map_err(|_| SendError::Denied { status: StatusCode::BAD_REQUEST, reason: "invalid host".into() })?;
    headers.insert(HOST, host);

    let used = secrets::used(&headers, &self.secrets);
    if let Some(reason) = secrets::check_hosts(&self.secrets, &used, &dest) {
      return deny(StatusCode::FORBIDDEN, reason);
    }
    // Over plain HTTP anyone on the way could read the secret, which only stays within a private network.
    if !used.is_empty() && target.scheme == Scheme::Http && !is_non_public_ip(ip) {
      let reason = format!("secrets are only sent to {} over https", target.authority());
      return deny(StatusCode::FORBIDDEN, reason);
    }
    entry.secrets_used = used.iter().map(|&index| self.secrets[index].name.clone()).collect();
    let mut upstream_headers = headers.clone();
    if !used.is_empty() {
      let mut values = Vec::with_capacity(used.len());
      for &index in &used {
        let secret = &self.secrets[index];
        let value = match &secret.source {
          Source::Value(value) => value.clone(),
          Source::Oidc(token) => token.get().await.map_err(|err| SendError::Failed {
            reason: format!("could not resolve secret {}: {}", secret.name, error_chain(&err)),
            source: None,
          })?,
        };
        self.remember(&value, &secret.placeholder);
        values.push((secret.placeholder.as_str(), value));
      }
      let replacements: Vec<(&str, &str)> = values.iter().map(|(from, to)| (*from, to.as_str())).collect();
      secrets::inject(&mut upstream_headers, &replacements)
        .map_err(|err| SendError::Failed { reason: err.to_string(), source: None })?;
    }

    // What the plugin asked for, for when a revalidation's answer can't be used, see below.
    let plugin_headers = upstream_headers.clone();

    // The cache only ever sees the placeholders. Secrets may be in any header, so a request carrying one is treated
    // as authorized by the shared cache rules.
    let mut cache = None;
    let mut stale = None;
    if let Some(store) = self.cache.as_ref().filter(|_| parts.method == Method::GET) {
      let mut cache_headers = headers.clone();
      if !used.is_empty() && !cache_headers.contains_key(AUTHORIZATION) {
        cache_headers.insert(AUTHORIZATION, HeaderValue::from_static("doup-secret"));
      }
      let mut cache_request = Request::get(target.url(path))
        .body(())
        .map_err(|err| SendError::Failed { reason: format!("invalid URL: {err}"), source: None })?;
      *cache_request.headers_mut() = cache_headers;
      let cache_request = cache_request.into_parts().0;
      entry.cache = CacheStatus::Miss;
      match store.lookup(&cache_request) {
        Some(Lookup::Fresh(cached)) => {
          entry.cache = CacheStatus::Hit;
          return Ok(cached_response(cached));
        }
        Some(Lookup::Stale(found)) => {
          upstream_headers.remove(http::header::IF_NONE_MATCH);
          upstream_headers.remove(http::header::IF_MODIFIED_SINCE);
          upstream_headers.extend(found.conditional.clone());
          stale = Some(found);
        }
        None => {}
      }
      cache = Some((store, cache_request));
    }

    let (mut head, mut body) = self.upstream(target, ip, &parts.method, path, upstream_headers, body, timeouts).await?;
    if let (Some(found), Some((store, cache_request))) = (stale, &cache)
      && head.status == StatusCode::NOT_MODIFIED
    {
      if let Some(cached) = store.revalidated(found, cache_request, &head) {
        entry.cache = CacheStatus::Revalidated;
        return Ok(cached_response(cached));
      }
      // The 304 answers the cache's validators, not the plugin's request, & the cached response is gone or can't be
      // used (the cache forgot it), so ask again as the plugin did. Only GETs are cached, so there's no body to resend.
      let empty = http_body_util::Empty::<Bytes>::new();
      (head, body) = self.upstream(target, ip, &parts.method, path, plugin_headers, empty, timeouts).await?;
    }

    let writer = cache.and_then(|(store, cache_request)| store.store(&cache_request, &head));
    Ok(Response::from_parts(head, TeeBody { inner: body, writer }.boxed()))
  }

  /// Sends a request upstream, returning the response's head (end to end headers only, real secrets swapped back for
  /// their placeholders) & body.
  #[allow(clippy::too_many_arguments)]
  async fn upstream<B>(
    &self,
    target: &Target,
    ip: std::net::IpAddr,
    method: &Method,
    path: &str,
    headers: HeaderMap,
    body: B,
    timeouts: Timeouts,
  ) -> Result<(http::response::Parts, UpstreamBody), SendError>
  where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
  {
    let mut request = Request::new(body);
    *request.method_mut() = method.clone();
    *request.uri_mut() = path.parse().unwrap_or_else(|_| http::Uri::from_static("/"));
    *request.headers_mut() = headers;
    let response = self
      .upstream
      .send(target, ip, request, timeouts)
      .await
      .map_err(|err| SendError::Failed { reason: error_chain(&err), source: Some(err) })?;
    let (mut head, body) = response.into_parts();
    head.headers = end_to_end(&head.headers);
    secrets::scrub(&mut head.headers, &self.reals.lock().unwrap_or_else(PoisonError::into_inner));
    Ok((head, body))
  }

  fn remember(&self, real: &str, placeholder: &str) {
    let mut reals = self.reals.lock().unwrap_or_else(PoisonError::into_inner);
    if !reals.iter().any(|(known, _)| known == real) {
      reals.push((real.to_string(), placeholder.to_string()));
    }
  }
}

fn cached_response(cached: Cached) -> Response<ProxyBody> {
  let Cached { head, body } = cached;
  let stream = ReaderStream::new(tokio::fs::File::from_std(body));
  let body =
    StreamBody::new(futures_util::StreamExt::map(stream, |chunk| chunk.map(Frame::data).map_err(BodyError::Cache)));
  Response::from_parts(head, body.boxed())
}

/// `error` & every one of its causes, separated by `: `.
pub fn error_chain(error: &dyn std::error::Error) -> String {
  std::iter::successors(Some(error), |err| err.source()).map(ToString::to_string).collect::<Vec<_>>().join(": ")
}

/// Passes a body through, writing it to the cache on the way.
struct TeeBody<B> {
  inner: B,
  writer: Option<CacheWriter>,
}

impl<B: Body<Data = Bytes, Error = BodyError> + Unpin> Body for TeeBody<B> {
  type Data = Bytes;
  type Error = BodyError;

  fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, BodyError>>> {
    let polled = Pin::new(&mut self.inner).poll_frame(cx);
    match &polled {
      Poll::Ready(Some(Ok(frame))) => {
        if let (Some(data), Some(writer)) = (frame.data_ref(), self.writer.as_mut()) {
          writer.write(data);
        }
        // Readers stop polling once the body says it has ended, so it may never return `None`.
        if self.inner.is_end_stream()
          && let Some(writer) = self.writer.take()
        {
          writer.finish();
        }
      }
      Poll::Ready(None) => {
        if let Some(writer) = self.writer.take() {
          writer.finish();
        }
      }
      Poll::Ready(Some(Err(_))) => self.writer = None,
      Poll::Pending => {}
    }
    polled
  }

  fn is_end_stream(&self) -> bool {
    self.inner.is_end_stream()
  }

  fn size_hint(&self) -> SizeHint {
    self.inner.size_hint()
  }
}
