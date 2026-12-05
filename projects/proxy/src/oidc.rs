//! Mints short lived credentials from OIDC ID tokens, the same exchanges as Dependabot's proxy.

use crate::fetch::{Fetch, FetchError};
use crate::spec::{GithubIdToken, OidcCredential};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use hmac::{Hmac, Mac};
use http::header::{ACCEPT, AUTHORIZATION};
use http::{Method, Request};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use url::Url;

const MINUTE: Duration = Duration::from_secs(60);

/// Every way minting a credential can fail. Never holds a token.
#[derive(Debug, thiserror::Error)]
pub enum OidcError {
  #[error(
    "no OIDC ID token is available, run in GitHub Actions with the `id-token: write` permission to use OIDC secrets"
  )]
  NoIdToken,

  #[error("the request to {what} failed")]
  Fetch { what: &'static str, source: FetchError },

  #[error("{what} returned status {status}: {body}")]
  Status { what: &'static str, status: u16, body: String },

  #[error("{what} returned an invalid response: {reason}")]
  InvalidResponse { what: &'static str, reason: String },

  #[error("the {provider} config is invalid: {reason}")]
  InvalidConfig { provider: &'static str, reason: String },

  #[error("the {provider} token expires too soon to be used")]
  ExpiresTooSoon { provider: &'static str },
}

/// Fetches an OIDC ID token for an audience, from wherever the host gets them, eg: GitHub Actions.
pub trait IdTokenSource: Send + Sync {
  fn id_token<'a>(&'a self, audience: &'a str) -> BoxFuture<'a, Result<String, OidcError>>;
}

/// ID tokens from GitHub Actions, see <https://docs.github.com/en/actions/reference/security/oidc>.
pub struct GithubActions {
  config: GithubIdToken,
  fetch: Arc<dyn Fetch>,
}

impl GithubActions {
  pub fn new(config: GithubIdToken, fetch: Arc<dyn Fetch>) -> Self {
    Self { config, fetch }
  }

  async fn fetch_token(&self, audience: &str) -> Result<String, OidcError> {
    const WHAT: &str = "GitHub Actions' ID token endpoint";
    let mut url = Url::parse(&self.config.request_url)
      .map_err(|err| OidcError::InvalidConfig { provider: "github", reason: err.to_string() })?;
    if !audience.is_empty() {
      url.query_pairs_mut().append_pair("audience", audience);
    }
    let request = Request::get(url.as_str())
      .header(AUTHORIZATION, format!("Bearer {}", self.config.request_token))
      .header(ACCEPT, "application/json; api-version=2.0")
      .body(Bytes::new())
      .map_err(|err| OidcError::InvalidConfig { provider: "github", reason: err.to_string() })?;
    #[derive(Deserialize)]
    struct Body {
      value: Option<String>,
    }
    let body: Body = json_response(WHAT, self.fetch.fetch(request).await)?;
    required(WHAT, body.value, "value")
  }
}

impl IdTokenSource for GithubActions {
  fn id_token<'a>(&'a self, audience: &'a str) -> BoxFuture<'a, Result<String, OidcError>> {
    Box::pin(self.fetch_token(audience))
  }
}

/// The audience of the ID token each provider expects, matching Dependabot's defaults.
pub fn audience_for(credential: &OidcCredential) -> String {
  match credential {
    OidcCredential::Azure { .. } => "api://AzureADTokenExchange".to_string(),
    OidcCredential::Jfrog { audience, .. } => audience.clone().unwrap_or_default(),
    OidcCredential::Aws { audience, .. } => audience.clone().unwrap_or_else(|| "sts.amazonaws.com".to_string()),
    OidcCredential::Cloudsmith { audience, .. } => audience.clone(),
    OidcCredential::Gcp { audience, workload_identity_provider, .. } => {
      audience.clone().unwrap_or_else(|| format!("//iam.googleapis.com/{workload_identity_provider}"))
    }
  }
}

/// A minted credential.
#[derive(Clone, PartialEq, Eq)]
pub struct AccessToken {
  pub token: String,
  pub expires_at: SystemTime,
}

impl fmt::Debug for AccessToken {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("AccessToken").field("expires_at", &self.expires_at).finish_non_exhaustive()
  }
}

fn request(method: Method, url: &str, headers: &[(&str, &str)], body: impl Into<Bytes>) -> Request<Bytes> {
  let mut builder = Request::builder().method(method).uri(url);
  for (name, value) in headers {
    builder = builder.header(*name, *value);
  }
  builder.body(body.into()).unwrap_or_default()
}

fn form(pairs: &[(&str, &str)]) -> String {
  url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
}

/// The body of a successful response.
fn body(what: &'static str, response: Result<http::Response<Bytes>, FetchError>) -> Result<Bytes, OidcError> {
  let response = response.map_err(|source| OidcError::Fetch { what, source })?;
  if !response.status().is_success() {
    let body = String::from_utf8_lossy(response.body());
    let body: String = body.chars().take(500).collect();
    return Err(OidcError::Status { what, status: response.status().as_u16(), body });
  }
  Ok(response.into_body())
}

fn json_response<T: serde::de::DeserializeOwned>(
  what: &'static str,
  response: Result<http::Response<Bytes>, FetchError>,
) -> Result<T, OidcError> {
  serde_json::from_slice(&body(what, response)?)
    .map_err(|err| OidcError::InvalidResponse { what, reason: err.to_string() })
}

fn required<T>(what: &'static str, value: Option<T>, field: &str) -> Result<T, OidcError> {
  value.ok_or_else(|| OidcError::InvalidResponse { what, reason: format!("{field} is missing") })
}

fn secs(seconds: u64) -> Duration {
  Duration::from_secs(seconds)
}

#[derive(Deserialize)]
struct OAuthToken {
  access_token: Option<String>,
  expires_in: Option<u64>,
}

/// Exchanges `id_token` for a short lived access token.
///
/// # Errors
///
/// [`OidcError`] when the exchange fails.
pub async fn exchange(
  credential: &OidcCredential,
  id_token: &str,
  fetch: &dyn Fetch,
) -> Result<AccessToken, OidcError> {
  let now = SystemTime::now();
  match credential {
    OidcCredential::Azure { tenant_id, client_id } => {
      const WHAT: &str = "Azure AD";
      let body = form(&[
        ("client_id", client_id),
        ("scope", "499b84ac-1321-427f-aa17-267ca6975798/.default"),
        ("client_assertion_type", "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"),
        ("client_assertion", id_token),
        ("grant_type", "client_credentials"),
      ]);
      let url = format!("https://login.microsoftonline.com/{tenant_id}/oauth2/v2.0/token");
      let request = request(Method::POST, &url, &[("content-type", "application/x-www-form-urlencoded")], body);
      let token: OAuthToken = json_response(WHAT, fetch.fetch(request).await)?;
      Ok(AccessToken {
        token: required(WHAT, token.access_token, "access_token")?,
        expires_at: now + secs(token.expires_in.unwrap_or(0)),
      })
    }
    OidcCredential::Jfrog { url, provider_name, audience, identity_mapping_name } => {
      const WHAT: &str = "JFrog";
      let mut body = json!({
        "grant_type": "urn:ietf:params:oauth:grant-type:token-exchange",
        "subject_token_type": "urn:ietf:params:oauth:token-type:id_token",
        "subject_token": id_token,
        "provider_name": provider_name,
        "provider_type": "GitHub",
      });
      if let Some(audience) = audience.as_deref().filter(|a| !a.is_empty()) {
        body["audience"] = json!(audience);
      }
      if let Some(name) = identity_mapping_name.as_deref().filter(|n| !n.is_empty()) {
        body["identity_mapping_name"] = json!(name);
      }
      let url = format!("{}/access/api/v1/oidc/token", url.trim_end_matches('/'));
      let request = request(Method::POST, &url, &[("content-type", "application/json")], body.to_string());
      let token: OAuthToken = json_response(WHAT, fetch.fetch(request).await)?;
      Ok(AccessToken {
        token: required(WHAT, token.access_token, "access_token")?,
        expires_at: now + secs(token.expires_in.unwrap_or(24 * 60 * 60)),
      })
    }
    OidcCredential::Aws { region, account_id, role_name, domain, domain_owner, .. } => {
      let role_arn = format!("arn:aws:iam::{account_id}:role/{role_name}");
      let body = form(&[
        ("Action", "AssumeRoleWithWebIdentity"),
        ("Version", "2011-06-15"),
        ("RoleArn", &role_arn),
        ("RoleSessionName", "doup"),
        ("WebIdentityToken", id_token),
      ]);
      let sts = request(
        Method::POST,
        "https://sts.amazonaws.com/",
        &[("content-type", "application/x-www-form-urlencoded")],
        body,
      );
      let xml = body_text("AWS STS", fetch.fetch(sts).await)?;
      let credentials = AwsCredentials {
        access_key_id: xml_tag("AWS STS", &xml, "AccessKeyId")?,
        secret_access_key: xml_tag("AWS STS", &xml, "SecretAccessKey")?,
        session_token: Some(xml_tag("AWS STS", &xml, "SessionToken")?),
      };

      const WHAT: &str = "AWS CodeArtifact";
      let mut url = Url::parse(&format!("https://codeartifact.{region}.amazonaws.com/v1/authorization-token"))
        .map_err(|err| OidcError::InvalidConfig { provider: "aws", reason: err.to_string() })?;
      url.query_pairs_mut().append_pair("domain", domain).append_pair("domain-owner", domain_owner);
      let signed = sign_v4(
        &SigV4 { method: "POST", url: &url, headers: &[], body: b"", region, service: "codeartifact" },
        &credentials,
        OffsetDateTime::now_utc(),
      );
      let headers: Vec<(&str, &str)> = signed.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
      let request = request(Method::POST, url.as_str(), &headers, Bytes::new());
      #[derive(Deserialize)]
      #[serde(rename_all = "camelCase")]
      struct Token {
        authorization_token: Option<String>,
        expiration: Option<f64>,
      }
      let token: Token = json_response(WHAT, fetch.fetch(request).await)?;
      let expiration = required(WHAT, token.expiration, "expiration")?;
      Ok(AccessToken {
        token: required(WHAT, token.authorization_token, "authorizationToken")?,
        expires_at: SystemTime::UNIX_EPOCH + Duration::from_secs_f64(expiration.max(0.0)),
      })
    }
    OidcCredential::Cloudsmith { namespace, service_slug, api_host, .. } => {
      const WHAT: &str = "Cloudsmith";
      let host = api_host.as_deref().unwrap_or("api.cloudsmith.io");
      let url = format!("https://{host}/openid/{namespace}/");
      let body = json!({ "oidc_token": id_token, "service_slug": service_slug }).to_string();
      let request =
        request(Method::POST, &url, &[("content-type", "application/json"), ("accept", "application/json")], body);
      #[derive(Deserialize)]
      struct Token {
        token: Option<String>,
      }
      let token: Token = json_response(WHAT, fetch.fetch(request).await)?;
      // Cloudsmith tokens are valid for 2 hours according to their documentation.
      Ok(AccessToken { token: required(WHAT, token.token, "token")?, expires_at: now + 120 * MINUTE })
    }
    OidcCredential::Gcp { service_account, .. } => {
      const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
      let body = json!({
        "audience": audience_for(credential),
        "grantType": "urn:ietf:params:oauth:grant-type:token-exchange",
        "requestedTokenType": "urn:ietf:params:oauth:token-type:access_token",
        "subjectTokenType": "urn:ietf:params:oauth:token-type:jwt",
        "subjectToken": id_token,
        "scope": SCOPE,
      })
      .to_string();
      let json_headers = [("content-type", "application/json"), ("accept", "application/json")];
      let sts = request(Method::POST, "https://sts.googleapis.com/v1/token", &json_headers, body);
      let federated: OAuthToken = json_response("Google STS", fetch.fetch(sts).await)?;
      let token = required("Google STS", federated.access_token, "access_token")?;
      let Some(service_account) = service_account else {
        return Ok(AccessToken { token, expires_at: now + secs(federated.expires_in.unwrap_or(0)) });
      };

      const WHAT: &str = "Google IAM";
      let url = format!(
        "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/{service_account}:generateAccessToken"
      );
      let bearer = format!("Bearer {token}");
      let headers = [json_headers[0], json_headers[1], ("authorization", bearer.as_str())];
      let request = request(Method::POST, &url, &headers, json!({ "scope": [SCOPE] }).to_string());
      #[derive(Deserialize)]
      #[serde(rename_all = "camelCase")]
      struct Token {
        access_token: Option<String>,
        expire_time: Option<String>,
      }
      let body: Token = json_response(WHAT, fetch.fetch(request).await)?;
      let expire_time = required(WHAT, body.expire_time, "expireTime")?;
      let expires_at = OffsetDateTime::parse(&expire_time, &Rfc3339)
        .map_err(|err| OidcError::InvalidResponse { what: WHAT, reason: format!("expireTime: {err}") })?;
      Ok(AccessToken { token: required(WHAT, body.access_token, "accessToken")?, expires_at: expires_at.into() })
    }
  }
}

fn body_text(what: &'static str, response: Result<http::Response<Bytes>, FetchError>) -> Result<String, OidcError> {
  Ok(String::from_utf8_lossy(&body(what, response)?).into_owned())
}

/// The text of the first `<name>` element in `xml`.
fn xml_tag(what: &'static str, xml: &str, name: &str) -> Result<String, OidcError> {
  let open = format!("<{name}>");
  let start = xml.find(&open).map(|index| index + open.len());
  let value = start.and_then(|start| Some(&xml[start..start + xml[start..].find('<')?]));
  required(what, value.filter(|value| !value.is_empty()).map(str::to_string), name)
}

/// How long before it expires a token is replaced. GitHub ID tokens, & so direct GCP WIF tokens, only last 5 minutes.
fn refresh_buffer(credential: &OidcCredential) -> Duration {
  match credential {
    OidcCredential::Gcp { service_account: None, .. } => 4 * MINUTE,
    _ => 5 * MINUTE,
  }
}

/// Mints an access token on first use & reuses it until it's about to expire.
pub struct OidcToken {
  credential: OidcCredential,
  id_tokens: Option<Arc<dyn IdTokenSource>>,
  fetch: Arc<dyn Fetch>,
  current: tokio::sync::Mutex<Option<AccessToken>>,
}

impl OidcToken {
  /// `id_tokens` is `None` when there's nowhere to get an ID token from, so minting always fails.
  pub fn new(credential: OidcCredential, id_tokens: Option<Arc<dyn IdTokenSource>>, fetch: Arc<dyn Fetch>) -> Self {
    Self { credential, id_tokens, fetch, current: tokio::sync::Mutex::new(None) }
  }

  /// The current token, minting a new one when there's none or it's about to expire.
  ///
  /// # Errors
  ///
  /// [`OidcError`] when a token must be minted & that fails.
  pub async fn get(&self) -> Result<String, OidcError> {
    let buffer = refresh_buffer(&self.credential);
    // Held while minting, so concurrent requests wait for the one token rather than each minting their own.
    let mut current = self.current.lock().await;
    if let Some(token) = current.as_ref().filter(|token| token.expires_at > SystemTime::now() + buffer) {
      return Ok(token.token.clone());
    }
    let id_tokens = self.id_tokens.as_ref().ok_or(OidcError::NoIdToken)?;
    let id_token = id_tokens.id_token(&audience_for(&self.credential)).await?;
    let minted = exchange(&self.credential, &id_token, self.fetch.as_ref()).await?;
    if minted.expires_at <= SystemTime::now() + buffer {
      return Err(OidcError::ExpiresTooSoon { provider: self.credential.provider() });
    }
    let token = minted.token.clone();
    *current = Some(minted);
    Ok(token)
  }
}

/// Temporary AWS credentials.
struct AwsCredentials {
  access_key_id: String,
  secret_access_key: String,
  session_token: Option<String>,
}

/// A request to sign with AWS Signature Version 4.
struct SigV4<'a> {
  method: &'a str,
  url: &'a Url,
  headers: &'a [(&'a str, &'a str)],
  body: &'a [u8],
  region: &'a str,
  service: &'a str,
}

/// Signs `request` with AWS Signature Version 4, returning every header to send it with (`host` included), see
/// <https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html>.
fn sign_v4(request: &SigV4<'_>, credentials: &AwsCredentials, now: OffsetDateTime) -> Vec<(String, String)> {
  let amz_date = format!(
    "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
    now.year(),
    u8::from(now.month()),
    now.day(),
    now.hour(),
    now.minute(),
    now.second()
  );
  let date = &amz_date[..8];

  let host = match request.url.port() {
    Some(port) => format!("{}:{port}", request.url.host_str().unwrap_or_default()),
    None => request.url.host_str().unwrap_or_default().to_string(),
  };
  let mut headers: Vec<(String, String)> =
    request.headers.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_string())).collect();
  headers.push(("host".into(), host));
  headers.push(("x-amz-date".into(), amz_date.clone()));
  if let Some(token) = &credentials.session_token {
    headers.push(("x-amz-security-token".into(), token.clone()));
  }
  headers.sort();

  let mut query: Vec<(String, String)> =
    request.url.query_pairs().map(|(key, value)| (uri_encode(&key), uri_encode(&value))).collect();
  query.sort();
  let canonical_query = query.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join("&");
  let path = request.url.path().split('/').map(|segment| uri_encode(&uri_encode(segment))).collect::<Vec<_>>();
  let canonical_path = if path.join("/").is_empty() { "/".to_string() } else { path.join("/") };
  let canonical_headers: String = headers.iter().map(|(name, value)| format!("{name}:{value}\n")).collect();
  let signed_headers = headers.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(";");
  let canonical_request = format!(
    "{}\n{canonical_path}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{}",
    request.method,
    hex::encode(Sha256::digest(request.body))
  );

  let scope = format!("{date}/{}/{}/aws4_request", request.region, request.service);
  let string_to_sign =
    format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", hex::encode(Sha256::digest(canonical_request.as_bytes())));
  let mut key = hmac(format!("AWS4{}", credentials.secret_access_key).as_bytes(), date.as_bytes());
  for part in [request.region, request.service, "aws4_request"] {
    key = hmac(&key, part.as_bytes());
  }
  let signature = hex::encode(hmac(&key, string_to_sign.as_bytes()));

  headers.push((
    "authorization".into(),
    format!(
      "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
      credentials.access_key_id
    ),
  ));
  headers
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
  let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any size");
  mac.update(data);
  mac.finalize().into_bytes().to_vec()
}

/// Percent encodes everything but the unreserved characters, as AWS wants.
fn uri_encode(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  for byte in text.bytes() {
    if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
      out.push(byte as char);
    } else {
      out.push_str(&format!("%{byte:02X}"));
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::Mutex;
  use time::macros::datetime;

  /// Answers every request with the next canned response, recording the requests.
  #[derive(Default)]
  struct Fake {
    responses: Mutex<Vec<(u16, String)>>,
    requests: Mutex<Vec<Request<Bytes>>>,
  }

  impl Fake {
    fn new(responses: &[(u16, &str)]) -> Arc<Self> {
      let responses = responses.iter().rev().map(|(status, body)| (*status, body.to_string())).collect();
      Arc::new(Self { responses: Mutex::new(responses), requests: Mutex::default() })
    }

    fn request(&self, index: usize) -> (String, String, String) {
      let requests = self.requests.lock().unwrap();
      let request = &requests[index];
      let body = String::from_utf8(request.body().to_vec()).unwrap();
      (request.method().to_string(), request.uri().to_string(), body)
    }

    fn header(&self, index: usize, name: &str) -> Option<String> {
      let requests = self.requests.lock().unwrap();
      requests[index].headers().get(name).map(|value| value.to_str().unwrap().to_string())
    }
  }

  impl Fetch for Fake {
    fn fetch(&self, request: Request<Bytes>) -> BoxFuture<'_, Result<http::Response<Bytes>, FetchError>> {
      self.requests.lock().unwrap().push(request);
      let (status, body) = self.responses.lock().unwrap().pop().expect("an unexpected request");
      Box::pin(async move { Ok(http::Response::builder().status(status).body(Bytes::from(body)).unwrap()) })
    }
  }

  struct FixedIdToken(Mutex<Vec<String>>);

  impl IdTokenSource for FixedIdToken {
    fn id_token<'a>(&'a self, audience: &'a str) -> BoxFuture<'a, Result<String, OidcError>> {
      self.0.lock().unwrap().push(audience.to_string());
      Box::pin(async { Ok("id-token".to_string()) })
    }
  }

  fn far_future() -> String {
    "2999-01-01T00:00:00Z".to_string()
  }

  #[tokio::test]
  async fn azure() {
    let fake = Fake::new(&[(200, r#"{"access_token":"az","expires_in":3600}"#)]);
    let cred = OidcCredential::Azure { tenant_id: "t".into(), client_id: "c".into() };
    let token = exchange(&cred, "id", fake.as_ref()).await.unwrap();
    assert_eq!(token.token, "az");
    let (method, url, body) = fake.request(0);
    assert_eq!((method.as_str(), url.as_str()), ("POST", "https://login.microsoftonline.com/t/oauth2/v2.0/token"));
    assert!(body.contains("client_assertion=id") && body.contains("client_id=c"), "{body}");
    assert_eq!(audience_for(&cred), "api://AzureADTokenExchange");
  }

  #[tokio::test]
  async fn jfrog() {
    let fake = Fake::new(&[(200, r#"{"access_token":"jf"}"#)]);
    let cred = OidcCredential::Jfrog {
      url: "https://acme.jfrog.io/".into(),
      provider_name: "gh".into(),
      audience: Some("aud".into()),
      identity_mapping_name: None,
    };
    let token = exchange(&cred, "id", fake.as_ref()).await.unwrap();
    assert_eq!(token.token, "jf");
    assert!(token.expires_at > SystemTime::now() + 23 * 60 * MINUTE);
    let (_, url, body) = fake.request(0);
    assert_eq!(url, "https://acme.jfrog.io/access/api/v1/oidc/token");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["provider_name"], "gh");
    assert_eq!(body["audience"], "aud");
    assert!(body.get("identity_mapping_name").is_none());
  }

  #[tokio::test]
  async fn aws() {
    let sts = "<AssumeRoleWithWebIdentityResponse><Credentials><AccessKeyId>AKID</AccessKeyId>\
               <SecretAccessKey>SECRET</SecretAccessKey><SessionToken>SESSION</SessionToken>\
               </Credentials></AssumeRoleWithWebIdentityResponse>";
    let fake = Fake::new(&[(200, sts), (200, r#"{"authorizationToken":"ca","expiration":32503680000}"#)]);
    let cred = OidcCredential::Aws {
      region: "us-east-1".into(),
      account_id: "123456789012".into(),
      role_name: "role".into(),
      domain: "dom".into(),
      domain_owner: "123456789012".into(),
      audience: None,
    };
    let token = exchange(&cred, "id", fake.as_ref()).await.unwrap();
    assert_eq!(token.token, "ca");
    let (_, url, body) = fake.request(0);
    assert_eq!(url, "https://sts.amazonaws.com/");
    assert!(body.contains("RoleArn=arn%3Aaws%3Aiam%3A%3A123456789012%3Arole%2Frole"), "{body}");
    let (method, url, _) = fake.request(1);
    assert_eq!(method, "POST");
    assert_eq!(
      url,
      "https://codeartifact.us-east-1.amazonaws.com/v1/authorization-token?domain=dom&domain-owner=123456789012"
    );
    let authorization = fake.header(1, "authorization").unwrap();
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKID/"), "{authorization}");
    assert!(authorization.contains("/us-east-1/codeartifact/aws4_request"), "{authorization}");
    assert_eq!(fake.header(1, "x-amz-security-token").as_deref(), Some("SESSION"));
  }

  #[tokio::test]
  async fn cloudsmith() {
    let fake = Fake::new(&[(200, r#"{"token":"cs"}"#)]);
    let cred = OidcCredential::Cloudsmith {
      namespace: "ns".into(),
      service_slug: "svc".into(),
      audience: "aud".into(),
      api_host: None,
    };
    assert_eq!(exchange(&cred, "id", fake.as_ref()).await.unwrap().token, "cs");
    assert_eq!(fake.request(0).1, "https://api.cloudsmith.io/openid/ns/");
  }

  #[tokio::test]
  async fn gcp_with_and_without_impersonation() {
    let provider = "projects/1/locations/global/workloadIdentityPools/p/providers/x";
    let direct =
      OidcCredential::Gcp { workload_identity_provider: provider.into(), service_account: None, audience: None };
    let fake = Fake::new(&[(200, r#"{"access_token":"fed","expires_in":3600}"#)]);
    assert_eq!(exchange(&direct, "id", fake.as_ref()).await.unwrap().token, "fed");
    let body: serde_json::Value = serde_json::from_str(&fake.request(0).2).unwrap();
    assert_eq!(body["audience"], format!("//iam.googleapis.com/{provider}"));

    let impersonated = OidcCredential::Gcp {
      workload_identity_provider: provider.into(),
      service_account: Some("sa@x".into()),
      audience: None,
    };
    let iam = format!(r#"{{"accessToken":"sa","expireTime":"{}"}}"#, far_future());
    let fake = Fake::new(&[(200, r#"{"access_token":"fed"}"#), (200, &iam)]);
    assert_eq!(exchange(&impersonated, "id", fake.as_ref()).await.unwrap().token, "sa");
    assert_eq!(fake.header(1, "authorization").as_deref(), Some("Bearer fed"));
    assert!(fake.request(1).1.ends_with("/serviceAccounts/sa@x:generateAccessToken"));
  }

  #[tokio::test]
  async fn failures_say_who_failed_without_the_token() {
    let fake = Fake::new(&[(401, "nope")]);
    let cred = OidcCredential::Azure { tenant_id: "t".into(), client_id: "c".into() };
    let err = exchange(&cred, "secret-id-token", fake.as_ref()).await.unwrap_err();
    assert_eq!(err.to_string(), "Azure AD returned status 401: nope");

    let fake = Fake::new(&[(200, "{}")]);
    let err = exchange(&cred, "id", fake.as_ref()).await.unwrap_err();
    assert_eq!(err.to_string(), "Azure AD returned an invalid response: access_token is missing");
  }

  #[tokio::test]
  async fn tokens_are_reused_until_they_are_about_to_expire() {
    let fake = Fake::new(&[
      (200, r#"{"access_token":"one","expires_in":3600}"#),
      (200, r#"{"access_token":"short","expires_in":60}"#),
    ]);
    let ids = Arc::new(FixedIdToken(Mutex::default()));
    let cred = OidcCredential::Azure { tenant_id: "t".into(), client_id: "c".into() };
    let token = OidcToken::new(cred.clone(), Some(ids.clone()), fake.clone());
    assert_eq!(token.get().await.unwrap(), "one");
    assert_eq!(token.get().await.unwrap(), "one");
    assert_eq!(*ids.0.lock().unwrap(), vec!["api://AzureADTokenExchange"]);

    let token = OidcToken::new(cred.clone(), Some(ids), fake);
    assert!(matches!(token.get().await.unwrap_err(), OidcError::ExpiresTooSoon { provider: "azure" }));

    let without = OidcToken::new(cred, None, Fake::new(&[]));
    assert!(matches!(without.get().await.unwrap_err(), OidcError::NoIdToken));
  }

  #[tokio::test]
  async fn github_actions_id_tokens() {
    let fake = Fake::new(&[(200, r#"{"value":"jwt"}"#)]);
    let source = GithubActions::new(
      GithubIdToken { request_url: "https://gh.example/token?api=1".into(), request_token: "rt".into() },
      fake.clone(),
    );
    assert_eq!(source.id_token("aud ience").await.unwrap(), "jwt");
    assert_eq!(fake.request(0).1, "https://gh.example/token?api=1&audience=aud+ience");
    assert_eq!(fake.header(0, "authorization").as_deref(), Some("Bearer rt"));
  }

  /// The `get-vanilla` & `get-vanilla-query-order-key-case` cases of AWS's SigV4 test suite.
  #[test]
  fn sigv4_matches_the_aws_test_suite() {
    let credentials = AwsCredentials {
      access_key_id: "AKIDEXAMPLE".into(),
      secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
      session_token: None,
    };
    let now = datetime!(2015-08-30 12:36:00 UTC);
    let sign = |url: &str| {
      let url = Url::parse(url).unwrap();
      let headers = sign_v4(
        &SigV4 { method: "GET", url: &url, headers: &[], body: b"", region: "us-east-1", service: "service" },
        &credentials,
        now,
      );
      headers.into_iter().find(|(name, _)| name == "authorization").unwrap().1
    };
    assert_eq!(
      sign("https://example.amazonaws.com/"),
      "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
       SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );
    assert_eq!(
      sign("https://example.amazonaws.com/?Param2=value2&Param1=value1"),
      "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
       SignedHeaders=host;x-amz-date, Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
    );
  }
}
