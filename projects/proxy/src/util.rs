//! Small helpers shared by the client modules.

use std::time::SystemTime;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// `bytes` random bytes as lower case hex, from the OS's CSPRNG.
pub(crate) fn random_hex(bytes: usize) -> String {
  let mut buf = vec![0u8; bytes];
  // The OS's CSPRNG failing leaves nothing sensible to fall back to.
  getrandom::fill(&mut buf).expect("the OS's random number generator failed");
  hex::encode(buf)
}

/// `time` as RFC 3339, eg: `2025-01-02T03:04:05.678Z`.
pub(crate) fn rfc3339(time: SystemTime) -> String {
  OffsetDateTime::from(time).format(&Rfc3339).unwrap_or_default()
}

/// Whether `haystack` contains `needle`.
pub(crate) fn contains(haystack: &[u8], needle: &[u8]) -> bool {
  !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

/// `haystack` with every `from` replaced by `to`.
pub(crate) fn replace_all(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
  if from.is_empty() || !contains(haystack, from) {
    return haystack.to_vec();
  }
  let mut out = Vec::with_capacity(haystack.len());
  let mut rest = haystack;
  while let Some(index) = rest.windows(from.len()).position(|window| window == from) {
    out.extend_from_slice(&rest[..index]);
    out.extend_from_slice(to);
    rest = &rest[index + from.len()..];
  }
  out.extend_from_slice(rest);
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn replaces_every_occurrence() {
    assert_eq!(replace_all(b"a-b-a", b"a", b"xy"), b"xy-b-xy");
    assert_eq!(replace_all(b"aaa", b"aa", b"b"), b"ba");
    assert_eq!(replace_all(b"abc", b"", b"x"), b"abc");
    assert!(contains(b"hello", b"ell"));
    assert!(!contains(b"hello", b""));
  }

  #[test]
  fn random_hex_is_random() {
    let (a, b) = (random_hex(20), random_hex(20));
    assert_eq!(a.len(), 40);
    assert_ne!(a, b);
  }
}
