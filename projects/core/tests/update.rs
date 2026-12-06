//! Runs [`doup_core::Updater`] end to end against real git remotes on disk, with fake plugins, using every git
//! backend.

mod support;

use doup_core::reconcile::{CloseReason, CreateReason, DeleteReason, DoupChange, SkipReason, UpdateReason};
use doup_core::{Action, ActionOutcome, RepoError, RepoReport, UpdateReport, Updater};
use doup_git::UpdateBranch;
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::*;

fn branch(name: &str, latest: bool) -> String {
  UpdateBranch::new(&plugin(ECOSYSTEM), &dependency(name, "0.0.0"), latest).to_string()
}

fn summary(repo: &RepoReport) -> Vec<String> {
  repo.actions().iter().map(|report| format!("{} => {:?}", report.action(), report.outcome())).collect()
}

fn only_repo(report: &UpdateReport) -> &RepoReport {
  assert_eq!(report.repos().len(), 1);
  &report.repos()[0]
}

fn assert_success(report: &UpdateReport) {
  for repo in report.repos() {
    assert!(
      repo.is_success(),
      "{}: {:?} {:?} {:#?}",
      repo.origin(),
      repo.error(),
      repo.dependency_errors(),
      summary(repo)
    );
  }
}

/// Every test, run with `$backend`.
macro_rules! update_tests {
  ($backend:expr) => {
    use super::*;

    fn updater(repos: Vec<doup_config::bot::DoupBotRepo>, plugins: &FakePlugins) -> Updater<FakePlugins> {
      support::updater(doup_git::Git::new($backend), repos, plugins)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn opens_a_pull_request_per_update_then_leaves_them_be() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", Some("2.0.0")));
      *ecosystem.notes.lock().unwrap() = vec![note("1.1.0"), note("2.0.0")];

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      let actions = only_repo(&report).actions();
      assert!(actions.iter().all(|a| matches!(a.action(), Action::CreatePr { reason: CreateReason::NoExistingPr, .. })));
      assert!(actions.iter().all(|a| matches!(a.outcome(), ActionOutcome::Done { url: Some(_) })));

      let next = platform.open_pr(&branch("serde", false));
      assert_eq!(next.title, "chore(doup): update serde from 1.0.0 to 1.1.0");
      assert_eq!((next.version.as_str(), next.base_branch.as_str()), ("1.1.0", "main"));
      assert!(next.body.contains("<summary>1.1.0</summary>") && !next.body.contains("<summary>2.0.0</summary>"));
      let latest = platform.open_pr(&branch("serde", true));
      assert!(latest.body.contains("[!WARNING]") && latest.body.contains("<summary>2.0.0</summary>"));
      // Fetched once, up to the newest version, for both pull requests.
      assert_eq!(*ecosystem.fetched_notes.lock().unwrap(), [("serde".to_string(), "2.0.0".to_string())]);

      assert_eq!(remote.file(&branch("serde", false), "serde.version").as_deref(), Some("1.1.0"));
      assert_eq!(remote.file(&branch("serde", true), "serde.version").as_deref(), Some("2.0.0"));
      assert!(remote.contains(&branch("serde", false), "main"));

      let tips = (remote.tip(&branch("serde", false)), remote.tip(&branch("serde", true)));
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      let actions = only_repo(&report).actions();
      assert!(
        actions.iter().all(|a| matches!(a.action(), Action::Skip { reason: SkipReason::AlreadyProposed { .. }, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert_eq!(platform.prs().len(), 2);
      assert_eq!((remote.tip(&branch("serde", false)), remote.tip(&branch("serde", true))), tips);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dry_run_plans_every_repo_but_changes_nothing() {
      let (first, second) = (Remote::new(), Remote::new());
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      ecosystem.set("tokio", "1.0.0", versions("1.2.0", None));

      let report = updater(vec![first.bot_repo(), second.bot_repo()], &plugins).dry_run(true).run().await;
      assert_success(&report);
      assert_eq!(report.repos().len(), 2, "every repo is planned, not just the first");
      for repo in report.repos() {
        assert_eq!(repo.actions().len(), 2, "{:#?}", summary(repo));
        assert!(repo.actions().iter().all(|a| matches!(a.outcome(), ActionOutcome::Planned)));
      }
      assert!(platform.prs().is_empty());
      assert_eq!(first.branches(), ["main"]);
      assert_eq!(second.branches(), ["main"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failing_repo_does_not_stop_the_others() {
      let good = Remote::new();
      let bad_plugin = Remote::with_plugins("./missing.wasm", ECOSYSTEM);
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      let missing = doup_config::bot::DoupBotRepo { origin: "file:///does/not/exist.git".into(), auth: None };

      let repos = vec![bad_plugin.bot_repo(), missing, good.bot_repo()];
      let report = updater(repos, &plugins).run().await;

      let [bad_plugin_report, missing_report, good_report] = report.repos() else { panic!("{report:#?}") };
      assert!(matches!(bad_plugin_report.error(), Some(RepoError::LoadPlatform(_))), "{bad_plugin_report:?}");
      assert!(matches!(missing_report.error(), Some(RepoError::Clone(_))), "{missing_report:?}");
      assert!(good_report.is_success(), "{good_report:?}");
      assert_eq!(report.failed_repos().count(), 2);
      assert_eq!(platform.open_prs().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_lookup_leaves_the_dependencys_pull_requests_alone() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      ecosystem.set("tokio", "1.0.0", versions("1.2.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_eq!(platform.open_prs().len(), 2);

      ecosystem.fail_lookup("serde");
      ecosystem.set("tokio", "1.0.0", versions("1.3.0", None));
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      let repo = only_repo(&report);
      assert!(!repo.is_success());
      assert_eq!(repo.dependency_errors().len(), 1);
      assert!(repo.dependency_errors()[0].to_string().contains("'serde'"));
      // The other dependency is still updated.
      assert!(
        matches!(&repo.actions()[..], [a] if matches!(a.action(), Action::UpdatePr { reason: UpdateReason::NewerVersion { .. }, .. })),
        "{:#?}",
        summary(repo)
      );
      assert_eq!(platform.open_prs().len(), 2);
      assert!(remote.tip(&branch("serde", false)).is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closes_pull_requests_that_are_no_longer_needed_and_deletes_their_branches() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      ecosystem.set("tokio", "1.0.0", versions("1.2.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;

      ecosystem.set("serde", "1.1.0", None);
      ecosystem.remove("tokio");
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      let summary = summary(only_repo(&report));
      assert_eq!(summary.len(), 4, "{summary:#?}");

      let serde = platform.pr(1);
      assert!(!serde.open);
      assert!(serde.comments[0].starts_with(&CloseReason::UpToDate.to_string()), "{:?}", serde.comments);
      let tokio = platform.pr(2);
      assert!(tokio.comments[0].starts_with(&CloseReason::DependencyNotFound.to_string()), "{:?}", tokio.comments);
      assert_eq!(remote.branches(), ["main"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_branch_is_kept_when_closing_its_pull_request_fails() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;

      ecosystem.set("serde", "1.1.0", None);
      platform.fail_close.lock().unwrap().insert(1);
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      let repo = only_repo(&report);
      assert!(
        matches!(&repo.actions()[..], [close, delete]
          if matches!(close.outcome(), ActionOutcome::Failed(_)) && matches!(delete.outcome(), ActionOutcome::NotAttempted)),
        "{:#?}",
        summary(repo)
      );
      assert!(!report.is_success());
      assert!(platform.pr(1).open);
      assert!(remote.tip(&branch("serde", false)).is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rebuilds_a_pull_request_that_has_fallen_behind() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;

      remote.commit("main", "dev@example.com", "README", "moved on");
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::UpdatePr { reason: UpdateReason::BehindDefaultBranch, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert!(remote.contains(&branch("serde", false), "main"));
      assert!(platform.pr(1).body.contains(&UpdateReason::BehindDefaultBranch.to_string()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rebuilds_a_pull_request_when_a_plugin_changes() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      *ecosystem.digest.lock().unwrap() = "sha256:11111111";
      updater(vec![remote.bot_repo()], &plugins).run().await;
      let built_with = platform.pr(1).fingerprint;
      assert!(!built_with.is_empty());

      *ecosystem.digest.lock().unwrap() = "sha256:22222222";
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      let reason = UpdateReason::DoupChanged { changes: vec![DoupChange::EcosystemPlugin] };
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::UpdatePr { reason: r, .. } if *r == reason)),
        "{:#?}",
        summary(only_repo(&report))
      );
      let serde = platform.pr(1);
      assert_ne!(serde.fingerprint, built_with);
      assert!(serde.body.contains(&reason.to_string()), "{}", serde.body);

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::Skip { reason: SkipReason::AlreadyProposed { .. }, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rebuilds_a_pull_request_when_a_plugins_config_changes() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;

      let config = format!("platform:\n  use: {PLATFORM}\necosystems:\n  - use: {ECOSYSTEM}\n    with:\n      x: 1\n");
      remote.commit("main", "dev@example.com", "doup.yaml", &config);
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      // Also behind the default branch, but doup changing says more about why it was rebuilt.
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::UpdatePr {
          reason: UpdateReason::DoupChanged { changes }, ..
        } if changes == &[DoupChange::EcosystemConfig])),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert!(remote.contains(&branch("serde", false), "main"));
      assert_eq!(platform.open_prs().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn never_rebuilds_a_branch_someone_else_has_pushed_to() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;

      let serde = branch("serde", false);
      remote.commit(&serde, "someone@example.com", "fix.txt", "a fix");
      let tip = remote.tip(&serde);
      ecosystem.set("serde", "1.0.0", versions("1.2.0", None));
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::Skip { reason: SkipReason::ForeignCommits { .. }, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert_eq!(remote.tip(&serde), tip);
      assert_eq!(platform.pr(1).version, "1.1.0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn never_pushes_over_someones_work_on_the_branch_of_a_closed_pull_request() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;
      platform.prs.lock().unwrap()[0].open = false;

      let serde = branch("serde", false);
      remote.commit(&serde, "someone@example.com", "fix.txt", "a fix");
      let tip = remote.tip(&serde);
      ecosystem.set("serde", "1.0.0", versions("1.2.0", None));
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::Skip { reason: SkipReason::ForeignBranch, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert_eq!(remote.tip(&serde), tip);
      assert_eq!(platform.prs().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_pull_request_ignores_its_version_and_its_branch_is_cleaned_up() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      updater(vec![remote.bot_repo()], &plugins).run().await;
      platform.prs.lock().unwrap()[0].open = false;

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(
        matches!(&only_repo(&report).actions()[..], [skip, delete]
          if matches!(skip.action(), Action::Skip { reason: SkipReason::PreviouslyClosed { .. }, .. })
          && matches!(delete.action(), Action::DeleteBranch { reason: DeleteReason::PrClosed { .. }, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert_eq!(remote.branches(), ["main"]);

      // A newer version gets a new pull request, on the same branch name.
      ecosystem.set("serde", "1.0.0", versions("1.2.0", None));
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(matches!(
        only_repo(&report).actions()[0].action(),
        Action::CreatePr { reason: CreateReason::PreviousPrClosed { .. }, .. }
      ));
      assert_eq!(platform.open_pr(&branch("serde", false)).version, "1.2.0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn deletes_a_merged_doup_branch_without_commits_of_its_own() {
      let remote = Remote::new();
      let (plugins, _platform, _ecosystem) = FakePlugins::single();
      let merged = "doup/eco/next/merged-1234";
      remote.branch_at(merged, "main");
      remote.commit("main", "dev@example.com", "README", "moved on");

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(
        matches!(&only_repo(&report).actions()[..], [a] if matches!(a.action(), Action::DeleteBranch { reason: DeleteReason::Orphaned, .. })),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert_eq!(remote.branches(), ["main"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn inspects_branches_with_the_platform_when_it_can() {
      let remote = std::sync::Arc::new(Remote::new());
      let (plugins, platform, ecosystem) = FakePlugins::single();
      let inspected = remote.clone();
      platform.inspect_with(move |prefix| Ok(inspected.inspect_branches(prefix)));
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      assert_success(&updater(vec![remote.bot_repo()], &plugins).run().await);

      let (merged, foreign) = ("doup/eco/next/merged-1234", "doup/eco/next/foreign-1234");
      remote.branch_at(merged, "main");
      remote.commit(foreign, "someone@example.com", "fix.txt", "a fix");
      remote.commit("main", "dev@example.com", "README", "moved on");
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(
        matches!(&only_repo(&report).actions()[..], [update, delete]
          if matches!(update.action(), Action::UpdatePr { reason: UpdateReason::BehindDefaultBranch, .. })
          && matches!(delete.action(), Action::DeleteBranch { branch, reason: DeleteReason::Orphaned } if branch == merged)),
        "{:#?}",
        summary(only_repo(&report))
      );
      assert!(remote.contains(&branch("serde", false), "main"));
      assert_eq!(remote.branches(), [foreign, branch("serde", false).as_str(), "main"]);
      assert_eq!(platform.inspected.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn trusts_the_platforms_inspection_over_git() {
      let remote = std::sync::Arc::new(Remote::new());
      let (plugins, platform, _ecosystem) = FakePlugins::single();
      // Git would find no commits of its own on it, so delete it.
      let merged = "doup/eco/next/merged-1234";
      remote.branch_at(merged, "main");
      let inspected = remote.clone();
      platform.inspect_with(move |prefix| {
        let mut branches = inspected.inspect_branches(prefix);
        branches.branches[0].comparison.as_mut().unwrap().authors = vec!["someone@example.com".to_string()];
        Ok(branches)
      });

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert_success(&report);
      assert!(only_repo(&report).actions().is_empty(), "{:#?}", summary(only_repo(&report)));
      assert!(remote.tip(merged).is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failing_platform_inspection_fails_the_repo_rather_than_falling_back() {
      let remote = Remote::new();
      let (plugins, platform, ecosystem) = FakePlugins::single();
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));
      platform.inspect_with(|_| Err(doup_plugin_host::PluginError::NoCacheDir));

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      let repo = only_repo(&report);
      assert!(matches!(repo.error(), Some(RepoError::InspectBranches(_))), "{:?}", repo.error());
      assert!(platform.prs().is_empty());
      assert_eq!(remote.branches(), ["main"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn never_deletes_a_branch_pushed_to_since_it_was_inspected() {
      let remote = std::sync::Arc::new(Remote::new());
      let (plugins, platform, _ecosystem) = FakePlugins::single();
      let merged = "doup/eco/next/merged-1234";
      remote.branch_at(merged, "main");
      let inspected = remote.inspect_branches("doup/");
      // Someone pushes to it after doup inspected it.
      remote.commit(merged, "someone@example.com", "fix.txt", "a fix");
      let tip = remote.tip(merged);
      platform.inspect_with(move |_| Ok(inspected.clone()));

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      let repo = only_repo(&report);
      assert!(
        matches!(&repo.actions()[..], [delete]
          if matches!(delete.action(), Action::DeleteBranch { .. }) && matches!(delete.outcome(), ActionOutcome::Failed(_))),
        "{:#?}",
        summary(repo)
      );
      assert_eq!(remote.tip(merged), tip);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn applying_updates_is_limited_across_every_repo() {
      let (first, second) = (Remote::new(), Remote::with_plugins("./other-platform.wasm", ECOSYSTEM));
      let (mut plugins, platform, ecosystem) = FakePlugins::single();
      let other_platform = std::sync::Arc::new(FakePlatform::default());
      plugins.platforms.insert("./other-platform.wasm".to_string(), other_platform.clone());
      *ecosystem.apply_delay.lock().unwrap() = Duration::from_millis(100);
      for name in ["a", "b", "c"] {
        ecosystem.set(name, "1.0.0", versions("1.1.0", None));
      }

      let report =
        updater(vec![first.bot_repo(), second.bot_repo()], &plugins).concurrency(concurrency(2, 4, 2)).run().await;
      assert_success(&report);
      assert_eq!((platform.open_prs().len(), other_platform.open_prs().len()), (3, 3));
      assert_eq!(ecosystem.max_concurrent_applies.load(Ordering::SeqCst), 2);
    }

    fn canonical(path: &std::path::Path) -> std::path::PathBuf {
      std::fs::canonicalize(path).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_mode_uses_the_checkouts_config_but_updates_a_clean_clone() {
      let remote = Remote::new();
      let local = remote.checkout();
      // Only in the checkout: an unpushed commit, an uncommitted config naming another ecosystem & a stray file.
      remote.git(&["-C", "local", "commit", "-q", "--allow-empty", "-m", "unpushed"]);
      let head = remote.git(&["-C", "local", "rev-parse", "HEAD"]);
      let config = format!("platform:\n  use: {PLATFORM}\necosystems:\n  - use: ./local.wasm\n");
      std::fs::write(local.join("doup.yaml"), config).unwrap();
      std::fs::write(local.join("stray.txt"), "stray").unwrap();
      let sub = local.join("a/b");
      std::fs::create_dir_all(&sub).unwrap();

      let (mut plugins, platform, _) = FakePlugins::single();
      let ecosystem = std::sync::Arc::new(FakeEcosystem::default());
      plugins.ecosystems.insert("./local.wasm".to_string(), ecosystem.clone());
      ecosystem.set("serde", "1.0.0", versions("1.1.0", None));

      let report = updater(Vec::new(), &plugins).local(&sub).await.unwrap().run().await;
      assert_success(&report);
      assert_eq!(only_repo(&report).origin(), remote.url);
      let contexts = plugins.contexts.lock().unwrap().clone();
      let search_dirs: Vec<_> = contexts.iter().flat_map(|context| &context.search_dirs).map(|d| canonical(d)).collect();
      assert_eq!(search_dirs, [canonical(&local)], "module plugins are found in the checkout");

      let prs = platform.open_prs();
      assert_eq!(prs.len(), 1);
      let head_branch = &prs[0].head_branch;
      assert_eq!(remote.file(head_branch, "serde.version").as_deref(), Some("1.1.0"));
      assert!(remote.contains(head_branch, "main"));
      assert_eq!(remote.file(head_branch, "stray.txt"), None);
      assert_eq!(remote.file(head_branch, "doup.yaml"), remote.file("main", "doup.yaml"));

      // The checkout is left exactly as it was.
      assert_eq!(remote.git(&["-C", "local", "rev-parse", "HEAD"]), head);
      assert_eq!(remote.git(&["-C", "local", "branch", "--list", "doup/*"]), "");
      assert_eq!(remote.git(&["-C", "local", "status", "--porcelain"]), " M doup.yaml\n?? stray.txt\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_mode_uses_the_auth_of_a_repo_with_the_same_origin() {
      let remote = Remote::new();
      let local = remote.checkout();
      let (plugins, ..) = FakePlugins::single();
      let auth = doup_config::bot::DoupBotRepoAuth::Https(doup_config::bot::HttpsAuth { user: "u".into(), pass: "p".into() });
      let other = doup_config::bot::DoupBotRepo { origin: "https://example.com/a/b.git".into(), auth: Some(auth) };

      // Https auth can't be used with a file:// origin, so the clone only fails when the auth is picked up.
      let report = updater(vec![other.clone()], &plugins).local(&local).await.unwrap().run().await;
      assert_success(&report);
      let matching = doup_config::bot::DoupBotRepo { origin: remote.url.clone(), ..other.clone() };
      let report = updater(vec![other, matching], &plugins).local(&local).await.unwrap().run().await;
      assert_eq!(report.repos().len(), 1);
      let err = only_repo(&report).error();
      assert!(matches!(err, Some(RepoError::Clone(err)) if matches!(**err, doup_git::GitError::AuthMismatch { .. })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_mode_clones_the_configured_origin_of_the_same_repo_over_another_transport() {
      let remote = Remote::new();
      let local = remote.checkout();
      remote.git(&["-C", "local", "remote", "set-url", "origin", "git@doup.invalid:a/b.git"]);
      let (plugins, ..) = FakePlugins::single();
      let auth = doup_config::bot::DoupBotRepoAuth::Https(doup_config::bot::HttpsAuth { user: "u".into(), pass: "p".into() });
      let https = doup_config::bot::DoupBotRepo { origin: "https://doup.invalid/a/b".into(), auth: Some(auth) };

      let report = updater(vec![https], &plugins).local(&local).await.unwrap().run().await;
      assert_eq!(only_repo(&report).origin(), "https://doup.invalid/a/b");
      assert!(matches!(only_repo(&report).error(), Some(RepoError::Clone(_))), "{report:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_mode_falls_back_to_the_shared_auth_for_its_origin() {
      use doup_config::bot::{DoupBotAuth, HttpsAuth, SshAuth};
      let remote = Remote::new();
      let local = remote.checkout();
      let (plugins, ..) = FakePlugins::single();
      let https = HttpsAuth { user: "u".into(), pass: "p".into() };
      let ssh = SshAuth { key: Some("k".into()), key_path: None };

      // Only auth for another kind of origin, so none is used.
      let shared = DoupBotAuth { https: Some(https), ssh: None };
      let report = updater(Vec::new(), &plugins).shared_auth(Some(shared)).local(&local).await.unwrap().run().await;
      assert_success(&report);

      // Ssh auth can't be used with a file:// origin, so the clone only fails when the auth is picked up.
      let shared = DoupBotAuth { https: None, ssh: Some(ssh) };
      let report = updater(Vec::new(), &plugins).shared_auth(Some(shared)).local(&local).await.unwrap().run().await;
      let err = only_repo(&report).error();
      assert!(matches!(err, Some(RepoError::Clone(err)) if matches!(**err, doup_git::GitError::AuthMismatch { .. })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn repo_configs_may_only_reference_the_env_vars_the_bot_allows() {
      use doup_config::ConfigError;
      let remote = Remote::new();
      let config = format!(
        "with:\n  token: ${{env:DOUP_TEST_UNSET}}\nplatform:\n  use: {PLATFORM}\necosystems:\n  - use: {ECOSYSTEM}\n"
      );
      remote.commit("main", "dev@example.com", "doup.yaml", &config);
      let (plugins, ..) = FakePlugins::single();
      let not_allowed = |report: &UpdateReport| {
        matches!(only_repo(report).error(), Some(RepoError::Config(ConfigError::EnvVarNotAllowed { .. })))
      };
      let unset = |report: &UpdateReport| {
        matches!(only_repo(report).error(), Some(RepoError::Config(ConfigError::UnsetEnvVar { .. })))
      };

      // A var that is not allowed is never read, so it fails whether it is set or not.
      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      assert!(not_allowed(&report), "{report:?}");

      // Once allowed it is read, & as it is unset, fails on that instead.
      let allow = doup_config::bot::RepoEnv::Allow(["DOUP_TEST_UNSET".to_string()].into());
      let report = updater(vec![remote.bot_repo()], &plugins).repo_env(allow).run().await;
      assert!(unset(&report), "{report:?}");

      // The checkout in local mode is the user's own, so may reference any var.
      let local = remote.checkout();
      let report = updater(Vec::new(), &plugins).local(&local).await.unwrap().run().await;
      assert!(unset(&report), "{report:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plugins_only_ever_see_placeholders_for_the_bots_secrets() {
      use doup_config::ConfigError;
      use doup_config::network::{BotSecret, SecretSource};
      use doup_config::resolve::ResolveContext;
      let remote = Remote::new();
      let config = format!(
        "with:\n  token: ${{secret:github_token}}\nplatform:\n  use: {PLATFORM}\necosystems:\n  - use: {ECOSYSTEM}\n"
      );
      remote.commit("main", "dev@example.com", "doup.yaml", &config);
      let (plugins, ..) = FakePlugins::single();

      let report = updater(vec![remote.bot_repo()], &plugins).run().await;
      let err = only_repo(&report).error();
      assert!(matches!(err, Some(RepoError::Config(ConfigError::UnknownSecret { .. }))), "{report:?}");

      let secret = BotSecret { source: SecretSource::Value("ghp_real".into()), hosts: vec!["api.github.com".into()] };
      let context = ResolveContext {
        secrets: [("github_token".to_string(), secret)].into(),
        allow: vec!["*.example.com".into()],
        deny: vec!["169.254.169.254".into()],
        proxy_disabled: false,
      };
      let report = updater(vec![remote.bot_repo()], &plugins).resolve_context(context).run().await;
      assert_success(&report);
      let resolved = plugins.resolved.lock().unwrap().clone();
      assert_eq!(resolved.len(), 2);
      let placeholders: Vec<_> = resolved.iter().map(|plugin| plugin.secrets[0].placeholder.clone()).collect();
      for plugin in &resolved {
        let token = plugin.plugin.with.as_ref().unwrap()["token"].as_str().unwrap();
        assert!(token.starts_with("doup_") && token != "ghp_real", "{token}");
        assert_eq!(plugin.secrets[0].source, SecretSource::Value("ghp_real".into()));
        assert_eq!(plugin.network.proxied().unwrap().deny, ["169.254.169.254"]);
        assert_eq!(plugin.network.proxied().unwrap().bot_allow, ["*.example.com"]);
      }
      // Every plugin gets placeholders of its own.
      assert_ne!(placeholders[0], placeholders[1]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn local_mode_needs_a_repo_with_an_origin() {
      let (plugins, ..) = FakePlugins::single();
      let dir = tempfile::TempDir::new().unwrap();
      let err = updater(Vec::new(), &plugins).local(dir.path()).await.unwrap_err();
      assert!(matches!(err, doup_git::GitError::NotARepo { .. }), "{err:?}");

      let status = std::process::Command::new("git").args(["init", "-q"]).arg(dir.path()).status().unwrap();
      assert!(status.success());
      let err = updater(Vec::new(), &plugins).local(dir.path()).await.unwrap_err();
      assert!(matches!(err, doup_git::GitError::NoOrigin { .. }), "{err:?}");
    }
  };
}

mod git_cli {
  update_tests!(doup_git::GitCli);
}

mod grit {
  update_tests!(doup_git::Grit);
}
