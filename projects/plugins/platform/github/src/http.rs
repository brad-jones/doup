//! The HTTP plumbing shared by the plugin's exports.

use crate::error::GithubError;
use crate::{config, rest};
use serde::Deserialize;
use serde_json::Value;
use wasi_fetch::{Client, RequestBuilder};

const USER_AGENT: &str = concat!("doup/", env!("CARGO_PKG_VERSION"));

/// See <https://docs.github.com/en/rest/about-the-rest-api/api-versions>.
const API_VERSION: &str = "2022-11-28";

#[derive(Deserialize)]
struct GraphqlResponse {
  data: Option<Value>,
  #[serde(default)]
  errors: Vec<GraphqlError>,
}

/// One of the `errors` of a GraphQL response.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GraphqlError {
  pub message: String,
  /// GitHub's category of the error, eg: `NOT_FOUND`.
  #[serde(default, rename = "type")]
  pub kind: Option<String>,
  /// Where in the response the error happened, eg: `["repository", "defaultBranchRef", "b0"]`.
  #[serde(default)]
  pub path: Vec<Value>,
}

/// The HTTP methods used against the REST API.
pub enum Method {
  Post,
  Patch,
}

/// Sends `request` (a `{ query, variables }` object) to the configured GraphQL endpoint and returns its `data`.
///
/// An unsuccessful status or any GraphQL `errors` are an error. The token is never included in an error.
pub async fn graphql(request: &Value) -> Result<Value, GithubError> {
  graphql_with(request, |_| false).await.map(|(data, _)| data)
}

/// Like [`graphql`], but the `errors` that `tolerate` accepts (eg: one aliased field not being found) are
/// returned alongside the `data`, rather than failing the request. Any other error still fails it.
pub async fn graphql_with(
  request: &Value,
  tolerate: impl Fn(&GraphqlError) -> bool,
) -> Result<(Value, Vec<GraphqlError>), GithubError> {
  let url = config::get()?.graphql_url();
  let (status, body) = send(Client::new().post(&url), &url, "application/json", request).await?;
  if !(200..300).contains(&status) {
    return Err(GithubError::Status { url, status, message: None });
  }
  parse_response(&body, tolerate).map_err(|err| GithubError::GraphqlResponse { url, source: Box::new(err) })
}

/// Sends `request` as JSON to the REST endpoint `path` (eg: `/repos/acme/foo/pulls`) and returns the response JSON.
///
/// An unsuccessful status is an error, described by GitHub's own error message. The token is never included in an error.
pub async fn rest(method: Method, path: &str, request: &Value) -> Result<Value, GithubError> {
  let url = config::get()?.rest_url(path);
  let builder = match method {
    Method::Post => Client::new().post(&url),
    Method::Patch => Client::new().patch(&url),
  };
  let builder = builder.header("X-GitHub-Api-Version", API_VERSION);
  let (status, body) = send(builder, &url, "application/vnd.github+json", request).await?;
  if !(200..300).contains(&status) {
    return Err(GithubError::Status { url, status, message: Some(rest::error_message(&body)) });
  }
  serde_json::from_str(&body).map_err(|source| GithubError::InvalidJson { url, source })
}

/// Sends `request` as JSON with the common headers, returning the status & body text.
async fn send(builder: RequestBuilder, url: &str, accept: &str, request: &Value) -> Result<(u16, String), GithubError> {
  let config = config::get()?;
  let response = builder
    .header("User-Agent", USER_AGENT)
    .header("Accept", accept)
    .header("Authorization", format!("Bearer {}", config.github_token))
    .json(request)
    .send()
    .await
    .map_err(|source| GithubError::Request { url: url.to_string(), source })?;
  let status = response.status().as_u16();
  let body =
    response.into_body().text().await.map_err(|source| GithubError::ReadBody { url: url.to_string(), source })?;
  Ok((status, body))
}

fn parse_response(
  body: &str,
  tolerate: impl Fn(&GraphqlError) -> bool,
) -> Result<(Value, Vec<GraphqlError>), GithubError> {
  let response: GraphqlResponse = serde_json::from_str(body).map_err(GithubError::InvalidGraphql)?;
  let (tolerated, fatal): (Vec<_>, Vec<_>) = response.errors.into_iter().partition(|err| tolerate(err));
  if !fatal.is_empty() {
    return Err(GithubError::Graphql(fatal.into_iter().map(|e| e.message).collect()));
  }
  Ok((response.data.ok_or(GithubError::NoData)?, tolerated))
}

#[cfg(test)]
mod tests {
  use super::parse_response;
  use serde_json::json;

  fn strict(body: &str) -> Result<serde_json::Value, crate::error::GithubError> {
    parse_response(body, |_| false).map(|(data, _)| data)
  }

  #[test]
  fn data_is_returned() {
    assert_eq!(strict(r#"{"data":{"a":1}}"#).unwrap(), json!({"a": 1}));
  }

  #[test]
  fn errors_are_joined() {
    let err = strict(r#"{"data":null,"errors":[{"message":"one"},{"message":"two"}]}"#).err().unwrap();
    assert_eq!(err.to_string(), "one; two");
  }

  #[test]
  fn missing_data_or_garbage_is_an_error() {
    assert!(strict("{}").is_err());
    assert!(strict("<html>").is_err());
  }

  #[test]
  fn tolerated_errors_are_returned_with_the_data() {
    let body = r#"{"data":{"a":null},"errors":[{"type":"NOT_FOUND","path":["a"],"message":"gone"}]}"#;
    let (data, errors) = parse_response(body, |err| err.kind.as_deref() == Some("NOT_FOUND")).unwrap();
    assert_eq!(data, json!({"a": null}));
    assert_eq!((errors[0].message.as_str(), &errors[0].path), ("gone", &vec![json!("a")]));

    let body = r#"{"data":{"a":null},"errors":[{"type":"NOT_FOUND","message":"gone"},{"message":"bad"}]}"#;
    let err = parse_response(body, |err| err.kind.as_deref() == Some("NOT_FOUND")).err().unwrap();
    assert_eq!(err.to_string(), "bad");
  }
}
