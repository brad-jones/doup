# doup-core

The heart of doup: updates the dependencies of every repo the bot is configured for, opening, updating & closing pull
requests as needed. The CLI's `doup update` is a thin wrapper around this crate.

## Usage

```rust
use doup_config::{bot::DoupBotConfigFile, file::ConfigFile};
use doup_core::{ActionOutcome, Updater};

let config = DoupBotConfigFile::load(None, None)?.merged;
let report = Updater::from_config(&config) // git backend, repos & concurrency from the bot config
  .dry_run(false) // true: work everything out, but push nothing & touch no pull request
  .run()
  .await;

for repo in report.repos() {
  for action in repo.actions() {
    println!("{} {} ({:?})", repo.origin(), action.action(), action.outcome());
    println!("  because: {}", action.action().reason());
  }
}
if !report.is_success() {
  eprintln!("{} repo(s) failed", report.failed_repos().count());
}
```

`Updater::new(git, repos)` builds one without a config file, and `.concurrency(..)`, `.resolve_context(..)` (the secrets
& `network.deny` plugins are resolved with) & `.plugins(..)` override the defaults. `Updater::from_config` also sets up
the proxy plugins reach the network through from the bot config's `proxy`. `run` never fails as a whole, see
[Errors](#errors).

## How a repo is updated

Every repo goes through the same pipeline, in its own tokio task:

1. **Clone** the repo (depth 1) into a temp dir, with the auth from the bot config.
2. **Load its config** (`doup.yaml`, plus `DOUP_REPO_*` & `DOUP_REPO_<index>_*` env overrides, see `doup-config`). In
   [local mode](#local-mode) this comes from the local checkout instead.
3. **Load its plugins**, the platform & every ecosystem, concurrently. Each is first resolved with
   `doup_config::resolve::resolve_plugin`: its `${secret:...}` references become placeholders, fresh for this repo, & it
   gets its network, see [doup-proxy](../proxy/README.md). A bad config or module fails here, before any work starts.
   Package plugins must be pinned by the repo's `doup.lock`, & are downloaded (or taken from the cache) by one
   `PackageClient` shared by every repo, see `doup-plugin-host`.
4. **Discover** the dependencies, with every ecosystem concurrently.
5. **Look up the versions** of every dependency, concurrently.
6. **Observe** the repo's existing work, concurrently: inspect every `doup/` branch (who committed to it & whether it is
   behind the default branch), list the open doup pull requests, & list the closed pull requests of the available
   updates. Branches are inspected by the platform plugin when it implements the optional `inspect-branches` (eg:
   GitHub, in a couple of API requests), otherwise with git: every branch is fetched into a throwaway repo, several at
   once. A failing plugin fails the repo rather than falling back. The tip each branch was inspected at becomes the
   lease for rebuilding or deleting it, so a branch someone pushed to since is never overwritten.
7. **Reconcile**: decide what to do, see [below](#reconciliation). This step is pure.
8. **Execute**, unless it's a dry run: build & push each update then open or update its pull request, then close pull
   requests, then delete branches.

## Local mode

`.local(dir)` narrows an `Updater` down to the one repo checked out at, or above, `dir`, much like Renovate's local
platform but running the whole pipeline. It's for trying out a `doup.yaml` change before committing it, and is what
`doup update --local [DIR]` does:

```rust
let config = DoupBotConfigFile::load_or_default(None, None)?.merged; // a bot config is optional
let report = Updater::from_config(&config).local(Path::new(".")).await?.dry_run(true).run().await;
```

- The repo is found with `Git::discover_local`, failing with a `GitError` when `dir` isn't in a working tree or the repo
  has no `origin` remote.
- Step 2 reads `doup.yaml` & `doup.lock` from the checkout as they are, uncommitted changes included, without any git
  operations. It runs before the clone, so a broken config fails fast. Relative `.wasm` module paths resolve against the
  checkout too.
- Every other step runs in a fresh clone of `origin`'s default branch, exactly as for the bot's repos. So unpushed
  commits & stray files in the checkout never end up in an update, and the checkout itself is never changed.
- The clone uses the bot config's repo that is the same repo as `origin`, when there is one, matched by host & path
  whatever the transport (`git@github.com:a/b.git` is the same repo as `https://github.com/a/b`): its origin, auth & env
  scope (`DOUP_REPO_<index>_*`). So a checkout with an SSH origin can be updated over HTTPS with a token. Otherwise it
  clones `origin` with the bot config's shared `auth` for it, if any, else relying on the user's own git setup
  (credential helpers, ssh-agent, ...), & only `DOUP_REPO_*` env overrides apply.
- Without a dry run, pull requests really are opened, updated & closed, so the platform plugin needs credentials with
  the permissions to do so, eg: `DOUP_REPO_PLATFORM__WITH__GITHUB_TOKEN`.

## Concurrency

| Limit                        | Default | Bounds                                                                                  |
| ---------------------------- | ------- | --------------------------------------------------------------------------------------- |
| `concurrency.repos`          | 4       | Repos updated at once.                                                                  |
| `concurrency.plugin_calls`   | 8       | Plugin calls in flight per repo: version lookups, release notes & pull request changes. |
| `concurrency.apply_updates`  | 2       | `apply_updates` calls across **every** repo, as they may run containers (eg: `cargo`).  |
| `concurrency.git_operations` | 4       | Git operations reaching `origin` per repo: inspecting branches, pushes & deletions.     |

They're set in the bot config (or `DOUP_BOT_CONCURRENCY__*` env vars), see `doup-config`.

Git isn't built for concurrent writes to one clone: shallow fetches, commits (which may trigger `gc --auto`) & worktree
bookkeeping take locks that fail, rather than wait, when contended. So the git operations that write to a clone (adding
& removing worktrees, committing) run one at a time behind an async mutex. They're local, so quick. Everything that
reaches `origin` runs outside it, as none of it writes to the clone: inspecting branches fetches into throwaway repos,
and neither pushing a `doup/` branch nor deleting one with a known lease touches a single-branch clone. Plugin calls
(HTTP & containers) run outside it too. Each update is built in a worktree of its own, so several updates of one repo
can be applied & pushed at once. Different repos are different clones, so never wait on each other.

## Reconciliation

`reconcile::reconcile` takes a `RepoState` & returns a list of `Action`s, each with a reason. Each dependency with an
update available gets up to two updates, each with a branch (`doup/<plugin>/<next|latest>/<dependency>-<hash>`, see
`doup_git::UpdateBranch`) & pull request of its own:

- `next`: the newest version within its version constraints, unless that's the version already used.
- `latest`: the newest version of all, likely with breaking changes, unless that's the version already used or `next`.

Then, for each update:

| Existing pull request on its branch                          | Action                                                 |
| ------------------------------------------------------------ | ------------------------------------------------------ |
| None                                                         | `CreatePr`                                             |
| Open, someone other than doup has pushed to it               | `Skip`, never overwrite someone's work                 |
| Open, at another version                                     | `UpdatePr`                                             |
| Open, at this version, built by a different doup (see below) | `UpdatePr`, to pick up doup's fixes & improvements     |
| Open, at this version, behind the default branch             | `UpdatePr`, to re-run its checks on the latest changes |
| Open, at this version, up to date                            | `Skip`                                                 |
| Closed (any of them) at this version                         | `Skip`, that's how a maintainer ignores a version      |
| Closed or none, someone other than doup pushed to the branch | `Skip`, never overwrite someone's work                 |
| Closed, at other versions only                               | `CreatePr`                                             |

Every pull request records a `fingerprint::Fingerprint` of what built it: the host's `HOST_REVISION`, the start of the
platform & ecosystem plugins' wasm digests (from `doup.lock` for packages, hashed for module paths) & a hash of each
plugin's `with` as written in the config file (so rotating a secret never rebuilds anything). When it no longer matches,
the pull request is rebuilt with `UpdateReason::DoupChanged`, saying what changed. **Bump `HOST_REVISION` whenever a
change to the host should rebuild every open pull request**, eg: a change to the pull request body.

A branch is in `RepoState::foreign_branches` when someone other than doup committed to it, or doup couldn't tell who
did. Deleting such a branch is how a maintainer lets doup propose its update again.

Then cleanup:

- Every open `doup/` pull request no update claims is closed (`ClosePr`).
- Every branch passed in `RepoState::branches` (doup only branches) that no remaining pull request or update uses is
  deleted (`DeleteBranch`): branches of pull requests being closed, of closed pull requests & orphans (eg: merged).
- Nothing on a branch in `RepoState::protected_branches` is ever closed or deleted. The branches of a dependency whose
  versions couldn't be looked up are protected, as there's no telling if its pull requests are still wanted.

### Reasons

Each action's reason is a typed enum (`CreateReason`, `UpdateReason`, `SkipReason`, `CloseReason` & `DeleteReason`) that
renders as sentences written for the repo's maintainers, eg: _"Pull request #7, which proposed this version, was closed
without being merged, so doup won't propose it again."_ They're logged & reported, a `CloseReason` is posted as a
comment on the pull request being closed and an `UpdateReason` is noted in the updated pull request's body.

## Pull requests

The title (& commit message) is `chore(doup): update <name> from <current> to <version>`. The body, see `content`, has:

- A summary of the update, with a warning on a `latest` update that it may contain breaking changes.
- A note pointing at the dependency's other update, when it has one.
- A table of the dependency, ecosystem, registry & versions, and one of every manifest & lockfile it's used in.
- The release notes, newest first, in collapsible sections (the newest open). Release notes are fetched once per
  dependency, up to its newest update, and each pull request only shows those up to its own version (compared as semver,
  leniently, notes that can't be compared are kept). They're cut down to keep the body within `content::MAX_BODY_LEN`:
  older notes become links, then a count. Failing to fetch them never fails the pull request.
- A footer explaining how doup manages the pull request.

## Errors

Nothing stops the whole run, every error is confined to what it hit & recorded in the `UpdateReport`:

- `RepoError`: the repo couldn't be updated at all (eg: clone, config or plugin loading failed). Other repos carry on.
- `DependencyError`: a dependency's versions couldn't be looked up. Its pull requests & branches are left alone, the
  rest of the repo carries on.
- `ActionError`: an action failed (`ActionOutcome::Failed`). The other actions carry on, except a branch is not deleted
  when closing its pull request failed (`ActionOutcome::NotAttempted`), as that would close the pull request without the
  comment explaining why.

`RepoReport::is_success` & `UpdateReport::is_success` are `false` when any of them happened. All errors are `thiserror`
enums whose messages only describe their own context, walk `std::error::Error::source` (or render with anyhow's `{:#}`)
for the whole chain.

## Logging

Progress is reported with [`tracing`](https://docs.rs/tracing), the de facto standard for structured logging in async
Rust. Its spans give every event the context it happened in, which keeps the interleaved output of concurrent work
readable. Install a subscriber, eg: [`tracing-subscriber`](https://docs.rs/tracing-subscriber) as the CLI does, to see
it.

| Span         | Fields              | Around                                   |
| ------------ | ------------------- | ---------------------------------------- |
| `repo`       | `origin` (redacted) | Everything done to a repo.               |
| `ecosystem`  | `name`              | Discovering an ecosystem's dependencies. |
| `dependency` | `name`, `ecosystem` | Looking up a dependency's versions.      |
| `branch`     | `name`              | Inspecting an existing doup branch.      |
| `action`     | `action`            | Carrying out an action.                  |
| `download`   | `package`,`version` | Downloading a package plugin.            |

The `branch` & `download` spans are shown as spinners/progress bars when the CLI writes human readable logs to a
terminal, as both wait on the network. `branch` is only used when branches are inspected with git, as the platform
plugin inspects them all at once.

Events are `info` for progress (eg: `update available`, `inspected branch` with `progress`, `planned` with `action` &
`reason`, `done` with `url`), `debug` for detail, `warn` for problems that don't fail anything (eg: release notes
couldn't be fetched) & `error` for failures, with the error in an `error` field.

Every request a plugin makes is logged by its proxy on the `doup::proxy` target, with `plugin`, `method`, `url`,
`status`, `cache`, `duration_ms` & `secrets_used`: `debug` when it was allowed, `warn` (with a `reason`) when it was
denied or failed.

## Locking

`lock::lock` is what `doup lock` runs: it finds the repo config like `cargo` finds `Cargo.toml`, keeps every package
plugin that's already locked, resolves the rest to the highest published version matching their requirement, removes
entries no plugin uses anymore & writes `doup.lock` only when it changed. Every package is downloaded (unless cached),
so locking also verifies the lock & warms the cache. Env overrides are ignored, as the lock is for the file.

## Adding plugins

`add::add` is what `doup add` runs: it adds ecosystem plugins to the repo config, then locks them with `lock::lock`.
Each plugin is a package reference (`namespace:package[@requirement]`) or the short name of an official one, eg: `cargo`
for `doup:ecosystem-plugin-cargo`. A plugin given without a requirement is pinned to its latest published version, like
`cargo add`. Plugins already in the config (by `DoupRepoPlugin::name`) are left alone, as are repeats. Wasm module paths
& platform plugins are rejected, the platform is `doup init`'s job. Every plugin is resolved before anything is written,
so one that can't be leaves the config & lock untouched, & the config's comments & formatting are kept, see
doup-config's `save()`.

## Removing plugins

`remove::remove` is what `doup remove` runs: it removes ecosystem plugins from the repo config, then locks it with
`lock::lock`, which drops them from `doup.lock`. Plugins are named like `add`'s, a package name or an official one's
short name, but without a version, as every package entry of that name (by `DoupRepoPlugin::name`) is removed whatever
its version. Plugins that aren't present are reported & skipped. Wasm module entries are never removed, even when their
name matches, & module paths, platform plugins & removing the last ecosystem plugin are rejected. Every plugin is
checked before anything is written & the config's comments & formatting are kept.

## Setting up a repo

`init` is the core of `doup init`. It does no prompting itself, so the CLI can ask the questions and the logic can be
tested on its own.

- `init::discover` finds the repo and looks around it:
  - its origin, and the platform matched to the origin's host in `init::platform::PLATFORMS`;
  - the ecosystems whose manifests are in the repo, matched against `init::ecosystem::ECOSYSTEMS`, skipping anything in
    `.gitignore`;
  - any existing doup config.
- `init::write` writes `doup.yaml` and the platform's CI files (eg: a GitHub Actions workflow) for the user's answers,
  then locks the config with `lock::lock`. Every plugin is pinned to its latest published version. Plugins are resolved
  and the config is validated before anything is written.

These catalogs are the one place doup itself knows about specific platforms and ecosystems:

- A new official ecosystem plugin needs one more `EcosystemInfo` entry.
- A new platform needs a `PlatformInfo` entry, a `PlatformKind`, a `Platform` variant with its settings, and its prompts
  in the CLI.
- A host doup doesn't recognise is never assumed to be any particular platform, eg: GitHub Enterprise. The user picks
  the platform instead.

## Plugins & testing

The plugins are used through the `plugins::Platform`, `plugins::Ecosystem` & `plugins::PluginLoader` traits.
`plugins::WasmPlugins`, the default, loads the real WASM plugins. The integration tests (`tests/`) swap in fakes that
record what doup did, & run the whole pipeline against real git remotes on disk with both git backends.

```sh
task test:unit        # in-crate tests: reconciliation, pull request content & release notes
task test:integration # the whole pipeline, with fake plugins
```
