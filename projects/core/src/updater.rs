//! [`Updater`], the entry point: updates every repo the bot is configured for.

use crate::error::RepoError;
use crate::plugins::{PluginLoader, WasmPlugins};
use crate::repo::RepoJob;
use crate::report::{RepoReport, UpdateReport};
use doup_config::bot::{Concurrency, DoupBotAuth, DoupBotConfigFile, DoupBotRepo, GitBackendKind, RepoEnv};
use doup_config::repo::DoupRepoConfigFile;
use doup_config::resolve::ResolveContext;
use doup_git::{Git, GitCli, GitError, Grit, redact_url, same_repo};
use doup_plugin_host::ProxySettings;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing::{Instrument, info, info_span, warn};

/// Updates the dependencies of a list of repos, opening, updating & closing pull requests as needed.
///
/// ```no_run
/// use doup_config::{bot::DoupBotConfigFile, file::ConfigFile};
/// use doup_core::Updater;
///
/// # async fn run() -> Result<(), doup_config::ConfigError> {
/// let config = DoupBotConfigFile::load(None, None)?.merged;
/// let report = Updater::from_config(&config).dry_run(true).run().await;
/// for repo in report.repos() {
///   for action in repo.actions() {
///     println!("{}: {} ({})", repo.origin(), action.action(), action.action().reason());
///   }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Updater<L = WasmPlugins> {
  git: Git,
  targets: Vec<Target>,
  concurrency: Concurrency,
  /// Which env vars each repo's doup config may reference, see [`Self::repo_env`].
  repo_env: Arc<RepoEnv>,
  /// The secrets & network every repo's plugins are resolved with, see [`Self::resolve_context`].
  resolve: Arc<ResolveContext>,
  /// The bot config's shared auth, only used by [`Self::local`] as every repo given already has it applied.
  shared_auth: Option<DoupBotAuth>,
  dry_run: bool,
  plugins: L,
}

/// A repo to update, & where its doup config comes from.
#[derive(Debug, Clone)]
struct Target {
  repo: DoupBotRepo,
  /// Layered over `DOUP_REPO_*` when loading the repo's config, eg: `DOUP_REPO_0`.
  env_scope: Option<String>,
  /// A local checkout to read the repo's config from, rather than its clone.
  config_dir: Option<PathBuf>,
}

/// The git implementation `kind` names.
pub(crate) fn git_for(kind: GitBackendKind) -> Git {
  match kind {
    GitBackendKind::GitCli => Git::new(GitCli),
    GitBackendKind::Grit => Git::new(Grit),
  }
}

impl Updater<WasmPlugins> {
  /// Updates `repos` using `git`, with the default [`Concurrency`] & WASM plugins.
  ///
  /// The config of each repo is overridden by `DOUP_REPO_*` & `DOUP_REPO_<index>_*` env vars, `<index>` being its
  /// position in `repos`.
  pub fn new(git: Git, repos: Vec<DoupBotRepo>) -> Self {
    let targets = repos
      .into_iter()
      .enumerate()
      .map(|(index, repo)| Target {
        repo,
        env_scope: Some(DoupRepoConfigFile::repo_env_prefix(index)),
        config_dir: None,
      })
      .collect();
    Self {
      git,
      targets,
      concurrency: Concurrency::default(),
      repo_env: Arc::default(),
      resolve: Arc::default(),
      shared_auth: None,
      dry_run: false,
      plugins: WasmPlugins::default(),
    }
  }

  /// Updates the repos in `config`, with its git backend, concurrency, repo env, shared auth, secrets, network & proxy.
  pub fn from_config(config: &DoupBotConfigFile) -> Self {
    let git = git_for(config.git_backend);
    let proxy = ProxySettings::new(config.proxy.image.clone(), config.proxy.cache.options());
    if config.proxy.disabled {
      warn!("the proxy is disabled: plugins get the real secrets & no network rules are enforced");
    }
    Self::new(git, config.repos.clone())
      .concurrency(config.concurrency)
      .repo_env(config.repo_env.clone())
      .shared_auth(config.auth.clone())
      .resolve_context(ResolveContext::from_bot(config))
      .plugins(WasmPlugins::default().with_proxy(proxy))
  }
}

impl<L: PluginLoader> Updater<L> {
  /// When set, works out what to do to every repo without doing any of it.
  /// Repos are still cloned & plugins still run, but nothing is pushed & no pull request is touched.
  pub fn dry_run(mut self, dry_run: bool) -> Self {
    self.dry_run = dry_run;
    self
  }

  pub fn concurrency(mut self, concurrency: Concurrency) -> Self {
    self.concurrency = concurrency;
    self
  }

  /// Which env vars each repo's doup config may reference with `${env:...}`. None by default, as a repo's config is
  /// written by anyone who can commit to it, while the bot's env may hold every repo's secrets.
  pub fn repo_env(mut self, repo_env: RepoEnv) -> Self {
    self.repo_env = Arc::new(repo_env);
    self
  }

  /// The secrets each repo's plugins may reference as `${secret:NAME}` & the network every plugin is denied, from the
  /// bot config. None by default.
  pub fn resolve_context(mut self, context: ResolveContext) -> Self {
    self.resolve = Arc::new(context);
    self
  }

  /// The auth [`Self::local`] clones with when none of the repos given has the local repo's origin, picked for that
  /// origin's kind as with [`DoupBotAuth::for_origin`].
  pub fn shared_auth(mut self, auth: Option<DoupBotAuth>) -> Self {
    self.shared_auth = auth;
    self
  }

  /// Loads plugins with `plugins` rather than as WASM modules.
  pub fn plugins<M: PluginLoader>(self, plugins: M) -> Updater<M> {
    let Self { git, targets, concurrency, repo_env, resolve, shared_auth, dry_run, .. } = self;
    Updater { git, targets, concurrency, repo_env, resolve, shared_auth, dry_run, plugins }
  }

  /// Updates only the repo checked out at, or above, `dir` instead: "local mode".
  ///
  /// The repo's config, lock file & module plugins are read from the checkout as they are, uncommitted changes
  /// included. Everything else, from discovering dependencies to pushing updates, is done in a fresh clone of the
  /// default branch of its `origin` remote, exactly as for any other repo. So the checkout is never changed, & what's
  /// in it besides doup's own files never matters.
  ///
  /// When one of the repos given so far is the same repo, whatever the transport (see [`same_repo`]), it is cloned
  /// from that repo's origin, with its auth & env scope (eg: `DOUP_REPO_0_*`). So a checkout of
  /// `git@github.com:a/b.git` can be updated over HTTPS with a token by giving `https://github.com/a/b.git`.
  /// Otherwise it is cloned from its own origin, with the [`Self::shared_auth`] for it when there is one, else
  /// relying on the user's own git setup (eg: a credential helper or ssh-agent), & only the `DOUP_REPO_*` env vars
  /// apply.
  ///
  /// The repo's config is the user's own checkout, so it may reference any env var, whatever [`Self::repo_env`] says.
  ///
  /// # Errors
  ///
  /// Returns a [`GitError`] when `dir` is not inside a git repo's working tree, or the repo has no `origin` remote.
  pub async fn local(mut self, dir: &Path) -> Result<Self, GitError> {
    let local = self.git.discover_local(dir).await?;
    info!(root = %local.root().display(), origin = %redact_url(local.origin()), "found local repo");
    let configured = self.targets.into_iter().find(|target| same_repo(&target.repo.origin, local.origin()));
    let (repo, env_scope) = match configured {
      Some(Target { repo, env_scope, .. }) => {
        if repo.origin != local.origin() {
          info!(origin = %redact_url(&repo.origin), "cloning the configured origin of the local repo");
        }
        (repo, env_scope)
      }
      None => {
        let auth = self.shared_auth.as_ref().and_then(|auth| auth.for_origin(local.origin()));
        (DoupBotRepo { origin: local.origin().to_owned(), auth }, None)
      }
    };
    self.targets = vec![Target { repo, env_scope, config_dir: Some(local.root().to_path_buf()) }];
    self.repo_env = Arc::new(RepoEnv::AllowAny);
    Ok(self)
  }

  /// Updates every repo, up to [`Concurrency::repos`] at once.
  ///
  /// Never fails as a whole: every error is confined to the repo, dependency or action it hit & recorded
  /// in the report, so one bad repo never stops the others. Must be called within a tokio runtime.
  pub async fn run(self) -> UpdateReport {
    let Self { git, targets, concurrency, repo_env, resolve, dry_run, plugins, .. } = self;
    info!(repos = targets.len(), dry_run, "updating repos");

    let plugins = Arc::new(plugins);
    let repo_permits = Arc::new(Semaphore::new(concurrency.repos.get()));
    let apply_permits = Arc::new(Semaphore::new(concurrency.apply_updates.get()));

    let mut tasks = JoinSet::new();
    let mut jobs = HashMap::new();
    for (index, Target { repo, env_scope, config_dir }) in targets.into_iter().enumerate() {
      let origin = redact_url(&repo.origin);
      let span = info_span!("repo", %origin);
      let job = RepoJob {
        repo,
        env_scope,
        config_dir,
        repo_env: repo_env.clone(),
        resolve: resolve.clone(),
        origin: origin.clone(),
        git: git.clone(),
        plugins: plugins.clone(),
        dry_run,
        plugin_calls: concurrency.plugin_calls,
        git_operations: concurrency.git_operations,
        apply_permits: apply_permits.clone(),
      };
      let repo_permits = repo_permits.clone();
      let task = tasks.spawn(
        async move {
          let _permit = repo_permits.acquire_owned().await.ok();
          job.run().await
        }
        .instrument(span),
      );
      jobs.insert(task.id(), (index, origin));
    }

    let mut reports: Vec<(usize, RepoReport)> = Vec::with_capacity(jobs.len());
    while let Some(joined) = tasks.join_next_with_id().await {
      let id = match &joined {
        Ok((id, _)) => *id,
        Err(err) => err.id(),
      };
      let Some((index, origin)) = jobs.remove(&id) else {
        continue;
      };
      let report = joined.map(|(_, report)| report).unwrap_or_else(|err| {
        let mut report = RepoReport::new(origin);
        report.error = Some(RepoError::Panicked(err));
        report
      });
      reports.push((index, report));
    }
    reports.sort_by_key(|(index, _)| *index);
    let report = UpdateReport { repos: reports.into_iter().map(|(_, report)| report).collect() };
    info!(failed = report.failed_repos().count(), "updated repos");
    report
  }
}
