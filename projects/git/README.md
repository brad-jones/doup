# doup-git

The Git operations doup needs, behind one interface. The rest of the workspace depends on this crate and never on Git
itself.

## Usage

Pick a backend when building a `Git`, then clone. That gives back a `ClonedRepo` with operations on the new clone:

```rust
use doup_git::{Auth, CloneOptions, Git, GitCli, Grit};
use std::num::NonZeroU32;

let git = Git::new(GitCli); // or Git::new(Grit)

let options = CloneOptions::new("https://github.com/owner/repo.git", "repo")
  .with_branch("main")
  .with_depth(NonZeroU32::new(1).unwrap())
  .with_auth(Auth::Https { user: "x-access-token".into(), pass: token });

let repo = git.clone_repo(&options).await?;
let branches = repo.list_remote_branches().await?; // like `git ls-remote --heads origin`
let default = repo.default_branch().await?; // the branch origin's HEAD points at, e.g. "main"
let commits = repo.branch_commits("doup/foo").await?; // like `git log origin/HEAD..origin/doup/foo`
let authors = repo.branch_authors("doup/foo").await?; // their `%ae`, sorted and deduplicated
let behind = repo.branch_is_behind("doup/foo").await?; // true when it lacks the default branch's tip
let status = repo.branch_status("doup/foo").await?; // authors & behind together, fetching only once
let heads = repo.remote_heads().await?; // the default branch & every branch's tip, in one `ls-remote`
let status = repo.branch_status_at("doup/foo", &heads).await?; // as above, reusing the tips in `heads`
let status = repo.branch_status_isolated("doup/foo", &heads).await?; // as above, in a throwaway repo, concurrently
repo.delete_remote_branch("doup/old").await?; // like `git push --force-with-lease origin :doup/old`
repo.delete_remote_branch_at("doup/old", &vetted_tip).await?; // as above, with the lease given

let worktree = repo.worktree_add("doup/foo").await?; // like `git worktree add -B doup/foo <tmp> HEAD`
let worktree = repo.worktree_add_at("doup/foo", Some(&vetted_tip)).await?; // as above, with the lease given
std::fs::write(worktree.path().join("Cargo.lock"), lockfile)?;
let id = worktree.commit("chore(doup): update foo").await?; // `git add --all && git commit`
worktree.push().await?; // or `push_force()`, a `--force-with-lease`
worktree.remove().await?; // or just drop it
```

Every operation is async (built on `tokio`) and fails with a typed `GitError`.

`git.discover_local(dir)` finds a repo that's already checked out instead, like `git -C <dir> rev-parse
--show-toplevel`, returning a `LocalRepo` with its working tree's root and the URL of its `origin` remote. It changes
nothing. It works from a subdir or a linked worktree, fails with `GitError::NotARepo` outside a working tree (bare repos
included) and with `GitError::NoOrigin` when there's no `origin` remote. A relative local-path origin (e.g.
`../origin.git`) is made absolute against the root, so it can be cloned from anywhere.

`ClonedRepo` keeps the clone's `Auth` in memory (never on disk, and redacted from `Debug`), so later operations reach
`origin` with the same credentials.

### A branch's own commits

`branch_fetch`, `branch_commits`, `branch_authors`, `branch_is_behind` and `branch_status` deal with the commits a
branch has on top of `origin`'s default branch, and work whatever state the clone is in (shallow, single-branch, branch
created or force-pushed since cloning):

- `branch_fetch` fetches only those commits, without file contents: `git fetch --filter=blob:none
  --shallow-exclude=refs/heads/<default> origin +refs/heads/<branch>:refs/remotes/origin/<branch>`. This makes the clone
  a partial clone (`remote.origin.promisor`).
- `branch_commits` lists them newest first as `GitCommit`s (`id`, author name and email, `message`, `parents`,
  `is_merge`), read from the raw commit objects. `git log` would hide the parents of a commit on a shallow boundary,
  getting `parents` and `is_merge` wrong.
- A branch whose tip is the default branch's tip (including the default branch itself) has no commits: nothing is
  fetched and `branch_commits` is empty.
- A branch strictly behind the default branch (e.g. merged) fails with `GitError::NoUniqueCommits`: the server refuses a
  shallow-exclude fetch that would send nothing, and over smart HTTP (e.g. GitHub) the refusal is too vague to tell
  apart from other failures, so it is not turned into an empty list.
- **Merges stop the walk.** Shallow boundaries are per commit, so a merge of the default branch into the branch is a
  boundary and the commits behind it are not fetched or listed. The merge itself is listed with `is_merge()` set, so a
  caller can treat any merge as "the list may be incomplete".
- `branch_is_behind` is `false` when the branch's tip is the default branch's tip, or when one of its own commits has
  the default branch's tip as a parent (built on top of it, or merged it in). Otherwise it is `true`, including for a
  branch strictly behind the default branch, rather than failing with `GitError::NoUniqueCommits`.
- `branch_status` returns a `BranchStatus` with both `authors()` and `is_behind()`, from a single fetch. Like
  `branch_is_behind` it never fails with `GitError::NoUniqueCommits`: such a branch has no authors and is behind.
- Each of these asks `origin` for the branch's tip before fetching. To inspect many branches, list every tip once with
  `remote_heads` and pass it to `branch_status_at`, which only fetches, halving the round trips to `origin`.
- `branch_status_isolated` is `branch_status_at`, but fetches into a throwaway repository (created with the clone's
  object format, URL and credentials, then deleted) instead of the clone. As it never touches the clone, it may run
  alongside anything else, including other calls to it, so many branches can be inspected at once. It doesn't leave a
  tracking ref behind to lease a later deletion, so pass the listed tip to `delete_remote_branch_at`.

### Worktrees

`worktree_add(branch)` checks `branch` out in a linked worktree in its own temp dir, so the clone's working tree is
never touched and each update starts clean. The branch is created, or reset if the clone already has it, at the clone's
`HEAD` (the default branch for a plain clone). It works from a shallow clone.

- `commit(message)` stages every change (`git add --all`) and commits it, returning the new commit's id. It fails with
  `GitError::NothingToCommit` when nothing changed.
- `push()` pushes the branch to the same name on `origin`, creating it if needed. It never overwrites: a
  non-fast-forward fails with `GitError::PushRejected`.
- `push_force()` overwrites the branch with `--force-with-lease`. The lease is `origin`'s tip of the branch when the
  worktree was added (or that it did not exist then), then whatever this worktree last pushed. So a branch someone else
  pushed to or created in the meantime is never overwritten: that fails with `GitError::StaleLease`.
  `worktree_add_at(branch, lease)` takes the lease instead of asking `origin`, eg: the tip the branch was vetted at, so
  a branch someone pushed to since it was vetted is never overwritten either.
- `remove()` is `git worktree remove --force`. Dropping a `Worktree` without calling it does the same on disk, blocking:
  it deletes the worktree's `.git/worktrees/<id>` admin dir and then the worktree, so the branch can be checked out
  again.

Commits are made as the clone's `Identity` (`CloneOptions::with_identity`, default `doup[bot]
<doup[bot]@users.noreply.github.com>`) for both author and committer, are never signed, and no hooks run at any step:
`core.hooksPath` points at an empty dir, so neither the user's (e.g. a global hooks path) nor the clone's run.

### Deleting branches

`delete_remote_branch(branch)` deletes `branch` on `origin` with a lease, so a branch someone pushed to since doup last
looked at it is never deleted:

- The lease is the tip last fetched into `refs/remotes/origin/<branch>`, eg: by `branch_authors` when vetting the
  branch. A branch that was never fetched is leased at the tip `origin` has just before deleting it.
- A branch that moved since fails with `GitError::StaleLease` and is left alone.
- A branch that does not exist on `origin`, or that someone else deletes meanwhile, is not an error.
- `origin`'s default branch is never deleted: that fails with `GitError::DeleteDefaultBranch`.
- The clone's `refs/remotes/origin/<branch>` is deleted too, if it has one, as push only prunes it when the fetch
  refspec covers it, which a `--depth` (so single-branch) clone's does not. Without one, the clone is not written to.
- `pre-push` hooks never run.

`delete_remote_branch_at(branch, lease)` takes the lease instead, eg: the tip the branch was vetted at, so only reaches
`origin` to push the deletion. It doesn't look up `origin`'s default branch to refuse it (most remotes refuse to delete
it themselves), but is otherwise the same.

### Update branch names

`UpdateBranch::new(plugin, dependency, latest)` names the branch a dependency update is pushed to, always a valid branch
name of the form `doup/<plugin>/<next|latest>/<dependency>-<hash>` (all starting with `DOUP_BRANCH_PREFIX`):

- `<hash>` is a short SHA-256 of the dependency's identity: `DoupRepoPlugin::name()` (a wasm module's file stem, or a
  wkg package without its version), the dependency's name and its registry. It alone keeps distinct dependencies on
  distinct branches.
- `<plugin>` and `<dependency>` are just for humans, sanitised with Git's own rules (`gix-validate`) and with `/`
  replaced, so every branch sits at the same depth and one can never be the "directory" of another, which Git refuses.

```rust
let branch = UpdateBranch::new(&plugin, &dependency, false).to_string(); // eg: "doup/cargo/next/serde-4ef397e7"
```

## Backends

| Backend  | How it works                                                                      | Needs on `PATH`        |
| -------- | --------------------------------------------------------------------------------- | ---------------------- |
| `GitCli` | Runs the real `git` executable via `tokio::process`.                              | `git` (+ `ssh` if SSH) |
| `Grit`   | Runs [grit](https://grit-scm.com) in-process via `grit-lib`, on `spawn_blocking`. | `ssh` if SSH           |

`Git` is an enum with one variant per backend, dispatched with [spire_enum](https://crates.io/crates/spire_enum). Its
methods, and `ClonedRepo`'s, validate input before delegating to the backend's `GitBackend` impl and normalise what
comes back, so both backends behave the same way. Both must pass the same contract tests (see `backend_contract_tests!`
in `src/test_support.rs`). A new backend is a new `Git` variant.

### Working with grit

grit is a Git implementation in Rust, used here through the `grit-lib` crate. **Before changing the `Grit` backend, read
<https://grit-scm.com/llms.txt>**: it indexes the library guide, the full API docs and the CLI reference.

Notes from building this crate against `grit-lib` 0.5.x:

- `grit_lib::remote::clone::clone` is synchronous, so it runs inside `tokio::task::spawn_blocking` with a `CancelToken`
  that is cancelled if the awaiting future is dropped. Listing remote refs has no `CancelToken`, so it just runs to
  completion.
- grit has no in-process SSH. It always spawns `ssh` (via `sh -c` for `GIT_SSH_COMMAND`), resolving the command from the
  `Environment` on its `CloneOptions`, or for an existing repo the `Environment` it was opened with. That `Environment`
  is **not** passed on to the `ssh` child, so anything ssh needs must be inlined in the command itself.
- HTTPS credentials go through a custom `HttpClientFactory` + `CredentialProvider`, so they stay in memory and are not
  written to config.
- A failed clone is not cleaned up by grit; call `should_cleanup_failed_clone` / `cleanup_failed_clone`.
- Map grit errors (`Error::Remote(RemoteError::..)`) onto `GitError` variants rather than exposing them directly.
- `FetchOptions::environment` defaults to empty, so set it to the repo's `Environment` like the rest. Only `blob:none`
  and `blob:limit` filters exist (no `tree:0`). `deepen_not` is the `--shallow-exclude` option.
- grit's in-process upload-pack, which serves local and `file://` remotes, does not refuse a `deepen_not` fetch that
  selects nothing as git does: it sends the whole history instead. So `fetch_branch` checks for that case itself before
  fetching from a local remote.
- Walks (`revwalk().commits`) honour shallow grafts, so read raw objects (`objects().read`) when the real parents
  matter.
- `Environment::with_var` only reaches `Environment::var_os` lookups and subprocesses. Variables grit keeps in fields,
  such as `GIT_AUTHOR_*`/`GIT_COMMITTER_*` and `GIT_CONFIG_COUNT`, must be set on those fields, and config overrides go
  through `push_config_override` (`git -c`).
- A linked worktree is opened with `Repository::open` on its admin dir (`.git/worktrees/<id>`, named in its `.git` file)
  and `with_work_tree`.
- Push rejections are not errors: check each `PushOutcome::results` status. A lost lease is `RejectStale`.
- A remote branch is deleted with a `PushRefSpec` with `delete: true` and no `src`; `expected_old` is its lease, and a
  branch that no longer exists also fails it as `RejectStale`. Read or delete local refs through `references()`.
- `porcelain::commit::CommitScope::AutoStage` leaves untracked files out when `status.showUntrackedFiles=no`, so stage
  with `index().stage` (`StageMode::All`) and commit what is staged.

## Authentication

`Auth` mirrors the bot config's `DoupBotRepoAuth`:

- `Auth::Https { user, pass }`: `GitCli` sends a basic auth `extraheader` through `GIT_CONFIG_*` environment variables
  (never in args), and `Grit` answers auth challenges from memory, only for the remote's own origin.
- `Auth::Ssh { key }`: the key is held by an ssh-agent served from doup's own process (`ssh-agent-lib`), so it never
  touches disk. Only the public key and the agent's socket live in an owner-only temp dir, so a SIGKILL leaves nothing
  secret behind. Both backends use `SSH_AUTH_SOCK=<socket> ssh -o IdentityAgent=SSH_AUTH_SOCK -o IdentitiesOnly=yes -i
  <key>.pub -o BatchMode=yes -o StrictHostKeyChecking=accept-new`, so only this key is ever offered.
  - On Windows the agent is a randomly named pipe and the command runs Windows' own OpenSSH
    (`%SystemRoot%\System32\OpenSSH\ssh.exe`), because the MSYS ssh bundled with Git for Windows cannot reach named
    pipes. The pipe is named in a small `ssh_config` beside the public key and passed with `-F`, as the MSYS shell that
    runs `GIT_SSH_COMMAND` mangles a `\\.\pipe\...` path given via the environment or arguments.
  - Ed25519, ECDSA and RSA (`rsa-sha2-256`/`rsa-sha2-512`, not SHA-1) keys are supported.

Without `Auth`, the user's existing Git and SSH setup is used.

## Adding an operation

Only add operations doup actually needs:

1. Add a method to the `GitBackend` trait. Operations on a clone take the `&ClonedRepo`.
2. Add the public method that callers use: on `Git` for operations without a repo, or on `ClonedRepo` for operations on
   a clone. It validates input, forwards via `delegate_git!(...)`, and normalises the result if the backends could
   differ, e.g. in ordering.
3. Implement it for both `GitCli` and `Grit`, mapping failures to `GitError`.
4. Add contract tests to `backend_contract_tests!` so both backends are held to the same behaviour.

## Testing

```sh
task test:unit        # in-crate tests; needs the system `git` and `ssh-keygen`
task test:integration # tests/ dir; clones from GitHub over the network
```

The SSH integration test needs a repo and a read-only deploy key for it. It is skipped locally unless both are set (eg:
in `.env`), and fails in CI (`CI` set) if they are missing:

```sh
DOUP_TEST_SSH_URL=git@github.com:owner/repo.git
DOUP_TEST_SSH_KEY="-----BEGIN OPENSSH PRIVATE KEY-----..."
```

CI runs the integration tests natively on every build target, which is what validates the Windows named pipe.
