//! A shared HTTP cache (RFC 9111) of GET responses, kept on disk & shared by every proxy, in & out of process, & every
//! run of doup. The least recently used responses are evicted once it holds more than its `max_size`.
//!
//! Several processes may use one cache dir at once (the host & any number of sidecar proxies, through a bind mount),
//! so there's no database, only files that are each replaced atomically:
//!
//! - `entries/<sha256 of the URL>.json`: the response's cache policy (headers included), status & body file. Its
//!   mtime is when it was last used.
//! - `bodies/<random>`: a response body. A new one is written for every response stored, so replacing an entry never
//!   changes a body someone may be reading.
//!
//! Races between processes are benign: the worst case is a response that's stored twice, or a body that's orphaned
//! until the next sweep.

use crate::spec::{CacheOptions, CacheStats};
use crate::util::random_hex;
use http::header::{ETAG, HeaderMap, HeaderName, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, SET_COOKIE};
use http::{Method, StatusCode, request, response};
use http_cache_semantics::{AfterResponse, BeforeRequest, CachePolicy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Names doup's cache dir, the proxy's cache is its `proxy` subdir.
pub const CACHE_DIR_ENV: &str = "DOUP_CACHE_DIR";

/// Bodies no entry refers to are removed once they're this old, younger ones may still be being written.
const SWEEP_AGE: Duration = Duration::from_secs(60 * 60);

const CONDITIONAL: [HeaderName; 2] = [IF_NONE_MATCH, IF_MODIFIED_SINCE];

/// `$DOUP_CACHE_DIR/proxy`, else `<the OS's cache dir>/doup/proxy`, eg: `~/.cache/doup/proxy`.
pub fn default_dir() -> Option<PathBuf> {
  use etcetera::BaseStrategy;
  let doup = match std::env::var_os(CACHE_DIR_ENV).filter(|dir| !dir.is_empty()) {
    Some(dir) => PathBuf::from(dir),
    None => etcetera::choose_base_strategy().ok()?.cache_dir().join("doup"),
  };
  Some(doup.join("proxy"))
}

/// A response cache in a dir, cheap to clone.
#[derive(Debug, Clone)]
pub struct ResponseCache {
  inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
  entries: PathBuf,
  bodies: PathBuf,
  options: CacheOptions,
  /// What this process thinks the cache holds, re-counted from disk whenever it's over `max_size`.
  size: AtomicU64,
}

/// What's in an entry file.
#[derive(Serialize, Deserialize)]
struct Entry {
  url: String,
  status: u16,
  policy: CachePolicy,
  body: String,
  size: u64,
}

/// A cached response, see [`ResponseCache::lookup`].
pub enum Lookup {
  /// May be used as is.
  Fresh(Cached),
  /// Must be revalidated first, by sending the request upstream with [`Stale::conditional`] headers.
  Stale(Box<Stale>),
}

/// A response from the cache: its head & its body, already open so it can't vanish.
pub struct Cached {
  pub head: response::Parts,
  pub body: File,
}

/// A stale response, see [`ResponseCache::revalidated`].
pub struct Stale {
  key: String,
  entry: Entry,
  /// The headers to revalidate it with, eg: `If-None-Match`.
  pub conditional: HeaderMap,
}

impl ResponseCache {
  /// Opens the cache in `dir`, creating it if need be, then removes leftovers & evicts what's over `max_size`.
  ///
  /// # Errors
  ///
  /// When the dir can't be created.
  pub fn open(dir: &Path, options: CacheOptions) -> io::Result<Self> {
    let (entries, bodies) = (dir.join("entries"), dir.join("bodies"));
    fs::create_dir_all(&entries)?;
    fs::create_dir_all(&bodies)?;
    let cache = Self { inner: Arc::new(Inner { entries, bodies, options, size: AtomicU64::new(0) }) };
    cache.sweep();
    cache.evict(true);
    Ok(cache)
  }

  /// The cached response to `request`, which must be a GET with an absolute URI & the headers the plugin sent (ie:
  /// with placeholders rather than secrets).
  pub fn lookup(&self, request: &request::Parts) -> Option<Lookup> {
    if request.method != Method::GET {
      return None;
    }
    let url = request.uri.to_string();
    let key = key(&url);
    let entry = self.read(&key).filter(|entry| entry.url == url)?;
    match entry.policy.before_request(request, SystemTime::now()) {
      BeforeRequest::Fresh(mut head) => {
        let body = self.open_body(&key, &entry)?;
        self.touch(&key);
        head.status = StatusCode::from_u16(entry.status).ok()?;
        Some(Lookup::Fresh(Cached { head, body }))
      }
      BeforeRequest::Stale { request, matches: true } => {
        let mut conditional = HeaderMap::new();
        for name in CONDITIONAL {
          if let Some(value) = request.headers.get(&name) {
            conditional.insert(name, value.clone());
          }
        }
        (!conditional.is_empty()).then(|| Lookup::Stale(Box::new(Stale { key, entry, conditional })))
      }
      BeforeRequest::Stale { matches: false, .. } => None,
    }
  }

  /// Updates a stale entry with the response to its revalidation, returning what to send the plugin when the stored
  /// response is still valid (a 304), `None` when the response must be used instead.
  pub fn revalidated(&self, stale: Box<Stale>, request: &request::Parts, head: &response::Parts) -> Option<Cached> {
    let mut head = clone_head(head);
    head.headers.remove(SET_COOKIE);
    let Stale { key, mut entry, .. } = *stale;
    let AfterResponse::NotModified(policy, mut head) = entry.policy.after_response(request, &head, SystemTime::now())
    else {
      // The stored response can't be used anymore, forget it rather than revalidate it in vain every time.
      if self.read(&key).is_some_and(|current| current.body == entry.body) {
        let _ = fs::remove_file(self.entry_path(&key));
        let _ = fs::remove_file(self.inner.bodies.join(&entry.body));
      }
      return None;
    };
    let body = self.open_body(&key, &entry)?;
    entry.policy = policy;
    let _ = self.write_entry(&key, &entry);
    head.status = StatusCode::from_u16(entry.status).ok()?;
    Some(Cached { head, body })
  }

  /// Starts storing the response to `request`, `None` when it may not be stored.
  pub fn store(&self, request: &request::Parts, head: &response::Parts) -> Option<CacheWriter> {
    if request.method != Method::GET || head.status != StatusCode::OK {
      return None;
    }
    // Cookies are never replayed to another client. A response that sets one is only stored when it explicitly
    // allows caching, as it may be personalised otherwise. Some CDNs, eg: Cloudflare, add one to every response.
    let mut head = clone_head(head);
    if head.headers.remove(SET_COOKIE).is_some() && !explicitly_cacheable(&head.headers) {
      return None;
    }
    let now = SystemTime::now();
    let options = http_cache_semantics::CacheOptions { shared: true, ..Default::default() };
    let policy = CachePolicy::new_options(request, &head, now, options);
    let revalidatable = head.headers.contains_key(ETAG) || head.headers.contains_key(LAST_MODIFIED);
    if !policy.is_storable() || (policy.time_to_live(now).is_zero() && !revalidatable) {
      return None;
    }
    let length = head.headers.get(http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if length.is_some_and(|length| length > self.inner.options.max_entry_size) {
      return None;
    }
    let body = random_hex(16);
    let file = File::create(self.inner.bodies.join(&body)).ok()?;
    let url = request.uri.to_string();
    Some(CacheWriter {
      cache: self.clone(),
      file: Some(file),
      size: 0,
      key: key(&url),
      entry: Some(Entry { url, status: head.status.as_u16(), policy, body, size: 0 }),
    })
  }

  /// How many responses the cache holds & their total size.
  pub fn stats(&self) -> CacheStats {
    let entries = self.scan();
    CacheStats { entries: entries.len() as u64, size: entries.iter().map(|entry| entry.size).sum() }
  }

  /// Removes every response.
  ///
  /// # Errors
  ///
  /// When a file can't be removed.
  pub fn clear(&self) -> io::Result<()> {
    for dir in [&self.inner.entries, &self.inner.bodies] {
      for file in fs::read_dir(dir)? {
        match fs::remove_file(file?.path()) {
          Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
          _ => {}
        }
      }
    }
    self.inner.size.store(0, Ordering::Relaxed);
    Ok(())
  }

  fn entry_path(&self, key: &str) -> PathBuf {
    self.inner.entries.join(format!("{key}.json"))
  }

  fn read(&self, key: &str) -> Option<Entry> {
    let path = self.entry_path(key);
    let text = fs::read(&path).ok()?;
    match serde_json::from_slice(&text) {
      Ok(entry) => Some(entry),
      Err(_) => {
        // Written by an incompatible doup, or corrupt.
        let _ = fs::remove_file(&path);
        None
      }
    }
  }

  /// Writes `entry` atomically, so a reader sees either the old or the new one.
  fn write_entry(&self, key: &str, entry: &Entry) -> io::Result<()> {
    let tmp = self.inner.entries.join(format!(".{key}.{}.tmp", random_hex(4)));
    let result = (|| {
      fs::write(&tmp, serde_json::to_vec(entry)?)?;
      fs::rename(&tmp, self.entry_path(key))
    })();
    if result.is_err() {
      let _ = fs::remove_file(&tmp);
    }
    result
  }

  /// Opens an entry's body, forgetting the entry when its body has gone.
  fn open_body(&self, key: &str, entry: &Entry) -> Option<File> {
    match File::open(self.inner.bodies.join(&entry.body)) {
      Ok(file) => Some(file),
      Err(_) => {
        // Only if it still refers to that body, another process may have replaced it since.
        if self.read(key).is_some_and(|current| current.body == entry.body) {
          let _ = fs::remove_file(self.entry_path(key));
        }
        None
      }
    }
  }

  /// Marks an entry as just used.
  fn touch(&self, key: &str) {
    if let Ok(file) = File::options().write(true).open(self.entry_path(key)) {
      let _ = file.set_modified(SystemTime::now());
    }
  }

  fn commit(&self, key: &str, entry: &Entry) -> io::Result<()> {
    let old = self.read(key);
    self.write_entry(key, entry)?;
    if let Some(old) = old.filter(|old| old.body != entry.body) {
      let _ = fs::remove_file(self.inner.bodies.join(old.body));
    }
    self.inner.size.fetch_add(entry.size, Ordering::Relaxed);
    self.evict(false);
    Ok(())
  }

  /// Every entry, with when it was last used.
  fn scan(&self) -> Vec<Scanned> {
    let Ok(files) = fs::read_dir(&self.inner.entries) else { return Vec::new() };
    files
      .filter_map(|file| {
        let path = file.ok()?.path();
        let key = path.file_name()?.to_str()?.strip_suffix(".json")?.to_string();
        if key.starts_with('.') {
          return None;
        }
        let used = fs::metadata(&path).ok()?.modified().ok()?;
        let entry = self.read(&key)?;
        Some(Scanned { key, used, size: entry.size, body: entry.body })
      })
      .collect()
  }

  /// Removes the least recently used entries until the cache fits in `max_size`. Only counts what's on disk when this
  /// process thinks it's over, or when `force`d.
  fn evict(&self, force: bool) {
    let max = self.inner.options.max_size;
    if !force && self.inner.size.load(Ordering::Relaxed) <= max {
      return;
    }
    let mut entries = self.scan();
    let mut total: u64 = entries.iter().map(|entry| entry.size).sum();
    entries.sort_by_key(|entry| entry.used);
    for entry in entries {
      if total <= max {
        break;
      }
      let _ = fs::remove_file(self.entry_path(&entry.key));
      let _ = fs::remove_file(self.inner.bodies.join(&entry.body));
      total = total.saturating_sub(entry.size);
    }
    self.inner.size.store(total, Ordering::Relaxed);
  }

  /// Removes old bodies that no entry refers to, eg: from a proxy that stopped while storing a response.
  fn sweep(&self) {
    let referenced: std::collections::HashSet<String> = self.scan().into_iter().map(|entry| entry.body).collect();
    let Ok(files) = fs::read_dir(&self.inner.bodies) else { return };
    let before = SystemTime::now() - SWEEP_AGE;
    for file in files.flatten() {
      let name = file.file_name().to_string_lossy().into_owned();
      let old = file.metadata().and_then(|m| m.modified()).is_ok_and(|modified| modified < before);
      if !referenced.contains(&name) && old {
        let _ = fs::remove_file(file.path());
      }
    }
    // Leftover temp files of entries that were being written.
    if let Ok(files) = fs::read_dir(&self.inner.entries) {
      for file in files.flatten() {
        let tmp = file.file_name().to_string_lossy().starts_with('.');
        if tmp && file.metadata().and_then(|m| m.modified()).is_ok_and(|modified| modified < before) {
          let _ = fs::remove_file(file.path());
        }
      }
    }
  }
}

struct Scanned {
  key: String,
  used: SystemTime,
  size: u64,
  body: String,
}

/// Writes a response body to the cache as it's streamed to the plugin, abandoning it if it gets too large.
pub struct CacheWriter {
  cache: ResponseCache,
  file: Option<File>,
  size: u64,
  key: String,
  entry: Option<Entry>,
}

impl CacheWriter {
  /// Appends a chunk of the body.
  pub fn write(&mut self, chunk: &[u8]) {
    let Some(file) = self.file.as_mut() else { return };
    self.size += chunk.len() as u64;
    if self.size > self.cache.inner.options.max_entry_size || file.write_all(chunk).is_err() {
      self.abort();
    }
  }

  /// The whole body has been written, adds the response to the cache.
  pub fn finish(mut self) {
    let (Some(file), Some(mut entry)) = (self.file.take(), self.entry.take()) else { return };
    entry.size = self.size;
    let committed = file.sync_data().and_then(|()| {
      drop(file);
      self.cache.commit(&self.key, &entry)
    });
    if committed.is_err() {
      let _ = fs::remove_file(self.cache.inner.bodies.join(&entry.body));
    }
  }

  /// Gives up on the response, eg: the plugin went away before it was all sent.
  pub fn abort(&mut self) {
    if self.file.take().is_some()
      && let Some(entry) = self.entry.take()
    {
      let _ = fs::remove_file(self.cache.inner.bodies.join(entry.body));
    }
  }
}

impl Drop for CacheWriter {
  fn drop(&mut self) {
    self.abort();
  }
}

fn key(url: &str) -> String {
  hex::encode(Sha256::digest(url.as_bytes()))
}

fn clone_head(head: &response::Parts) -> response::Parts {
  let mut builder = http::Response::builder().status(head.status).version(head.version);
  if let Some(headers) = builder.headers_mut() {
    *headers = head.headers.clone();
  }
  builder.body(()).unwrap_or_default().into_parts().0
}

fn explicitly_cacheable(headers: &HeaderMap) -> bool {
  headers.get_all(http::header::CACHE_CONTROL).iter().filter_map(|value| value.to_str().ok()).any(|value| {
    value
      .split(',')
      .map(|directive| directive.trim().split('=').next().unwrap_or("").to_ascii_lowercase())
      .any(|directive| matches!(directive.as_str(), "public" | "s-maxage" | "max-age"))
  })
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::io::Read;

  const URL: &str = "https://example.com/a";

  fn open(dir: &Path) -> ResponseCache {
    ResponseCache::open(dir, CacheOptions { max_size: 1000, max_entry_size: 100 }).unwrap()
  }

  fn get(url: &str, headers: &[(&str, &str)]) -> request::Parts {
    let mut builder = http::Request::get(url);
    for (name, value) in headers {
      builder = builder.header(*name, *value);
    }
    builder.body(()).unwrap().into_parts().0
  }

  fn head(status: u16, headers: &[(&str, &str)]) -> response::Parts {
    let mut builder = http::Response::builder().status(status);
    for (name, value) in headers {
      builder = builder.header(*name, *value);
    }
    builder.body(()).unwrap().into_parts().0
  }

  fn store(cache: &ResponseCache, url: &str, headers: &[(&str, &str)], body: &[u8]) -> bool {
    let Some(mut writer) = cache.store(&get(url, &[]), &head(200, headers)) else { return false };
    writer.write(body);
    writer.finish();
    true
  }

  fn fresh_body(cache: &ResponseCache, url: &str) -> Option<String> {
    match cache.lookup(&get(url, &[]))? {
      Lookup::Fresh(mut cached) => {
        let mut body = String::new();
        cached.body.read_to_string(&mut body).unwrap();
        Some(body)
      }
      Lookup::Stale(_) => None,
    }
  }

  #[test]
  fn fresh_responses_are_served_by_another_instance() {
    let dir = tempfile::tempdir().unwrap();
    assert!(store(&open(dir.path()), URL, &[("cache-control", "max-age=60")], b"hello"));
    let other = open(dir.path());
    assert_eq!(fresh_body(&other, URL).as_deref(), Some("hello"));
    assert_eq!(other.stats(), CacheStats { entries: 1, size: 5 });
    assert!(fresh_body(&other, "https://example.com/b").is_none());
  }

  #[test]
  fn only_storable_responses_are_stored() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    assert!(!store(&cache, URL, &[("cache-control", "no-store")], b"x"));
    assert!(!store(&cache, URL, &[("cache-control", "private, max-age=60")], b"x"));
    assert!(!store(&cache, URL, &[], b"x"), "no freshness & nothing to revalidate with");
    assert!(!store(&cache, URL, &[("cache-control", "max-age=60"), ("content-length", "101")], b"x"));
    assert!(cache.store(&get(URL, &[]), &head(404, &[("cache-control", "max-age=60")])).is_none());
    assert!(cache.store(&http::Request::post(URL).body(()).unwrap().into_parts().0, &head(200, &[])).is_none());
  }

  #[test]
  fn cookies_need_explicit_caching() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    assert!(!store(&cache, URL, &[("set-cookie", "a=b"), ("etag", "\"1\"")], b"x"));
    assert!(store(&cache, URL, &[("set-cookie", "a=b"), ("cache-control", "public, max-age=60")], b"x"));
    let Lookup::Fresh(cached) = cache.lookup(&get(URL, &[])).unwrap() else { panic!("expected a fresh response") };
    assert!(!cached.head.headers.contains_key(SET_COOKIE));
  }

  #[test]
  fn oversized_bodies_are_abandoned() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    let mut writer = cache.store(&get(URL, &[]), &head(200, &[("cache-control", "max-age=60")])).unwrap();
    writer.write(&[0; 60]);
    writer.write(&[0; 60]);
    writer.finish();
    assert!(cache.lookup(&get(URL, &[])).is_none());
    assert_eq!(fs::read_dir(dir.path().join("bodies")).unwrap().count(), 0);
  }

  #[test]
  fn stale_responses_are_revalidated() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    assert!(store(&cache, URL, &[("cache-control", "no-cache"), ("etag", "\"v1\"")], b"cached"));
    let request = get(URL, &[]);
    let Some(Lookup::Stale(stale)) = cache.lookup(&request) else { panic!("expected a stale response") };
    assert_eq!(stale.conditional[IF_NONE_MATCH], "\"v1\"");
    let mut cached = cache.revalidated(stale, &request, &head(304, &[("etag", "\"v1\"")])).unwrap();
    assert_eq!(cached.head.status, StatusCode::OK);
    let mut body = String::new();
    cached.body.read_to_string(&mut body).unwrap();
    assert_eq!(body, "cached");

    let Some(Lookup::Stale(stale)) = cache.lookup(&request) else { panic!("expected a stale response") };
    assert!(cache.revalidated(stale, &request, &head(200, &[("etag", "\"v2\"")])).is_none());
    assert!(cache.lookup(&request).is_none(), "a response that can't be revalidated is forgotten");
  }

  #[test]
  fn least_recently_used_entries_are_evicted() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    let fresh = [("cache-control", "max-age=60")];
    for name in ["a", "b", "c"] {
      assert!(store(&cache, &format!("https://example.com/{name}"), &fresh, &[0; 100]));
      std::thread::sleep(Duration::from_millis(20));
    }
    // Using `a` makes `b` the least recently used.
    assert!(fresh_body(&cache, "https://example.com/a").is_some());
    let small = ResponseCache::open(dir.path(), CacheOptions { max_size: 250, max_entry_size: 100 }).unwrap();
    assert!(fresh_body(&small, "https://example.com/b").is_none());
    assert!(fresh_body(&small, "https://example.com/a").is_some());
    assert!(fresh_body(&small, "https://example.com/c").is_some());
    assert_eq!(fs::read_dir(dir.path().join("bodies")).unwrap().count(), 2);
  }

  #[test]
  fn replacing_an_entry_removes_its_old_body_and_clear_removes_everything() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    let fresh = [("cache-control", "max-age=60")];
    assert!(store(&cache, URL, &fresh, b"one"));
    assert!(store(&cache, URL, &fresh, b"two"));
    assert_eq!(fresh_body(&cache, URL).as_deref(), Some("two"));
    assert_eq!(fs::read_dir(dir.path().join("bodies")).unwrap().count(), 1);

    cache.clear().unwrap();
    assert_eq!(cache.stats(), CacheStats::default());
    assert!(fresh_body(&cache, URL).is_none());
  }

  #[test]
  fn entries_whose_body_has_gone_are_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path());
    assert!(store(&cache, URL, &[("cache-control", "max-age=60")], b"x"));
    for file in fs::read_dir(dir.path().join("bodies")).unwrap() {
      fs::remove_file(file.unwrap().path()).unwrap();
    }
    assert!(cache.lookup(&get(URL, &[])).is_none());
    assert_eq!(cache.stats().entries, 0);
  }
}
