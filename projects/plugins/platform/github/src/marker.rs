//! Encodes the values doup round-trips through a pull request, ie: its version & fingerprint, in its body.
//!
//! Each value is kept in a hidden HTML comment, eg: `<!-- doup:version=1.2.3 -->`, so it survives a maintainer
//! editing the PR's title.

const PREFIX: &str = "<!--";
const SUFFIX: &str = "-->";

/// The key of the version marker, see `pull-request.version` in the WIT.
pub const VERSION: &str = "version";

/// The key of the fingerprint marker, see `pull-request.fingerprint` in the WIT.
pub const FINGERPRINT: &str = "fingerprint";

/// Whether `value` can be stored in a marker: non-empty, without whitespace or anything that ends the comment.
pub fn is_valid(value: &str) -> bool {
  !value.is_empty() && !value.chars().any(char::is_whitespace) && !value.contains(SUFFIX)
}

/// The marker to embed in a pull request body for `key`'s `value`.
pub fn marker(key: &str, value: &str) -> String {
  format!("{PREFIX} doup:{key}={value} {SUFFIX}")
}

/// The value of the first `key` marker in `body`, or an empty string if there isn't one or it's invalid.
///
/// Only the first marker counts, so marker-like text further down the body (eg: quoted release notes) can never
/// stand in for a missing or invalid one.
///
/// An empty version never equals a real one, so a closed PR without a marker never stops a new PR being created,
/// while an open one is still updated. Likewise an empty fingerprint never equals the host's.
pub fn parse(body: Option<&str>, key: &str) -> String {
  let mut rest = body.unwrap_or_default();
  while let Some(start) = rest.find(PREFIX) {
    rest = &rest[start + PREFIX.len()..];
    let Some(end) = rest.find(SUFFIX) else { break };
    let comment = rest[..end].trim();
    rest = &rest[end + SUFFIX.len()..];

    if let Some(value) =
      comment.strip_prefix("doup:").and_then(|c| c.strip_prefix(key)).and_then(|c| c.strip_prefix('='))
    {
      let value = value.trim();
      return if is_valid(value) { value.to_string() } else { String::new() };
    }
  }
  String::new()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_marker_round_trips() {
    assert_eq!(parse(Some(&marker(VERSION, "1.2.3")), VERSION), "1.2.3");
    assert_eq!(parse(Some(&marker(FINGERPRINT, "host=1,platform=ab")), FINGERPRINT), "host=1,platform=ab");
  }

  #[test]
  fn markers_are_told_apart_by_key() {
    let body = format!("{}\n{}", marker(VERSION, "1.2.3"), marker(FINGERPRINT, "host=1"));
    assert_eq!(parse(Some(&body), VERSION), "1.2.3");
    assert_eq!(parse(Some(&body), FINGERPRINT), "host=1");
    assert_eq!(parse(Some(&marker(VERSION, "1.2.3")), FINGERPRINT), "");
    assert_eq!(parse(Some("<!-- doup:versions=1.2.3 -->"), VERSION), "");
  }

  #[test]
  fn the_marker_is_found_amongst_other_content() {
    let body = "Bumps foo.\n\n<!-- some other comment -->\n<!--doup:version=2.0.0-rc.1-->\n<!-- doup:version=9.9.9 -->";
    assert_eq!(parse(Some(body), VERSION), "2.0.0-rc.1");
  }

  #[test]
  fn only_the_first_marker_counts() {
    let body = "<!-- doup:fingerprint= -->\n\n<!-- doup:fingerprint=spoofed -->";
    assert_eq!(parse(Some(body), FINGERPRINT), "");
  }

  #[test]
  fn no_valid_marker_is_an_empty_value() {
    for body in [
      None,
      Some(""),
      Some("Bumps foo to 1.2.3"),
      Some("<!-- doup:version= -->"),
      Some("<!-- doup:version=1 2 -->"),
      Some("<!-- doup:version=1.2.3"),
    ] {
      assert_eq!(parse(body, VERSION), "", "{body:?}");
    }
  }

  #[test]
  fn only_valid_values_can_be_stored() {
    assert!(is_valid("1.2.3"));
    for value in ["", "1 2", "1\n2", "1-->2"] {
      assert!(!is_valid(value), "{value:?}");
    }
  }
}
