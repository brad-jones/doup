//! The entries of an allow or deny list, & of the `hosts` of a secret.
//!
//! A rule is one of:
//!
//! - `example.com`: exactly that host.
//! - `*.example.com`: any subdomain of example.com, but not example.com itself.
//! - `1.2.3.4`, `::1`: exactly that IP address.
//! - `10.0.0.0/8`, `fd00::/8`: any IP address in that range.
//!
//! A host or a single IP address may also be limited to one port, eg: `example.com:8443`, `1.2.3.4:80` or
//! `[::1]:8080`.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

/// One entry of an allow/deny list, see the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
  source: String,
  kind: RuleKind,
  port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RuleKind {
  Host { host: String, wildcard: bool },
  Cidr(Cidr),
}

/// A range of IP addresses, its address already masked to its prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cidr {
  addr: IpAddr,
  len: u8,
}

/// Why a rule could not be parsed. Holds the rule as written, which is never a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{rule}: {reason}")]
pub struct RuleError {
  rule: String,
  reason: &'static str,
}

/// Where a request is going: the host it was addressed to & once resolved, the IP address it is sent to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Destination<'a> {
  pub host: &'a str,
  pub port: u16,
  pub ip: Option<IpAddr>,
}

impl Rule {
  /// Parses an entry of an allow/deny list.
  ///
  /// # Errors
  ///
  /// [`RuleError`] when it is none of the forms in the [module docs](self).
  pub fn parse(entry: &str) -> Result<Self, RuleError> {
    let error = |reason| RuleError { rule: entry.to_string(), reason };
    let text = entry.trim().to_ascii_lowercase();
    if text.is_empty() {
      return Err(error("must not be empty"));
    }

    if let Some(rest) = text.strip_prefix('[') {
      let (ip, after) = rest.split_once(']').ok_or_else(|| error("is missing its closing `]`"))?;
      let ip: IpAddr = ip.parse().ok().filter(IpAddr::is_ipv6).ok_or_else(|| error("is not an IPv6 address"))?;
      let port = match after {
        "" => None,
        _ => Some(after.strip_prefix(':').and_then(parse_port).ok_or_else(|| error("does not have a valid port"))?),
      };
      return Ok(Self { source: entry.to_string(), kind: RuleKind::Cidr(Cidr::single(ip)), port });
    }

    if let Some((ip, len)) = text.split_once('/') {
      let ip: IpAddr = ip.parse().map_err(|_| error("is not a CIDR range, the address is not an IP address"))?;
      let max = if ip.is_ipv4() { 32 } else { 128 };
      let len = Some(len)
        .filter(|len| !len.is_empty() && len.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|len| len.parse().ok())
        .filter(|len| *len <= max)
        .ok_or_else(|| error("is not a CIDR range, the prefix length is invalid"))?;
      return Ok(Self { source: entry.to_string(), kind: RuleKind::Cidr(Cidr::new(ip, len)), port: None });
    }

    if let Ok(ip) = text.parse::<IpAddr>() {
      return Ok(Self { source: entry.to_string(), kind: RuleKind::Cidr(Cidr::single(ip)), port: None });
    }

    let (host, port) = match text.rsplit_once(':') {
      Some((host, port)) => (host, Some(parse_port(port).ok_or_else(|| error("does not have a valid port"))?)),
      None => (text.as_str(), None),
    };
    if let Ok(ip) = host.parse::<IpAddr>() {
      if ip.is_ipv6() {
        return Err(error("an IPv6 address with a port must be written as `[address]:port`"));
      }
      return Ok(Self { source: entry.to_string(), kind: RuleKind::Cidr(Cidr::single(ip)), port });
    }
    let (host, wildcard) = match host.strip_prefix("*.") {
      Some(host) => (host, true),
      None => (host.strip_suffix('.').unwrap_or(host), false),
    };
    if !is_host(host) {
      return Err(error("is not a host, IP address or CIDR range"));
    }
    Ok(Self { source: entry.to_string(), kind: RuleKind::Host { host: host.to_string(), wildcard }, port })
  }

  /// The rule as written.
  pub fn source(&self) -> &str {
    &self.source
  }

  /// Whether it is a host rule with a wildcard, eg: `*.example.com`.
  pub fn is_wildcard(&self) -> bool {
    matches!(self.kind, RuleKind::Host { wildcard: true, .. })
  }

  /// Whether it is a host rule, rather than an IP address or CIDR range.
  pub fn is_host(&self) -> bool {
    matches!(self.kind, RuleKind::Host { .. })
  }

  /// Whether the rule matches `dest`. A host rule matches the host the request was addressed to, a CIDR rule matches
  /// the IP address it is sent to (or the host when it was addressed to an IP address).
  pub fn matches(&self, dest: &Destination<'_>) -> bool {
    if self.port.is_some_and(|port| port != dest.port) {
      return false;
    }
    let host = normalize_host(dest.host);
    match &self.kind {
      RuleKind::Host { host: rule, wildcard: true } => {
        host.strip_suffix(rule.as_str()).is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.'))
      }
      RuleKind::Host { host: rule, wildcard: false } => host == *rule,
      RuleKind::Cidr(cidr) => {
        host.parse::<IpAddr>().is_ok_and(|ip| cidr.contains(ip)) || dest.ip.is_some_and(|ip| cidr.contains(ip))
      }
    }
  }
}

impl FromStr for Rule {
  type Err = RuleError;

  fn from_str(entry: &str) -> Result<Self, Self::Err> {
    Self::parse(entry)
  }
}

impl fmt::Display for Rule {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.source)
  }
}

/// Parses every entry.
///
/// # Errors
///
/// The [`RuleError`] of the first invalid entry.
pub fn parse_rules<S: AsRef<str>>(entries: &[S]) -> Result<Vec<Rule>, RuleError> {
  entries.iter().map(|entry| Rule::parse(entry.as_ref())).collect()
}

impl Cidr {
  fn new(addr: IpAddr, len: u8) -> Self {
    // An IPv4-mapped range (`::ffff:a.b.c.d/96+`) is the IPv4 range it maps, as addresses are compared unwrapped.
    match (addr, normalize_ip(addr)) {
      (IpAddr::V6(_), IpAddr::V4(v4)) if len >= 96 => Self { addr: mask(IpAddr::V4(v4), len - 96), len: len - 96 },
      _ => Self { addr: mask(addr, len), len },
    }
  }

  fn single(addr: IpAddr) -> Self {
    let addr = normalize_ip(addr);
    Self { addr, len: if addr.is_ipv4() { 32 } else { 128 } }
  }

  fn contains(&self, ip: IpAddr) -> bool {
    let ip = normalize_ip(ip);
    ip.is_ipv4() == self.addr.is_ipv4() && mask(ip, self.len) == self.addr
  }
}

/// `ip` with every bit after the first `len` cleared.
fn mask(ip: IpAddr, len: u8) -> IpAddr {
  match ip {
    IpAddr::V4(v4) => {
      let bits = u32::from(v4);
      let mask = if len == 0 { 0 } else { u32::MAX << (32 - u32::from(len)) };
      IpAddr::V4((bits & mask).into())
    }
    IpAddr::V6(v6) => {
      let bits = u128::from(v6);
      let mask = if len == 0 { 0 } else { u128::MAX << (128 - u32::from(len)) };
      IpAddr::V6((bits & mask).into())
    }
  }
}

fn parse_port(text: &str) -> Option<u16> {
  if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }
  text.parse().ok().filter(|port| *port != 0)
}

/// Whether `host` is a dot separated list of labels of `[a-z0-9_-]`, none starting or ending with `-`.
fn is_host(host: &str) -> bool {
  !host.is_empty()
    && host.split('.').all(|label| {
      (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    })
}

/// Lower cases `host` & drops IPv6 brackets & a trailing dot.
pub fn normalize_host(host: &str) -> String {
  let host = host.trim_start_matches('[').trim_end_matches(']');
  host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase()
}

/// Unwraps an IPv4-mapped IPv6 address, eg: `::ffff:10.0.0.1` to `10.0.0.1`.
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
  ip.to_canonical()
}

/// Ranges that are not on the internet: loopback, private, link-local (eg: cloud metadata), reserved, ...
const NON_PUBLIC: &[&str] = &[
  "0.0.0.0/8",
  "10.0.0.0/8",
  "100.64.0.0/10",
  "127.0.0.0/8",
  "169.254.0.0/16",
  "172.16.0.0/12",
  "192.0.0.0/24",
  "192.0.2.0/24",
  "192.168.0.0/16",
  "198.18.0.0/15",
  "198.51.100.0/24",
  "203.0.113.0/24",
  "224.0.0.0/4",
  "240.0.0.0/4",
  "::/128",
  "::1/128",
  "64:ff9b::/96",
  "64:ff9b:1::/48",
  "100::/64",
  "2001:db8::/32",
  "fc00::/7",
  "fe80::/10",
  "ff00::/8",
];

/// Whether `ip` is loopback, private, link-local (eg: cloud metadata), reserved or otherwise not on the internet.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
  NON_PUBLIC.iter().any(|cidr| {
    let (addr, len) = cidr.split_once('/').unwrap_or((cidr, "0"));
    match (addr.parse(), len.parse()) {
      (Ok(addr), Ok(len)) => Cidr::new(addr, len).contains(ip),
      _ => false,
    }
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn dest<'a>(host: &'a str, port: u16, ip: Option<&str>) -> Destination<'a> {
    Destination { host, port, ip: ip.map(|ip| ip.parse().unwrap()) }
  }

  fn matches(rule: &str, host: &str, port: u16, ip: Option<&str>) -> bool {
    Rule::parse(rule).unwrap().matches(&dest(host, port, ip))
  }

  #[test]
  fn hosts_match_exactly() {
    assert!(matches("example.com", "example.com", 443, None));
    assert!(matches("Example.COM.", "example.com.", 443, None));
    assert!(!matches("example.com", "api.example.com", 443, None));
    assert!(!matches("example.com", "badexample.com", 443, None));
  }

  #[test]
  fn wildcards_match_subdomains_only() {
    assert!(matches("*.example.com", "api.example.com", 443, None));
    assert!(matches("*.example.com", "a.b.example.com", 443, None));
    assert!(!matches("*.example.com", "example.com", 443, None));
    assert!(!matches("*.example.com", "badexample.com", 443, None));
  }

  #[test]
  fn ports_limit_a_rule() {
    assert!(matches("example.com:8443", "example.com", 8443, None));
    assert!(!matches("example.com:8443", "example.com", 443, None));
    assert!(matches("1.2.3.4:80", "1.2.3.4", 80, None));
    assert!(!matches("1.2.3.4:80", "1.2.3.4", 81, None));
    assert!(matches("[::1]:8080", "::1", 8080, None));
    assert!(matches("[::1]:8080", "[::1]", 8080, None));
    assert!(!matches("[::1]:8080", "::1", 80, None));
  }

  #[test]
  fn cidrs_match_the_resolved_ip_or_an_ip_host() {
    assert!(matches("10.0.0.0/8", "internal.example", 443, Some("10.1.2.3")));
    assert!(matches("10.0.0.0/8", "10.9.9.9", 443, None));
    assert!(!matches("10.0.0.0/8", "internal.example", 443, Some("11.0.0.1")));
    assert!(!matches("10.0.0.0/8", "internal.example", 443, None));
    assert!(matches("fd00::/8", "x", 443, Some("fd12::1")));
    assert!(matches("1.2.3.4", "x", 443, Some("1.2.3.4")));
    assert!(matches("0.0.0.0/0", "x", 443, Some("8.8.8.8")));
    assert!(!matches("0.0.0.0/0", "x", 443, Some("::1")));
  }

  #[test]
  fn ipv4_mapped_addresses_are_unwrapped() {
    assert!(matches("10.0.0.0/8", "x", 443, Some("::ffff:10.0.0.1")));
    assert!(matches("::ffff:10.0.0.0/104", "x", 443, Some("10.0.0.1")));
    assert!(is_non_public_ip("::ffff:127.0.0.1".parse().unwrap()));
  }

  #[test]
  fn invalid_rules_are_rejected() {
    for rule in [
      "",
      "  ",
      "-bad.com",
      "bad-.com",
      "a..b",
      "exa mple.com",
      "example.com:0",
      "example.com:70000",
      "example.com:x",
      "10.0.0.0/33",
      "10.0.0.0/x",
      "nope/8",
      "[1.2.3.4]",
      "[::1",
      "::1:80:",
      "*.",
      "http://example.com",
    ] {
      assert!(Rule::parse(rule).is_err(), "{rule:?} should be invalid");
    }
  }

  #[test]
  fn errors_name_the_rule() {
    let err = Rule::parse("10.0.0.0/33").unwrap_err();
    assert!(err.to_string().starts_with("10.0.0.0/33: "), "{err}");
  }

  #[test]
  fn non_public_ips_are_recognised() {
    for ip in ["127.0.0.1", "10.0.0.1", "169.254.169.254", "192.168.1.1", "172.16.0.1", "::1", "fe80::1", "fd00::1"] {
      assert!(is_non_public_ip(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
      assert!(!is_non_public_ip(ip.parse().unwrap()), "{ip}");
    }
  }
}
