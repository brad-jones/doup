//! Swaps placeholders for secrets in the headers of a request, & secrets back for placeholders in a response.
//!
//! A placeholder is found as is, or within a base64 (or base64url) encoded part of a header value, eg: the
//! credentials of `Authorization: Basic dXNlcjpkb3VwXy4uLg==`, which are rewritten with the secret in its place.

use crate::rules::{Destination, Rule};
use crate::util::{contains, replace_all};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use http::{HeaderMap, HeaderValue};

/// A secret, as far as finding its placeholder & where it may be sent goes.
pub trait Placeholder {
  fn name(&self) -> &str;
  fn placeholder(&self) -> &str;
  fn hosts(&self) -> &[Rule];
}

/// The secrets whose placeholder is in any of `headers`, as indices into `secrets`.
pub fn used<S: Placeholder>(headers: &HeaderMap, secrets: &[S]) -> Vec<usize> {
  if secrets.is_empty() {
    return Vec::new();
  }
  let values: Vec<(&[u8], Vec<Encoded>)> =
    headers.values().map(|value| (value.as_bytes(), encoded_runs(value.as_bytes()))).collect();
  (0..secrets.len())
    .filter(|&index| {
      let placeholder = secrets[index].placeholder().as_bytes();
      values.iter().any(|(value, runs)| has_placeholder(value, runs, placeholder))
    })
    .collect()
}

/// The first of `used` (see [`used()`]) that may not be sent to `dest`, as the reason to deny the request.
pub fn check_hosts<S: Placeholder>(secrets: &[S], used: &[usize], dest: &Destination<'_>) -> Option<String> {
  used.iter().map(|&index| &secrets[index]).find(|secret| !secret.hosts().iter().any(|rule| rule.matches(dest))).map(
    |secret| {
      let host = if dest.host.contains(':') { format!("[{}]", dest.host) } else { dest.host.to_string() };
      format!("secret {} may not be sent to {host}:{}", secret.name(), dest.port)
    },
  )
}

/// Why a secret could not be put in a header.
#[derive(Debug, thiserror::Error)]
#[error("the value of a secret can't be used in the '{header}' header, it holds characters a header can't")]
pub struct InvalidHeader {
  header: String,
}

/// Replaces every placeholder in `headers` with its secret, `replacements` being `(placeholder, secret)` pairs.
///
/// # Errors
///
/// [`InvalidHeader`] when a secret would make a header invalid, eg: it holds a newline.
pub fn inject(headers: &mut HeaderMap, replacements: &[(&str, &str)]) -> Result<(), InvalidHeader> {
  if replacements.is_empty() {
    return Ok(());
  }
  for (name, value) in headers.iter_mut() {
    let bytes = value.as_bytes();
    let runs = encoded_runs(bytes);
    let found: Vec<&(&str, &str)> =
      replacements.iter().filter(|(placeholder, _)| has_placeholder(bytes, &runs, placeholder.as_bytes())).collect();
    if found.is_empty() {
      continue;
    }

    let mut rewritten = Vec::with_capacity(bytes.len());
    let mut last = 0;
    for run in &runs {
      if !found.iter().any(|(placeholder, _)| contains(&run.decoded, placeholder.as_bytes())) {
        continue;
      }
      let mut decoded = run.decoded.clone();
      for (placeholder, secret) in &found {
        decoded = replace_all(&decoded, placeholder.as_bytes(), secret.as_bytes());
      }
      rewritten.extend_from_slice(&bytes[last..run.start]);
      rewritten.extend_from_slice(run.encode(&decoded).as_bytes());
      last = run.end;
    }
    rewritten.extend_from_slice(&bytes[last..]);
    for (placeholder, secret) in &found {
      rewritten = replace_all(&rewritten, placeholder.as_bytes(), secret.as_bytes());
    }

    *value = HeaderValue::from_bytes(&rewritten).map_err(|_| InvalidHeader { header: name.to_string() })?;
    value.set_sensitive(true);
  }
  Ok(())
}

/// Replaces real secret values in response headers with their placeholders, eg: when a server echoes a token back, so
/// the plugin never sees it. `reals` are `(secret, placeholder)` pairs.
pub fn scrub(headers: &mut HeaderMap, reals: &[(String, String)]) {
  // Very short values would mangle unrelated headers & can't meaningfully leak anyway.
  let reals: Vec<_> = reals.iter().filter(|(real, _)| real.len() >= 4).collect();
  if reals.is_empty() {
    return;
  }
  for value in headers.values_mut() {
    let mut bytes = value.as_bytes().to_vec();
    for (real, placeholder) in &reals {
      bytes = replace_all(&bytes, real.as_bytes(), placeholder.as_bytes());
    }
    if bytes != value.as_bytes()
      && let Ok(scrubbed) = HeaderValue::from_bytes(&bytes)
    {
      *value = scrubbed;
    }
  }
}

/// A run of base64/base64url characters in a header value, that decodes & re-encodes to itself.
struct Encoded {
  start: usize,
  end: usize,
  url: bool,
  padded: bool,
  decoded: Vec<u8>,
}

impl Encoded {
  fn encode(&self, decoded: &[u8]) -> String {
    let mut body = if self.url { URL_SAFE_NO_PAD.encode(decoded) } else { STANDARD_NO_PAD.encode(decoded) };
    if self.padded {
      body.push_str(&"=".repeat((4 - body.len() % 4) % 4));
    }
    body
  }
}

fn is_base64(byte: u8) -> bool {
  byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-')
}

/// Every run of 8 or more base64 characters (plus up to 2 `=`) in `value` that's really base64, rather than a word.
fn encoded_runs(value: &[u8]) -> Vec<Encoded> {
  let mut runs = Vec::new();
  let mut i = 0;
  while i < value.len() {
    if !is_base64(value[i]) {
      i += 1;
      continue;
    }
    let start = i;
    while i < value.len() && is_base64(value[i]) {
      i += 1;
    }
    let body_end = i;
    if body_end - start < 8 {
      continue;
    }
    while i < value.len() && value[i] == b'=' && i - body_end < 2 {
      i += 1;
    }
    let body = &value[start..body_end];
    let url = body.iter().any(|b| matches!(b, b'-' | b'_'));
    if url && body.iter().any(|b| matches!(b, b'+' | b'/')) {
      continue;
    }
    let engine = if url { &URL_SAFE_NO_PAD } else { &STANDARD_NO_PAD };
    // Only treat it as base64 when it round-trips, otherwise it is just a word.
    let Ok(decoded) = engine.decode(body) else { continue };
    if engine.encode(&decoded).as_bytes() != body {
      continue;
    }
    // Padded base64 is always a multiple of 4 long, so one that is (padding or not) is taken to be padded.
    runs.push(Encoded { start, end: i, url, padded: (i - start) % 4 == 0, decoded });
  }
  runs
}

fn has_placeholder(value: &[u8], runs: &[Encoded], placeholder: &[u8]) -> bool {
  contains(value, placeholder) || runs.iter().any(|run| contains(&run.decoded, placeholder))
}

#[cfg(test)]
mod tests {
  use super::*;
  use base64::engine::general_purpose::STANDARD;
  use http::header::AUTHORIZATION;

  const PLACEHOLDER: &str = "doup_0123456789abcdef0123456789abcdef01234567";

  struct Secret {
    name: &'static str,
    placeholder: &'static str,
    hosts: Vec<Rule>,
  }

  impl Placeholder for Secret {
    fn name(&self) -> &str {
      self.name
    }
    fn placeholder(&self) -> &str {
      self.placeholder
    }
    fn hosts(&self) -> &[Rule] {
      &self.hosts
    }
  }

  fn secrets() -> Vec<Secret> {
    vec![Secret { name: "token", placeholder: PLACEHOLDER, hosts: vec![Rule::parse("api.github.com").unwrap()] }]
  }

  fn headers(pairs: &[(&'static str, String)]) -> HeaderMap {
    pairs.iter().map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap())).collect()
  }

  fn dest(host: &str) -> Destination<'_> {
    Destination { host, port: 443, ip: None }
  }

  #[test]
  fn replaces_plain_placeholders() {
    let mut map = headers(&[("authorization", format!("Bearer {PLACEHOLDER}")), ("x-other", "keep".into())]);
    assert_eq!(used(&map, &secrets()), vec![0]);
    inject(&mut map, &[(PLACEHOLDER, "ghp_real")]).unwrap();
    assert_eq!(map[AUTHORIZATION], "Bearer ghp_real");
    assert!(map[AUTHORIZATION].is_sensitive());
    assert_eq!(map["x-other"], "keep");
  }

  #[test]
  fn replaces_placeholders_within_base64() {
    let encoded = STANDARD.encode(format!("x-access-token:{PLACEHOLDER}"));
    let mut map = headers(&[("authorization", format!("Basic {encoded}"))]);
    assert_eq!(used(&map, &secrets()), vec![0]);
    inject(&mut map, &[(PLACEHOLDER, "s3cr3t!")]).unwrap();
    let expected = STANDARD.encode("x-access-token:s3cr3t!");
    assert!(expected.ends_with('='), "the test needs padding: {expected}");
    assert_eq!(map[AUTHORIZATION].to_str().unwrap(), format!("Basic {expected}"));

    let url = URL_SAFE_NO_PAD.encode(format!("??>>{PLACEHOLDER}"));
    assert!(url.contains(['-', '_']), "the test needs a base64url only character: {url}");
    let mut map = headers(&[("x-token", url)]);
    inject(&mut map, &[(PLACEHOLDER, "s3cr3t")]).unwrap();
    assert_eq!(map["x-token"].to_str().unwrap(), URL_SAFE_NO_PAD.encode("??>>s3cr3t"));
  }

  #[test]
  fn words_are_not_mistaken_for_base64() {
    let mut map = headers(&[("user-agent", "Mozilla/5.0 something-else".into())]);
    inject(&mut map, &[(PLACEHOLDER, "x")]).unwrap();
    assert_eq!(map["user-agent"], "Mozilla/5.0 something-else");
    assert!(used(&map, &secrets()).is_empty());
  }

  #[test]
  fn secrets_may_only_go_to_their_hosts() {
    let map = headers(&[("authorization", format!("Bearer {PLACEHOLDER}"))]);
    let secrets = secrets();
    let used = used(&map, &secrets);
    assert_eq!(check_hosts(&secrets, &used, &dest("api.github.com")), None);
    assert_eq!(
      check_hosts(&secrets, &used, &dest("evil.com")).unwrap(),
      "secret token may not be sent to evil.com:443"
    );
  }

  #[test]
  fn secrets_that_would_break_a_header_are_an_error() {
    let mut map = headers(&[("authorization", format!("Bearer {PLACEHOLDER}"))]);
    let err = inject(&mut map, &[(PLACEHOLDER, "a\nb")]).unwrap_err();
    assert!(!err.to_string().contains("a\nb"));
  }

  #[test]
  fn scrubs_echoed_secrets() {
    let mut map = headers(&[("x-echo", "token=ghp_real".into()), ("x-short", "abc".into())]);
    scrub(&mut map, &[("ghp_real".into(), PLACEHOLDER.into()), ("abc".into(), "nope".into())]);
    assert_eq!(map["x-echo"].to_str().unwrap(), format!("token={PLACEHOLDER}"));
    assert_eq!(map["x-short"], "abc");
  }
}
