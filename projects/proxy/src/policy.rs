//! Decides where a session's requests may go.

use crate::rules::{Destination, Rule, RuleError, is_non_public_ip, normalize_host, normalize_ip, parse_rules};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Resolves a host to every IP address it has.
pub type Resolver = Arc<dyn Fn(String) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> + Send + Sync>;

/// How long [`caching_resolver`] remembers what the OS resolved by default. `getaddrinfo` doesn't give the record's
/// TTL, this is short enough to follow a host that moves & long enough to cover a burst of requests.
pub const DNS_CACHE_TTL: Duration = Duration::from_secs(30);

/// Resolves with the OS, as `getaddrinfo` does.
pub fn system_resolver() -> Resolver {
  Arc::new(|host: String| {
    Box::pin(async move { Ok(tokio::net::lookup_host((host.as_str(), 0)).await?.map(|addr| addr.ip()).collect()) })
  })
}

type SharedLookup = Shared<BoxFuture<'static, Result<Arc<Vec<IpAddr>>, (io::ErrorKind, String)>>>;

/// Remembers what `resolver` resolved each host to for `ttl`, & has lookups of a host that's being resolved wait for
/// that rather than resolve it again. Failures are not remembered. Resolving can be slow, eg: ~50ms a lookup in a
/// docker container, which would otherwise be paid by every request.
pub fn caching_resolver(resolver: Resolver, ttl: Duration) -> Resolver {
  let cache: Arc<Mutex<HashMap<String, (Instant, SharedLookup)>>> = Arc::default();
  Arc::new(move |host: String| {
    let lookup = {
      let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
      let usable = |(at, lookup): &(Instant, SharedLookup)| match lookup.peek() {
        None => true,
        Some(Ok(_)) => at.elapsed() < ttl,
        Some(Err(_)) => false,
      };
      match cache.get(&host).filter(|entry| usable(entry)) {
        Some((_, lookup)) => lookup.clone(),
        None => {
          cache.retain(|_, entry| usable(entry));
          let resolving = resolver(host.clone());
          let lookup = async move { resolving.await.map(Arc::new).map_err(|err| (err.kind(), err.to_string())) };
          let lookup = lookup.boxed().shared();
          cache.insert(host, (Instant::now(), lookup.clone()));
          lookup
        }
      }
    };
    Box::pin(
      async move { lookup.await.map(|ips| ips.to_vec()).map_err(|(kind, message)| io::Error::new(kind, message)) },
    )
  })
}

/// `deny` always wins. An empty `allow` allows every destination, a non-empty one only those it matches. The bot
/// config's `bot_allow` works the same way, but on top of `allow`: a destination must be allowed by both, so a repo's
/// config can never widen it.
///
/// Addresses that are not on the internet (loopback, private, link-local, ...) are denied even when allowed, unless
/// they are explicitly allowed by an IP/CIDR rule or by a non-wildcard host rule. This keeps a plugin from reaching
/// the docker host, other containers & cloud metadata endpoints, including through DNS that it controls.
#[derive(Debug, Clone)]
pub struct Policy {
  allow: Vec<Rule>,
  deny: Vec<Rule>,
  bot_allow: Vec<Rule>,
  /// Host rules from the bot config (eg: a secret's hosts) whose non-public addresses count as explicitly allowed, eg:
  /// a GitHub Enterprise server on a private network. They never add to `allow`.
  trusted: Vec<Rule>,
}

impl Policy {
  /// # Errors
  ///
  /// The [`RuleError`] of the first invalid rule.
  pub fn new<S: AsRef<str>>(allow: &[S], deny: &[S]) -> Result<Self, RuleError> {
    Ok(Self { allow: parse_rules(allow)?, deny: parse_rules(deny)?, bot_allow: Vec::new(), trusted: Vec::new() })
  }

  /// Also requires destinations to match these rules when there are any, whatever `allow` says. Like `allow`, a
  /// non-wildcard IP/CIDR/host rule explicitly allows non-public addresses, as only the bot config sets them.
  ///
  /// # Errors
  ///
  /// The [`RuleError`] of the first invalid rule.
  pub fn with_bot_allow<S: AsRef<str>>(mut self, bot_allow: &[S]) -> Result<Self, RuleError> {
    self.bot_allow = parse_rules(bot_allow)?;
    Ok(self)
  }

  /// Also counts the non-public addresses of what these non-wildcard rules match as explicitly allowed. For rules only
  /// the bot config can set, eg: a secret's hosts, so a repo's config can never use them to reach private networks.
  pub fn trusting(mut self, rules: impl IntoIterator<Item = Rule>) -> Self {
    self.trusted.extend(rules.into_iter().filter(|rule| !rule.is_wildcard()));
    self
  }

  /// Checks a destination whose IP address is known, returning why it is denied, `None` when it is allowed.
  pub fn check(&self, dest: &Destination<'_>) -> Option<String> {
    if let Some(rule) = self.deny.iter().find(|rule| rule.matches(dest)) {
      return Some(format!("{} is denied by \"{rule}\"", describe(dest)));
    }
    let mut allowed = self.allow.iter().filter(|rule| rule.matches(dest)).peekable();
    if !self.allow.is_empty() && allowed.peek().is_none() {
      return Some(format!("{} is not in the allow list", describe(dest)));
    }
    let mut bot_allowed = self.bot_allow.iter().filter(|rule| rule.matches(dest)).peekable();
    if !self.bot_allow.is_empty() && bot_allowed.peek().is_none() {
      return Some(format!("{} is not in the bot's allow list", describe(dest)));
    }
    let explicit = allowed.any(|rule| !rule.is_wildcard())
      || bot_allowed.any(|rule| !rule.is_wildcard())
      || self.trusted.iter().any(|rule| rule.matches(dest));
    if dest.ip.is_some_and(is_non_public_ip) && !explicit {
      return Some(format!("{} is not a public address & is not explicitly allowed", describe(dest)));
    }
    None
  }

  /// Checks what can be checked before resolving the host, so obviously denied requests fail early.
  pub fn precheck(&self, host: &str, port: u16) -> Option<String> {
    let host = normalize_host(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
      return self.check(&Destination { host: &host, port, ip: Some(normalize_ip(ip)) });
    }
    let dest = Destination { host: &host, port, ip: None };
    if let Some(rule) = self.deny.iter().find(|rule| rule.is_host() && rule.matches(&dest)) {
      return Some(format!("{} is denied by \"{rule}\"", describe(&dest)));
    }
    // Only host rules can be checked without an address, any other rule may still match once resolved.
    let decided = |rules: &[Rule]| !rules.is_empty() && rules.iter().all(Rule::is_host);
    if decided(&self.allow) && !self.allow.iter().any(|rule| rule.matches(&dest)) {
      return Some(format!("{} is not in the allow list", describe(&dest)));
    }
    if decided(&self.bot_allow) && !self.bot_allow.iter().any(|rule| rule.matches(&dest)) {
      return Some(format!("{} is not in the bot's allow list", describe(&dest)));
    }
    None
  }

  /// Resolves `host` & picks the first of its addresses that is allowed. The request must then be sent to exactly
  /// that address, so a second DNS lookup can't send it somewhere else.
  ///
  /// # Errors
  ///
  /// Why the destination is denied, or could not be resolved.
  pub async fn resolve(&self, host: &str, port: u16, resolver: &Resolver) -> Result<IpAddr, String> {
    let host = normalize_host(host);
    let ips = match host.parse::<IpAddr>() {
      Ok(ip) => vec![ip],
      Err(_) => match resolver(host.clone()).await {
        Ok(ips) if !ips.is_empty() => ips,
        Ok(_) => return Err(format!("could not resolve {host}")),
        Err(err) => return Err(format!("could not resolve {host}: {err}")),
      },
    };
    let mut first = None;
    for ip in ips.into_iter().map(normalize_ip) {
      match self.check(&Destination { host: &host, port, ip: Some(ip) }) {
        None => return Ok(ip),
        Some(reason) => _ = first.get_or_insert(reason),
      }
    }
    Err(first.unwrap_or_else(|| format!("could not resolve {host}")))
  }
}

fn describe(dest: &Destination<'_>) -> String {
  let authority = if dest.host.contains(':') {
    format!("[{}]:{}", dest.host, dest.port)
  } else {
    format!("{}:{}", dest.host, dest.port)
  };
  match dest.ip {
    Some(ip) if ip.to_string() != dest.host => format!("{authority} ({ip})"),
    _ => authority,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn policy(allow: &[&str], deny: &[&str]) -> Policy {
    Policy::new(allow, deny).unwrap()
  }

  fn check(policy: &Policy, host: &str, port: u16, ip: &str) -> Option<String> {
    policy.check(&Destination { host, port, ip: Some(ip.parse().unwrap()) })
  }

  fn resolver(ips: &'static [&'static str]) -> Resolver {
    Arc::new(move |_| Box::pin(async move { Ok(ips.iter().map(|ip| ip.parse().unwrap()).collect()) }))
  }

  #[test]
  fn an_empty_allow_list_allows_every_public_address() {
    let open = policy(&[], &[]);
    assert_eq!(check(&open, "example.com", 443, "93.184.216.34"), None);
    let reason = check(&open, "example.com", 443, "10.0.0.1").unwrap();
    assert_eq!(reason, "example.com:443 (10.0.0.1) is not a public address & is not explicitly allowed");
  }

  #[test]
  fn deny_wins_over_allow() {
    let policy = policy(&["*.example.com"], &["evil.example.com"]);
    assert_eq!(check(&policy, "api.example.com", 443, "1.1.1.1"), None);
    let reason = check(&policy, "evil.example.com", 443, "1.1.1.1").unwrap();
    assert!(reason.contains("is denied by \"evil.example.com\""), "{reason}");
    assert!(check(&policy, "other.com", 443, "1.1.1.1").unwrap().contains("is not in the allow list"));
  }

  #[test]
  fn non_public_addresses_need_an_explicit_rule() {
    assert!(check(&policy(&["*.corp.example"], &[]), "a.corp.example", 443, "10.0.0.1").is_some());
    assert_eq!(check(&policy(&["a.corp.example"], &[]), "a.corp.example", 443, "10.0.0.1"), None);
    assert_eq!(check(&policy(&["10.0.0.0/8"], &[]), "a.corp.example", 443, "10.0.0.1"), None);
    assert_eq!(check(&policy(&["127.0.0.1"], &[]), "127.0.0.1", 8080, "127.0.0.1"), None);
  }

  #[test]
  fn trusted_rules_only_allow_their_own_non_public_addresses() {
    let trusting = |allow: &[&str]| {
      let wildcard = Rule::parse("*.corp.example").unwrap();
      Policy::new(allow, &[]).unwrap().trusting([Rule::parse("ghe.corp.example").unwrap(), wildcard])
    };
    assert_eq!(check(&trusting(&[]), "ghe.corp.example", 443, "10.0.0.1"), None);
    assert!(check(&trusting(&[]), "other.corp.example", 443, "10.0.0.1").is_some());
    // Trust never adds to the allow list.
    assert!(check(&trusting(&["a.com"]), "ghe.corp.example", 443, "10.0.0.1").unwrap().contains("allow list"));
  }

  #[test]
  fn the_bots_allow_list_is_a_ceiling_the_allow_list_cannot_widen() {
    let bot = |allow: &[&str], bot_allow: &[&str]| policy(allow, &[]).with_bot_allow(bot_allow).unwrap();
    let open = bot(&[], &["*.example.com"]);
    assert_eq!(check(&open, "api.example.com", 443, "1.1.1.1"), None);
    let reason = check(&open, "other.com", 443, "1.1.1.1").unwrap();
    assert!(reason.contains("is not in the bot's allow list"), "{reason}");

    // Both lists must allow it.
    let both = bot(&["api.example.com", "other.com"], &["*.example.com"]);
    assert_eq!(check(&both, "api.example.com", 443, "1.1.1.1"), None);
    assert!(check(&both, "other.com", 443, "1.1.1.1").unwrap().contains("bot's allow list"));
    assert!(check(&both, "www.example.com", 443, "1.1.1.1").unwrap().contains("is not in the allow list"));

    // Deny still wins, & no bot allow list means no ceiling.
    let denied = policy(&[], &["evil.example.com"]).with_bot_allow(&["*.example.com"]).unwrap();
    assert!(check(&denied, "evil.example.com", 443, "1.1.1.1").unwrap().contains("denied"));
    assert_eq!(check(&bot(&[], &[]), "other.com", 443, "1.1.1.1"), None);
  }

  #[test]
  fn the_bots_allow_list_can_explicitly_allow_non_public_addresses() {
    let bot = |bot_allow: &[&str]| policy(&[], &[]).with_bot_allow(bot_allow).unwrap();
    assert_eq!(check(&bot(&["ghe.corp.example"]), "ghe.corp.example", 443, "10.0.0.1"), None);
    assert_eq!(check(&bot(&["10.0.0.0/8"]), "a.corp.example", 443, "10.0.0.1"), None);
    assert!(check(&bot(&["*.corp.example"]), "a.corp.example", 443, "10.0.0.1").is_some());
  }

  #[test]
  fn prechecks_apply_the_bots_allow_list() {
    let host_only = policy(&[], &[]).with_bot_allow(&["example.com"]).unwrap();
    assert!(host_only.precheck("other.com", 443).unwrap().contains("bot's allow list"));
    assert_eq!(host_only.precheck("example.com", 443), None);

    let cidr = policy(&[], &[]).with_bot_allow(&["10.0.0.0/8"]).unwrap();
    assert_eq!(cidr.precheck("anything.com", 443), None);
    assert!(cidr.precheck("8.8.8.8", 443).is_some());
  }

  #[test]
  fn prechecks_deny_what_they_can_without_resolving() {
    let policy = policy(&["example.com"], &["*.evil.com"]);
    assert!(policy.precheck("x.evil.com", 443).is_some());
    assert!(policy.precheck("other.com", 443).is_some());
    assert_eq!(policy.precheck("example.com", 443), None);
    assert!(policy.precheck("169.254.169.254", 80).is_some());

    // A CIDR rule can only be checked once the host is resolved.
    let cidr = Policy::new(&["10.0.0.0/8"], &[]).unwrap();
    assert_eq!(cidr.precheck("anything.com", 443), None);
  }

  #[tokio::test]
  async fn resolving_picks_the_first_allowed_address() {
    let policy = policy(&[], &["1.1.1.1"]);
    let ip = policy.resolve("example.com", 443, &resolver(&["1.1.1.1", "10.0.0.1", "8.8.8.8"])).await.unwrap();
    assert_eq!(ip, "8.8.8.8".parse::<IpAddr>().unwrap());

    let err = policy.resolve("example.com", 443, &resolver(&["1.1.1.1"])).await.unwrap_err();
    assert!(err.contains("denied"), "{err}");
    let err = policy.resolve("example.com", 443, &resolver(&[])).await.unwrap_err();
    assert_eq!(err, "could not resolve example.com");
  }

  #[tokio::test]
  async fn an_ip_host_is_not_resolved() {
    let ip = Policy::new::<&str>(&[], &[]).unwrap().resolve("8.8.4.4", 53, &resolver(&["1.1.1.1"])).await.unwrap();
    assert_eq!(ip, "8.8.4.4".parse::<IpAddr>().unwrap());
  }

  #[tokio::test]
  async fn the_caching_resolver_shares_lookups_until_they_expire() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let inner: Resolver = Arc::new(move |host: String| {
      let n = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
      Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        match host.as_str() {
          "fails.example" => Err(io::Error::new(io::ErrorKind::NotFound, "nope")),
          _ => Ok(vec![IpAddr::from([1, 1, 1, n as u8])]),
        }
      })
    });
    let count = || calls.load(std::sync::atomic::Ordering::SeqCst);
    let cached = caching_resolver(inner, Duration::from_millis(100));

    // Lookups made at once share the one resolution, as do those after it.
    let (a, b) = tokio::join!(cached("a.example".into()), cached("a.example".into()));
    assert_eq!((a.unwrap(), b.unwrap(), count()), (vec![[1, 1, 1, 0].into()], vec![[1, 1, 1, 0].into()], 1));
    assert_eq!(cached("a.example".into()).await.unwrap(), vec![IpAddr::from([1, 1, 1, 0])]);
    assert_eq!(count(), 1);

    // Failures aren't remembered.
    for _ in 0..2 {
      assert_eq!(cached("fails.example".into()).await.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
    assert_eq!(count(), 3);

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(cached("a.example".into()).await.unwrap(), vec![IpAddr::from([1, 1, 1, 3])]);
  }
}
