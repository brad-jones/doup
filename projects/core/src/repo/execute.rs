//! Carries out the [`Action`]s planned for a repo.
//!
//! Pull requests are created & updated first, concurrently, then pull requests are closed, then branches
//! deleted. That way a pull request is never closed before the one replacing it is open, and a branch is
//! only deleted once its pull request is closed.

use super::{Plugins, SharedRepo};
use crate::content;
use crate::error::ActionError;
use crate::plugins::{Ecosystem, Platform};
use crate::reconcile::{Action, CloseReason, DeleteReason, PlannedUpdate, PrNumber, TargetKind, UpdateReason};
use crate::report::{ActionOutcome, ActionReport};
use doup_plugin_host::ecosystem_plugin::ReleaseNote;
use futures::future::join_all;
use std::collections::{HashMap, HashSet};
use tokio::sync::{OnceCell, Semaphore};
use tracing::{Instrument, debug, error, info, info_span, warn};

/// Identifies a dependency's release notes: its ecosystem plugin, name, registry & the version fetched up to.
type NotesKey = (String, String, Option<String>, String);

/// Bounds how much of each kind of work runs at once.
#[derive(Clone, Copy)]
pub(super) struct Permits<'a> {
  /// This repo's concurrent plugin calls.
  pub(super) plugins: &'a Semaphore,
  /// The concurrent `apply_updates` calls of every repo.
  pub(super) apply: &'a Semaphore,
  /// This repo's concurrent git operations that reach `origin`, ie: pushes & branch deletions.
  pub(super) git: &'a Semaphore,
}

pub(super) struct Executor<'a, P, E> {
  repo: &'a SharedRepo,
  plugins: &'a Plugins<P, E>,
  base_branch: &'a str,
  /// The tip every doup branch was inspected at, the lease for rebuilding or deleting it.
  tips: &'a HashMap<String, String>,
  permits: Permits<'a>,
  /// Release notes are fetched at most once per dependency, by whichever of its pull requests gets there first.
  notes: HashMap<NotesKey, OnceCell<Option<Vec<ReleaseNote>>>>,
}

impl<'a, P: Platform, E: Ecosystem> Executor<'a, P, E> {
  pub(super) fn new(
    repo: &'a SharedRepo,
    plugins: &'a Plugins<P, E>,
    base_branch: &'a str,
    tips: &'a HashMap<String, String>,
    permits: Permits<'a>,
    actions: &[Action],
  ) -> Self {
    let notes =
      actions.iter().filter_map(Action::pushes_update).map(|update| (notes_key(update), OnceCell::new())).collect();
    Self { repo, plugins, base_branch, tips, permits, notes }
  }

  /// Carries out `actions`, returning each with its outcome, in the order given.
  pub(super) async fn run(&self, actions: Vec<Action>) -> Vec<ActionReport> {
    let mut outcomes: Vec<Option<ActionOutcome>> = actions.iter().map(|_| None).collect();

    let pushes = actions.iter().enumerate().filter_map(|(index, action)| {
      let push = match action {
        Action::CreatePr { update, .. } => self.push_pr(update, None, None),
        Action::UpdatePr { number, update, reason } => self.push_pr(update, Some(*number), Some(reason)),
        _ => return None,
      };
      Some(indexed(index, self.report(push).instrument(span(action))))
    });
    for (index, outcome) in join_all(pushes).await {
      outcomes[index] = Some(outcome);
    }

    let closes = actions.iter().enumerate().filter_map(|(index, action)| match action {
      Action::ClosePr { number, reason, .. } => {
        Some(indexed(index, self.report(self.close_pr(*number, reason)).instrument(span(action))))
      }
      _ => None,
    });
    let mut failed_closes = HashSet::new();
    for (index, outcome) in join_all(closes).await {
      if outcome.is_failure()
        && let Action::ClosePr { number, .. } = &actions[index]
      {
        failed_closes.insert(*number);
      }
      outcomes[index] = Some(outcome);
    }

    // Concurrently, as nothing but the push of each deletion reaches the clone's remote.
    let failed_closes = &failed_closes;
    let deletes = actions.iter().enumerate().filter_map(|(index, action)| {
      let Action::DeleteBranch { branch, reason } = action else {
        return None;
      };
      let delete = async move {
        match reason {
          // Deleting the branch would close the pull request without the comment explaining why.
          DeleteReason::PrClosing { number } if failed_closes.contains(number) => {
            warn!(%branch, "not deleting the branch, as closing its pull request failed");
            ActionOutcome::NotAttempted
          }
          _ => self.report(self.delete_branch(branch)).await,
        }
      };
      Some(indexed(index, delete.instrument(span(action))))
    });
    for (index, outcome) in join_all(deletes).await {
      outcomes[index] = Some(outcome);
    }

    actions
      .into_iter()
      .zip(outcomes)
      .map(|(action, outcome)| ActionReport { outcome: outcome.unwrap_or(ActionOutcome::Skipped), action })
      .collect()
  }

  /// Turns the result of an action into its outcome, logging it.
  async fn report(&self, action: impl Future<Output = Result<Option<String>, ActionError>>) -> ActionOutcome {
    match action.await {
      Ok(url) => {
        info!(url = url.as_deref().unwrap_or_default(), "done");
        ActionOutcome::Done { url }
      }
      Err(err) => {
        error!(error = &err as &dyn std::error::Error, "failed");
        ActionOutcome::Failed(err)
      }
    }
  }

  /// Builds `update` on its branch, then opens a pull request for it, or updates `existing`.
  async fn push_pr(
    &self,
    update: &PlannedUpdate,
    existing: Option<PrNumber>,
    reason: Option<&UpdateReason>,
  ) -> Result<Option<String>, ActionError> {
    let ecosystem = self.ecosystem(update)?;
    let branch = update.branch();
    let (notes, pushed) =
      tokio::join!(self.release_notes(ecosystem, update), self.push_branch(ecosystem, update, &branch));
    pushed?;

    let content = content::pr_content(self.base_branch, update, notes.as_deref(), reason);
    let _permit = self.permits.plugins.acquire().await.ok();
    let platform = &self.plugins.platform;
    let pr = match existing {
      None => platform.create_pr(&branch, &content).await.map_err(|err| ActionError::CreatePr(err.into()))?,
      Some(number) => platform
        .update_pr(number.get(), &content)
        .await
        .map_err(|source| ActionError::UpdatePr { number, source: source.into() })?,
    };
    Ok(Some(pr.url))
  }

  /// Applies `update` to a fresh checkout of the default branch, commits it to `branch` & pushes it to `origin`.
  ///
  /// Only the local steps (adding the worktree, committing & removing it) take the clone's lock, see
  /// [`SharedRepo`]. The push, the only step to reach `origin`, takes a git permit instead.
  async fn push_branch(&self, ecosystem: &E, update: &PlannedUpdate, branch: &str) -> Result<(), ActionError> {
    let checkout = |source| ActionError::Checkout { branch: branch.to_string(), source: Box::new(source) };
    // The branch is always rebuilt from the default branch, so it is force pushed, even for a new pull request: the
    // branch may already exist on `origin` (eg: that of a closed pull request, or a previous run pushed it but failed
    // to open the pull request), and a fast-forward only push would be rejected. The lease, the tip the branch was
    // inspected at (or that it didn't exist), stops us clobbering anything pushed since it was vetted.
    let lease = self.tips.get(branch).map(String::as_str);
    let worktree = self.repo.locked(self.repo.get().worktree_add_at(branch, lease)).await.map_err(checkout)?;

    {
      let _permit = self.permits.apply.acquire().await.ok();
      debug!(path = %worktree.path().display(), "applying the update");
      let (dependency, version) = (&update.dependency, &update.target.version);
      ecosystem
        .apply_updates(worktree.path(), dependency, version)
        .await
        .map_err(|err| ActionError::ApplyUpdate(err.into()))?;
    }

    let message = content::commit_message(update);
    self.repo.locked(worktree.commit(&message)).await.map_err(|err| ActionError::Commit(err.into()))?;
    {
      let _permit = self.permits.git.acquire().await.ok();
      let pushed = worktree.push_force().await;
      pushed.map_err(|source| ActionError::Push { branch: branch.to_string(), source: source.into() })?;
    }
    debug!("pushed the update");

    // Everything that matters has been pushed, and the worktree is cleaned up with the clone regardless.
    if let Err(err) = self.repo.locked(worktree.remove()).await {
      warn!(error = &err as &dyn std::error::Error, "failed to remove the worktree");
    }
    Ok(())
  }

  /// The release notes of `update`'s dependency, `None` when they could not be fetched.
  async fn release_notes(&self, ecosystem: &E, update: &PlannedUpdate) -> &Option<Vec<ReleaseNote>> {
    static NONE: Option<Vec<ReleaseNote>> = None;
    let key = notes_key(update);
    let Some(cell) = self.notes.get(&key) else {
      return &NONE;
    };
    cell
      .get_or_init(|| async {
        let _permit = self.permits.plugins.acquire().await.ok();
        match ecosystem.fetch_release_notes(&update.dependency, &key.3).await {
          Ok(notes) => {
            debug!(count = notes.len(), "fetched release notes");
            Some(notes)
          }
          Err(err) => {
            warn!(error = &err as &dyn std::error::Error, "failed to fetch release notes, carrying on without them");
            None
          }
        }
      })
      .await
  }

  async fn close_pr(&self, number: PrNumber, reason: &CloseReason) -> Result<Option<String>, ActionError> {
    let comment = content::close_comment(reason);
    let _permit = self.permits.plugins.acquire().await.ok();
    let pr = self
      .plugins
      .platform
      .close_pr(number.get(), Some(&comment))
      .await
      .map_err(|source| ActionError::ClosePr { number, source: source.into() })?;
    Ok(Some(pr.url))
  }

  /// Deletes `branch` on `origin`, as long as it's still at the tip it was inspected at.
  ///
  /// Not under the clone's lock: inspecting never fetches into the clone, so it has no tracking ref for `branch`
  /// to delete & the deletion never writes to it.
  async fn delete_branch(&self, branch: &str) -> Result<Option<String>, ActionError> {
    let _permit = self.permits.git.acquire().await.ok();
    let cloned = self.repo.get();
    let deleted = match self.tips.get(branch) {
      Some(lease) => cloned.delete_remote_branch_at(branch, lease).await,
      // Only inspected branches are ever deleted, but should that change, look the lease up instead.
      None => self.repo.locked(cloned.delete_remote_branch(branch)).await,
    };
    deleted.map_err(|source| ActionError::DeleteBranch { branch: branch.to_string(), source: source.into() })?;
    Ok(None)
  }

  fn ecosystem(&self, update: &PlannedUpdate) -> Result<&E, ActionError> {
    let found = self.plugins.ecosystems.iter().find(|(plugin, _)| *plugin == update.ecosystem);
    found
      .map(|(_, plugin)| plugin)
      .ok_or_else(|| ActionError::UnknownEcosystem { plugin: update.ecosystem.plugin.clone() })
  }
}

/// The key of `update`'s release notes. Both of a dependency's updates share notes fetched up to the newest of them,
/// each then only shows those up to its own target.
fn notes_key(update: &PlannedUpdate) -> NotesKey {
  let to = match &update.companion {
    Some(companion) if companion.kind == TargetKind::Latest => &companion.version,
    _ => &update.target.version,
  };
  let dependency = &update.dependency;
  (update.ecosystem.plugin.clone(), dependency.name.clone(), dependency.registry.clone(), to.clone())
}

fn span(action: &Action) -> tracing::Span {
  info_span!("action", %action)
}

/// Pairs the output of `future` with `index`.
async fn indexed<F: Future>(index: usize, future: F) -> (usize, F::Output) {
  (index, future.await)
}
