//! Updates one repo: clone it, find its dependencies & their updates, work out what to do, then do it.

mod execute;
mod shared_repo;

use crate::error::{DependencyError, RepoError};
use crate::fingerprint::{Fingerprint, PluginFingerprint};
use crate::plugins::{Ecosystem, LoadContext, Platform, PluginLoader};
use crate::reconcile::{Action, Candidate, ExistingPr, HeadStatus, PrNumber, PrState, RepoState, reconcile};
use crate::report::{ActionOutcome, ActionReport, RepoReport};
use doup_config::bot::{DoupBotRepo, DoupBotRepoAuth, HttpsAuth, RepoEnv, SshAuth};
use doup_config::file::ConfigFile;
use doup_config::lock::{DoupLockFile, LOCK_FILE_NAME};
use doup_config::repo::{DoupRepoConfigFile, DoupRepoPlugin};
use doup_config::resolve::{ResolveContext, resolve_plugin};
use doup_git::{Auth, CloneOptions, ClonedRepo, DOUP_BRANCH_PREFIX, Git, GitError, UpdateBranch};
use doup_plugin_host::ecosystem_plugin::Dependency;
use execute::{Executor, Permits};
use futures::future::{join_all, try_join_all};
use shared_repo::SharedRepo;
use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tokio::sync::Semaphore;
use tracing::{Instrument, debug, error, info, info_span, warn};

/// Everything needed to update one of the bot's repos.
pub(crate) struct RepoJob<L> {
  pub(crate) repo: DoupBotRepo,
  /// Layered over `DOUP_REPO_*` when loading the repo's config, eg: `DOUP_REPO_0`.
  pub(crate) env_scope: Option<String>,
  /// Where the repo's config, lock file & module plugins are read from, as they are, instead of the clone.
  pub(crate) config_dir: Option<PathBuf>,
  /// Which env vars the repo's config may reference.
  pub(crate) repo_env: Arc<RepoEnv>,
  /// The bot config's secrets & network, that the repo's plugins are resolved with.
  pub(crate) resolve: Arc<ResolveContext>,
  pub(crate) origin: String,
  pub(crate) git: Git,
  pub(crate) plugins: Arc<L>,
  pub(crate) dry_run: bool,
  pub(crate) plugin_calls: NonZeroUsize,
  /// Bounds this repo's concurrent git operations that reach its remote.
  pub(crate) git_operations: NonZeroUsize,
  /// Shared by every repo, as applying updates may run containers.
  pub(crate) apply_permits: Arc<Semaphore>,
}

/// The plugins of one repo. Ecosystems are kept in config order.
struct Plugins<P, E> {
  platform: P,
  ecosystems: Vec<(DoupRepoPlugin, E)>,
  /// What builds the pull requests of each ecosystem's dependencies, indexed like `ecosystems`.
  fingerprints: Vec<Fingerprint>,
}

/// A repo's doup config, see [`RepoJob::load_config`].
struct RepoConfig {
  /// The config to read from, see [`View::Resolved`](doup_config::file::View::Resolved).
  merged: DoupRepoConfigFile,

  /// The config file as written, with config wide defaults applied but nothing else resolved, `None` without a
  /// config file. Only used for [`Fingerprint`]s, so that env vars (eg: secrets) never change them.
  literal: Option<DoupRepoConfigFile>,

  /// Where its plugins are found.
  context: LoadContext,
}

impl<L: PluginLoader> RepoJob<L> {
  /// Updates the repo, never failing: any error is recorded in the report instead.
  pub(crate) async fn run(self) -> RepoReport {
    let mut report = RepoReport::new(self.origin.clone());
    match self.update(&mut report).await {
      Ok(()) if report.is_success() => info!("repo updated"),
      Ok(()) => warn!("repo updated, with errors"),
      Err(err) => {
        error!(error = &err as &dyn std::error::Error, "failed to update repo");
        report.error = Some(err);
      }
    }
    report
  }

  async fn update(&self, report: &mut RepoReport) -> Result<(), RepoError> {
    let auth = clone_auth(&self.repo)?;
    // Loaded before cloning, so a mistake in a local config fails fast.
    let local = match &self.config_dir {
      Some(dir) => {
        info!(path = %dir.display(), "loading config from the local repo");
        Some(self.load_config(dir)?)
      }
      None => None,
    };

    // Deleted when dropped, which takes the clone & every worktree in it along.
    let dir = tempfile::Builder::new().prefix("doup-repo-").tempdir().map_err(RepoError::TempDir)?;
    let workspace = dir.path();

    let mut options = CloneOptions::new(&self.repo.origin, workspace).with_depth(NonZeroU32::MIN);
    if let Some(auth) = auth {
      options = options.with_auth(auth);
    }
    info!(path = %workspace.display(), "cloning");
    let repo = SharedRepo::new(self.git.clone_repo(&options).await.map_err(|err| RepoError::Clone(err.into()))?);

    let config = match local {
      Some(local) => local,
      None => self.load_config(workspace)?,
    };

    // Bounds this repo's concurrent plugin calls.
    let plugin_permits = Semaphore::new(self.plugin_calls.get());
    // Bounds this repo's concurrent git operations that reach `origin`.
    let git_permits = Semaphore::new(self.git_operations.get());

    // Every plugin is loaded before any work starts, so a bad config or module fails fast.
    let plugins = self.load_plugins(&config).await?;
    let dependencies = discover(&plugins, workspace).await?;
    let (candidates, protected_branches) = self.lookup_versions(&plugins, dependencies, &plugin_permits, report).await;
    let observed = self.observe(&repo, &plugins.platform, candidates, protected_branches, &git_permits).await?;

    let actions = reconcile(&observed.state);
    info!(count = actions.len(), "planned actions");
    for action in &actions {
      info!(action = %action, reason = %action.reason(), "planned");
    }

    report.actions = match observed.base_branch {
      // A dry run never reads the base branch, it's only needed to carry the actions out.
      None => actions.into_iter().map(|action| ActionReport { outcome: planned(&action), action }).collect(),
      Some(base_branch) => {
        let permits = Permits { plugins: &plugin_permits, apply: &self.apply_permits, git: &git_permits };
        let executor = Executor::new(&repo, &plugins, &base_branch, &observed.tips, permits, &actions);
        executor.run(actions).await
      }
    };
    Ok(())
  }

  /// Loads the repo's doup config from `dir`, along with where its plugins are found.
  fn load_config(&self, dir: &Path) -> Result<RepoConfig, RepoError> {
    let allow = |name: &str| self.repo_env.allows(name);
    let loaded =
      DoupRepoConfigFile::load_allowing(Some(dir), self.env_scope.as_deref(), &allow).map_err(RepoError::Config)?;
    let context = load_context(loaded.file.as_ref(), dir)?;
    let literal = loaded.file.map(|mut file| {
      file.apply_defaults();
      file
    });
    Ok(RepoConfig { merged: loaded.merged, literal, context })
  }

  async fn load_plugins(&self, config: &RepoConfig) -> Result<Plugins<L::Platform, L::Ecosystem>, RepoError> {
    let RepoConfig { merged: config, literal, context } = config;
    // Secrets are swapped for placeholders, fresh for this repo, before any plugin sees its config.
    let resolve = |plugin| resolve_plugin(plugin, &self.resolve).map_err(RepoError::Config);
    let platform = resolve(&config.platform)?;
    let ecosystems = config.ecosystems.iter().map(resolve).collect::<Result<Vec<_>, _>>()?;

    let platform = async {
      debug!(plugin = %config.platform.plugin, "loading platform plugin");
      self.plugins.load_platform(&platform, context).await.map_err(|err| RepoError::LoadPlatform(err.into()))
    };
    let ecosystems = try_join_all(config.ecosystems.iter().zip(&ecosystems).map(|(ecosystem, resolved)| async move {
      debug!(plugin = %ecosystem.plugin, "loading ecosystem plugin");
      let plugin =
        self.plugins.load_ecosystem(resolved, context).await.map_err(|err| RepoError::LoadEcosystem(err.into()))?;
      Ok((ecosystem.clone(), plugin))
    }));
    let (platform, ecosystems) = tokio::try_join!(platform, ecosystems)?;
    info!(ecosystems = ecosystems.len(), "loaded plugins");

    let platform_fingerprint =
      PluginFingerprint::new(platform.digest(), literal.as_ref().and_then(|literal| literal.platform.with.as_ref()));
    let fingerprints = ecosystems
      .iter()
      .enumerate()
      .map(|(index, (_, plugin))| {
        // By index, as an env override may have changed the ecosystem's `use`, but never its position.
        let with = literal.as_ref().and_then(|literal| literal.ecosystems.get(index)?.with.as_ref());
        let fingerprint = Fingerprint::new(platform_fingerprint.clone(), PluginFingerprint::new(plugin.digest(), with));
        debug!(ecosystem = ecosystems[index].0.name(), %fingerprint, "fingerprinted ecosystem");
        fingerprint
      })
      .collect();
    Ok(Plugins { platform, ecosystems, fingerprints })
  }

  /// Looks up the versions of every dependency, concurrently.
  ///
  /// A failed lookup is recorded in `report` and the dependency's branches are returned as protected,
  /// so that its pull requests aren't closed just because its versions are unknown.
  async fn lookup_versions<P>(
    &self,
    plugins: &Plugins<P, L::Ecosystem>,
    dependencies: Vec<(usize, Dependency)>,
    plugin_permits: &Semaphore,
    report: &mut RepoReport,
  ) -> (Vec<Candidate>, HashSet<String>) {
    let lookups = join_all(dependencies.into_iter().map(|(index, dependency)| {
      let (ecosystem, plugin) = &plugins.ecosystems[index];
      let fingerprint = &plugins.fingerprints[index];
      let span = info_span!("dependency", name = %dependency.name, ecosystem = ecosystem.name());
      async move {
        let _permit = plugin_permits.acquire().await.ok();
        let versions = plugin.lookup_versions(&dependency).await;
        (ecosystem, fingerprint, dependency, versions)
      }
      .instrument(span)
    }))
    .await;

    let mut candidates = Vec::new();
    let mut protected = HashSet::new();
    for (ecosystem, fingerprint, dependency, versions) in lookups {
      let _span = info_span!("dependency", name = %dependency.name, ecosystem = ecosystem.name()).entered();
      match versions {
        Ok(versions) => {
          match &versions {
            Some(v) => {
              info!(current = %dependency.current_version, next = %v.next, latest = ?v.latest, "update available")
            }
            None => debug!(current = %dependency.current_version, "up to date"),
          }
          candidates.push(Candidate {
            ecosystem: ecosystem.clone(),
            dependency,
            versions,
            fingerprint: fingerprint.clone(),
          });
        }
        Err(source) => {
          let err = DependencyError::LookupVersions {
            ecosystem: ecosystem.name().to_string(),
            dependency: dependency.name.clone(),
            source: source.into(),
          };
          error!(error = &err as &dyn std::error::Error, "leaving the dependency's pull requests alone");
          protected.extend([false, true].map(|latest| UpdateBranch::new(ecosystem, &dependency, latest).to_string()));
          report.dependency_errors.push(err);
        }
      }
    }
    (candidates, protected)
  }

  /// Gathers the state of the repo's branches & pull requests, concurrently.
  async fn observe(
    &self,
    repo: &SharedRepo,
    platform: &L::Platform,
    candidates: Vec<Candidate>,
    protected_branches: HashSet<String>,
    git_permits: &Semaphore,
  ) -> Result<Observed, RepoError> {
    // Closed pull requests only matter when they're for an update that is available now.
    let candidate_branches: Vec<String> = candidates
      .iter()
      .filter_map(|candidate| Some((candidate, candidate.versions.as_ref()?)))
      .flat_map(|(candidate, versions)| {
        let latest = versions.latest.is_some().then_some(true);
        [Some(false), latest]
          .into_iter()
          .flatten()
          .map(|latest| UpdateBranch::new(&candidate.ecosystem, &candidate.dependency, latest).to_string())
      })
      .collect();

    let open_prs =
      async { platform.list_open_prs(DOUP_BRANCH_PREFIX).await.map_err(|err| RepoError::ListOpenPrs(err.into())) };
    let closed_prs = async {
      if candidate_branches.is_empty() {
        return Ok(Vec::new());
      }
      platform.list_closed_prs(&candidate_branches).await.map_err(|err| RepoError::ListClosedPrs(err.into()))
    };
    info!("looking for existing work");
    let inspected = inspect_branches(platform, repo, git_permits);
    let (inspected, open_prs, closed_prs) = tokio::try_join!(inspected, open_prs, closed_prs)?;
    let InspectedBranches { default_branch, branches, head_statuses, tips } = inspected;
    let base_branch = (!self.dry_run).then_some(default_branch);
    info!(branches = branches.len(), open_prs = open_prs.len(), closed_prs = closed_prs.len(), "found existing work");

    let foreign_branches = head_statuses
      .iter()
      .filter(|(_, status)| **status == HeadStatus::ForeignCommits)
      .map(|(branch, _)| branch.clone())
      .collect();
    let open = open_prs.into_iter().map(|pr| ExistingPr {
      number: PrNumber::new(pr.number),
      version: pr.version,
      fingerprint: pr.fingerprint,
      // A branch we know nothing about is assumed up to date, so it is never needlessly rebuilt.
      head_status: head_statuses.get(&pr.head_branch).copied().unwrap_or(HeadStatus::UpToDate),
      head_branch: pr.head_branch,
      state: PrState::Open,
    });
    let closed = closed_prs.into_iter().map(|pr| ExistingPr {
      number: PrNumber::new(pr.number),
      version: pr.version,
      fingerprint: pr.fingerprint,
      head_branch: pr.head_branch,
      state: PrState::Closed,
      head_status: HeadStatus::UpToDate,
    });
    let prs = open.chain(closed).collect();
    let state = RepoState { candidates, prs, branches, protected_branches, foreign_branches };
    Ok(Observed { state, base_branch, tips })
  }
}

/// What [`RepoJob::observe`] found.
struct Observed {
  state: RepoState,
  /// The branch pull requests are opened against, `None` on a dry run.
  base_branch: Option<String>,
  /// The tip every doup branch was inspected at, the lease for rebuilding or deleting it. A branch without one
  /// did not exist.
  tips: HashMap<String, String>,
}

/// The outcome of an action that is not carried out.
fn planned(action: &Action) -> ActionOutcome {
  match action {
    Action::Skip { .. } => ActionOutcome::Skipped,
    _ => ActionOutcome::Planned,
  }
}

/// Where the plugins of the repo in `workspace` (a clone or a local checkout) are found: relative module paths in the
/// workspace & package plugins pinned by the `doup.lock` next to its config file. A missing lock file is treated as
/// empty, so only package plugins that need it fail.
fn load_context(file: Option<&DoupRepoConfigFile>, workspace: &Path) -> Result<LoadContext, RepoError> {
  let lock_file = file.and_then(DoupRepoConfigFile::lock_path).unwrap_or_else(|| workspace.join(LOCK_FILE_NAME));
  let lock = DoupLockFile::load(&lock_file).map_err(RepoError::Config)?.unwrap_or_default();
  debug!(path = %lock_file.display(), packages = lock.packages().len(), "loaded lock file");
  Ok(LoadContext {
    search_dirs: vec![workspace.to_path_buf()],
    lock: Arc::new(lock),
    // Relative to the repo, as the clone is temporary & the same file is in the local checkout.
    lock_file: lock_file.strip_prefix(workspace).map(Path::to_path_buf).unwrap_or(lock_file),
  })
}

fn clone_auth(repo: &DoupBotRepo) -> Result<Option<Auth>, RepoError> {
  Ok(match &repo.auth {
    None => None,
    Some(DoupBotRepoAuth::Https(HttpsAuth { user, pass })) => {
      Some(Auth::Https { user: user.clone(), pass: pass.clone() })
    }
    Some(DoupBotRepoAuth::Ssh(SshAuth { key: Some(key), .. })) => Some(Auth::Ssh { key: key.clone() }),
    Some(DoupBotRepoAuth::Ssh(SshAuth { key: None, .. })) => return Err(RepoError::SshKeyNotLoaded),
  })
}

/// Lists every dependency in `workspace`, each with the index of the ecosystem that found it.
async fn discover<P, E: Ecosystem>(
  plugins: &Plugins<P, E>,
  workspace: &Path,
) -> Result<Vec<(usize, Dependency)>, RepoError> {
  let discovered = try_join_all(plugins.ecosystems.iter().enumerate().map(|(index, (ecosystem, plugin))| {
    async move {
      let dependencies = plugin.discover_deps(workspace).await.map_err(|err| RepoError::DiscoverDeps(err.into()))?;
      info!(count = dependencies.len(), "discovered dependencies");
      Ok::<_, RepoError>(dependencies.into_iter().map(move |dependency| (index, dependency)))
    }
    .instrument(info_span!("ecosystem", name = ecosystem.name()))
  }))
  .await?;
  Ok(discovered.into_iter().flatten().collect())
}

/// What [`inspect_branches`] found on `origin`.
struct InspectedBranches {
  default_branch: String,
  /// The doup branches doup may rebuild or delete.
  branches: Vec<String>,
  /// The status of every doup branch.
  head_statuses: HashMap<String, HeadStatus>,
  /// The tip every doup branch was inspected at, the lease for rebuilding or deleting it.
  tips: HashMap<String, String>,
}

impl InspectedBranches {
  fn new(default_branch: String) -> Self {
    Self { default_branch, branches: Vec::new(), head_statuses: HashMap::new(), tips: HashMap::new() }
  }

  /// Records `branch` at `tip`, whose own commits were authored by `authors` (`None` when unknown), returning its
  /// status, see [`classify`].
  fn add(&mut self, branch: &str, tip: &str, authors: Option<&[String]>, behind: bool, identity: &str) -> HeadStatus {
    let (only_doup, head_status) = classify(authors, behind, identity);
    self.head_statuses.insert(branch.to_owned(), head_status);
    self.tips.insert(branch.to_owned(), tip.to_owned());
    if only_doup {
      self.branches.push(branch.to_owned());
    }
    head_status
  }
}

/// Whether only `identity` (doup) authored a branch's own commits, so it may be rebuilt or deleted, & its status.
fn classify(authors: Option<&[String]>, behind: bool, identity: &str) -> (bool, HeadStatus) {
  // A branch with no authors has no commits of its own (eg: it was merged), so it's safe to delete. Unknown authors
  // could be anyone.
  let only_doup = authors.is_some_and(|authors| authors.iter().all(|author| author == identity));
  let head_status = match (only_doup, behind) {
    (false, _) => HeadStatus::ForeignCommits,
    (true, true) => HeadStatus::Behind,
    (true, false) => HeadStatus::UpToDate,
  };
  (only_doup, head_status)
}

/// Lists the doup branches on `origin` that doup may rebuild or delete, along with the status & tip of every doup
/// branch.
///
/// A branch that someone other than doup has committed to is never returned, so it is never deleted, and its
/// status is [`HeadStatus::ForeignCommits`], so it is never rebuilt.
///
/// The platform plugin is asked first, as it can answer for every branch at once. When it doesn't implement
/// `inspect-branches`, every branch is fetched with git instead, into throwaway repos so they can be fetched
/// concurrently (up to `git_permits`) without touching the clone. A real failure of the plugin is not hidden by
/// falling back.
async fn inspect_branches<P: Platform>(
  platform: &P,
  repo: &SharedRepo,
  git_permits: &Semaphore,
) -> Result<InspectedBranches, RepoError> {
  let started = Instant::now();
  let identity = repo.get().identity().email();
  let remote =
    platform.inspect_branches(DOUP_BRANCH_PREFIX).await.map_err(|err| RepoError::InspectBranches(err.into()))?;
  let Some(remote) = remote else {
    debug!("the platform plugin can't inspect branches, inspecting them with git");
    return inspect_branches_with_git(repo.get(), identity, git_permits).await;
  };

  let mut inspected = InspectedBranches::new(remote.default_branch);
  let doup_branches = remote.branches.iter().filter(|branch| branch.name.starts_with(DOUP_BRANCH_PREFIX));
  for branch in doup_branches {
    let comparison = branch.comparison.as_ref();
    let authors = comparison.map(|comparison| comparison.authors.as_slice());
    let behind = comparison.is_some_and(|comparison| comparison.behind);
    let head_status = inspected.add(&branch.name, &branch.tip, authors, behind, identity);
    debug!(branch = %branch.name, ?head_status, "inspected branch");
  }
  let elapsed_ms = started.elapsed().as_millis() as u64;
  info!(count = inspected.tips.len(), elapsed_ms, "inspected branches with the platform plugin");
  Ok(inspected)
}

/// [`inspect_branches`] with git: every tip comes from one listing of `origin`, then each branch is fetched into a
/// throwaway repo, up to `git_permits` at once. Each is logged (& shown as a spinner on a terminal) to show progress.
async fn inspect_branches_with_git(
  cloned: &ClonedRepo,
  identity: &str,
  git_permits: &Semaphore,
) -> Result<InspectedBranches, RepoError> {
  let heads = {
    let _permit = git_permits.acquire().await.ok();
    cloned.remote_heads().await.map_err(|err| RepoError::ListBranches(err.into()))?
  };
  let doup_branches: Vec<&str> = heads.branches().filter(|branch| branch.starts_with(DOUP_BRANCH_PREFIX)).collect();
  let total = doup_branches.len();
  if total > 0 {
    info!(count = total, "inspecting branches with git");
  }

  let done = AtomicUsize::new(0);
  let (heads_ref, done) = (&heads, &done);
  let statuses = try_join_all(doup_branches.into_iter().map(|branch| async move {
    let _permit = git_permits.acquire().await.ok();
    let span = info_span!("branch", name = %branch, indicatif.pb_show = tracing::field::Empty);
    let started = Instant::now();
    let status = match cloned.branch_status_isolated(branch, heads_ref).instrument(span.clone()).await {
      Ok(status) => status,
      // Deleted since it was listed, so there's nothing left to inspect.
      Err(GitError::BranchNotFound { .. }) => return Ok(None),
      Err(source) => return Err(RepoError::InspectBranch { branch: branch.to_owned(), source: source.into() }),
    };
    let progress = done.fetch_add(1, Ordering::Relaxed) + 1;
    let (_, head_status) = classify(Some(status.authors()), status.is_behind(), identity);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let progress = format_args!("{progress}/{total}");
    info!(parent: &span, %progress, ?head_status, elapsed_ms, "inspected branch");
    Ok(Some((branch, status)))
  }))
  .await?;

  let mut inspected = InspectedBranches::new(heads.default_branch.clone());
  for (branch, status) in statuses.into_iter().flatten() {
    // The tip listed, not fetched: should the branch have moved in between, the lease fails rather than letting
    // doup overwrite commits it never vetted.
    if let Some(tip) = heads.branch_tips.get(branch) {
      inspected.add(branch, tip, Some(status.authors()), status.is_behind(), identity);
    }
  }
  Ok(inspected)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn load_context_reads_the_lock_next_to_the_config() {
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path().join("sub");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("doup.yaml"), "platform: { use: doup:github@1 }\necosystems: [{ use: doup:cargo@1 }]\n")
      .unwrap();
    let lock = "version = 1\n[[packages]]\nname = \"doup:github\"\n[[packages.versions]]\nrequirement = \"^1\"\nversion = \"1.0.0\"\ndigest = \"sha256:00\"\nsize = 1\n";
    std::fs::write(dir.join("doup.lock"), lock).unwrap();

    let config = DoupRepoConfigFile::from_file(&dir.join("doup.yaml")).unwrap();
    let context = load_context(Some(&config), workspace.path()).unwrap();
    assert_eq!(context.lock_file, Path::new("sub/doup.lock"));
    assert_eq!(context.lock.packages()[0].name, "doup:github");
    assert_eq!(context.search_dirs, [workspace.path()]);

    // Without a config file, eg: env only, an absent lock is simply empty.
    let context = load_context(None, workspace.path()).unwrap();
    assert_eq!(context.lock_file, Path::new("doup.lock"));
    assert!(context.lock.is_empty());
  }
}
