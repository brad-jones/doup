//! What the tests of [`add`](crate::add), [`remove`](crate::remove) & [`init`](crate::init) share.

use crate::add::{AddError, AddReport, AddRequest, add};
use crate::lock::PackageClient;
use crate::remove::{RemoveError, RemoveReport, RemoveRequest, remove};
use doup_plugin_host::wkg::WkgConfig;
use tempfile::TempDir;

/// A repo dir with a doup config, plus a local registry the `doup` & `test` namespaces resolve to.
pub(crate) struct Fixture {
  pub(crate) repo: TempDir,
  pub(crate) packages: PackageClient,
  registry: TempDir,
  _cache: TempDir,
}

impl Fixture {
  /// A repo whose `doup.yaml` is `config`, with `doup:ecosystem-plugin-cargo@0.1.0`,
  /// `doup:ecosystem-plugin-npm@2.0.0` & `2.1.0` and `test:other@1.0.0` published.
  pub(crate) fn new(config: &str) -> Self {
    let (repo, registry, cache) = (TempDir::new().unwrap(), TempDir::new().unwrap(), TempDir::new().unwrap());
    // Stops the config search from leaving the repo.
    std::fs::create_dir(repo.path().join(".git")).unwrap();
    std::fs::write(repo.path().join("doup.yaml"), config).unwrap();
    let wkg = WkgConfig::from_toml(&format!(
      "[namespace_registries]\ndoup = \"local.test\"\ntest = \"local.test\"\n[registry.\"local.test\"]\ndefault = \"local\"\n[registry.\"local.test\".local]\nroot = {:?}\n",
      registry.path().display().to_string()
    ))
    .unwrap();
    let packages = PackageClient::with_config(wkg, cache.path().to_path_buf());
    let fixture = Self { repo, packages, registry, _cache: cache };
    fixture.publish("doup", "ecosystem-plugin-cargo", "0.1.0");
    fixture.publish("doup", "ecosystem-plugin-npm", "2.0.0");
    fixture.publish("doup", "ecosystem-plugin-npm", "2.1.0");
    fixture.publish("test", "other", "1.0.0");
    fixture
  }

  pub(crate) fn publish(&self, namespace: &str, name: &str, version: &str) {
    let dir = self.registry.path().join(namespace).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{version}.wasm")), format!("{name}@{version}")).unwrap();
  }

  pub(crate) async fn add(&self, request: AddRequest) -> Result<AddReport, AddError> {
    add(Some(self.repo.path()), &request, &self.packages).await
  }

  pub(crate) async fn remove(&self, request: RemoveRequest) -> Result<RemoveReport, RemoveError> {
    remove(Some(self.repo.path()), &request, &self.packages).await
  }

  /// The repo's `doup.yaml`.
  pub(crate) fn config(&self) -> String {
    std::fs::read_to_string(self.repo.path().join("doup.yaml")).unwrap()
  }
}
