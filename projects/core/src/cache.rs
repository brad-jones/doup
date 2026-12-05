//! doup's caches, kept between runs: the plugins it downloaded & the responses its proxy cached.

use doup_plugin_host::wkg;
use doup_proxy::cache::{self as proxy_cache, ResponseCache};
use doup_proxy::spec::CacheOptions;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// One of doup's caches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cache {
  /// The plugins downloaded from their registries.
  Plugins,
  /// The responses the proxy cached for plugins.
  Proxy,
}

impl Cache {
  pub const ALL: [Cache; 2] = [Cache::Plugins, Cache::Proxy];

  /// Where the cache is, `None` when there's no cache dir, see `DOUP_CACHE_DIR`.
  pub fn dir(self) -> Option<PathBuf> {
    match self {
      Self::Plugins => wkg::default_cache_dir(),
      Self::Proxy => proxy_cache::default_dir(),
    }
  }

  /// How many things the cache holds & their total size.
  ///
  /// # Errors
  ///
  /// When the cache can't be read.
  pub fn stats(self) -> io::Result<CacheStats> {
    let Some(dir) = self.dir().filter(|dir| dir.exists()) else { return Ok(CacheStats::default()) };
    match self {
      Self::Plugins => dir_stats(&dir),
      Self::Proxy => {
        let stats = open_proxy_cache(&dir)?.stats();
        Ok(CacheStats { entries: stats.entries, size: stats.size })
      }
    }
  }

  /// Empties the cache.
  ///
  /// # Errors
  ///
  /// When something in it can't be removed.
  pub fn clear(self) -> io::Result<()> {
    let Some(dir) = self.dir().filter(|dir| dir.exists()) else { return Ok(()) };
    match self {
      Self::Plugins => std::fs::remove_dir_all(dir),
      Self::Proxy => open_proxy_cache(&dir)?.clear(),
    }
  }
}

impl fmt::Display for Cache {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(match self {
      Self::Plugins => "plugins",
      Self::Proxy => "proxy",
    })
  }
}

/// How much a cache holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
  pub entries: u64,
  /// In bytes.
  pub size: u64,
}

/// Opens the proxy's cache without evicting anything, whatever limits it's used with.
fn open_proxy_cache(dir: &Path) -> io::Result<ResponseCache> {
  ResponseCache::open(dir, CacheOptions { max_size: u64::MAX, max_entry_size: u64::MAX })
}

/// Counts every file under `dir`.
fn dir_stats(dir: &Path) -> io::Result<CacheStats> {
  let mut stats = CacheStats::default();
  for entry in std::fs::read_dir(dir)? {
    let entry = entry?;
    let metadata = entry.metadata()?;
    if metadata.is_dir() {
      let inner = dir_stats(&entry.path())?;
      stats.entries += inner.entries;
      stats.size += inner.size;
    } else {
      stats.entries += 1;
      stats.size += metadata.len();
    }
  }
  Ok(stats)
}
