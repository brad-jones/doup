# doup

A dependency updater bot inspired by:

- <https://github.com/dependabot/dependabot-core>
- <https://github.com/renovatebot/renovate>

But built using Rust with a WASM/WASI based plugin system.

## Whats with the name?

- Do Up, as in doing up a house, ala: Renovate.
- `doup` is currently available at <https://crates.io/search?q=doup> & <https://www.npmjs.com/search?q=doup>
- `doup` is also super short to type and say.

## Current Status

Right now this one of Brad's many side projects and is very much in the early stages of development.

The rust workspace currently includes the core CLI and several WASM plugins for basic arithmetic operations (add,
subtract, multiply, divide) just so Brad can get an understanding for how to structure and manage WASM plugins within
the project.

The obvious intention is to eventually completely replace this with a full-fledged dependency updater bot.

## Getting Started

Run `doup init` in a checkout of your repo. It asks a few questions and suggests answers based on what it finds:

1. **Platform**: worked out from the `origin` remote's host. Only GitHub is supported today. If doup doesn't recognise
   the host (eg: a self-hosted GitHub Enterprise Server), you pick the platform yourself.
2. **Ecosystems**: worked out from the manifests in the repo (eg: `Cargo.toml` → `cargo`), skipping anything in
   `.gitignore`.
3. **CI**: how often to run doup (hourly, daily, weekly or your own cron expression) and in which time zone. It also
   asks which GitHub App secrets mint doup's token, suggesting any already used by `actions/create-github-app-token` in
   your workflows. Without an app the workflow's own token is used, but the pull requests it opens won't trigger your
   other workflows, so their checks won't run.

Then it writes `doup.yaml`, `doup.lock` (every plugin pinned to its latest version) and `.github/workflows/doup.yaml`.
Last, it offers a dry run (see [Trying out a config locally](#trying-out-a-config-locally)) using a token from
`GITHUB_TOKEN`, `GH_TOKEN` or `gh auth token`.

`doup init` is interactive only, so it fails without a terminal. To set up a repo by script, write the files yourself,
as described below. `doup add` and `doup remove` change the ecosystem plugins afterwards, and `doup self-update`
upgrades them (see [Updating doup](#updating-doup)).

## Updating doup

`doup self-update` updates doup to its latest release on GitHub. Then, if it finds a `doup.yaml` in the current dir (or
its parents), the new doup upgrades every plugin the config uses and re-locks them into `doup.lock`. The new doup does
the upgrade, so it uses the plugin upgrading logic and the plugin versions of the release it belongs to. It shows what
would change and asks before changing anything. `--yes` skips the questions, so it can run without a terminal.

Plugins are upgraded within their version requirements. A single version, eg: `doup:ecosystem-plugin-cargo@0.1.7`, is
raised to the version used (`@0.1.9`), like `cargo upgrade` does. Other requirements, eg: `=0.1.7` or `>=0.1, <0.3`, are
kept, only `doup.lock` changes. `--latest` upgrades every plugin to its latest stable version instead, rewriting any
requirement that doesn't allow it. Official plugins share their version with doup, so doup warns when it couldn't load a
plugin it's upgrading to.

doup is replaced where it is, so it warns when it looks like a package manager installed it (eg: `cargo install`, pixi
or Homebrew), which won't know about the update. A `GITHUB_TOKEN` or `GH_TOKEN` env var, when set, avoids GitHub's rate
limit for anonymous requests.

## Using the GitHub Action

The easiest way to run doup against your repo is with the GitHub Action. The version of the action is the version of
doup, `brad-jones/doup@v1.2.3` downloads & runs doup `v1.2.3`.

```yaml
name: Update Dependencies

on:
  workflow_dispatch:
  schedule:
    - cron: 0 4 * * *

jobs:
  update:
    runs-on: ubuntu-latest
    steps:
      - name: 🔑 Authenticate as Github App
        uses: actions/create-github-app-token@v3
        id: app-token
        with:
          client-id: ${{ secrets.RENOVATE_CLIENT_ID }}
          private-key: ${{ secrets.RENOVATE_PRIVATE_KEY }}

      - name: 🚀 Update Dependencies with Doup
        uses: brad-jones/doup@v1.2.3
        with:
          token: ${{ steps.app-token.outputs.token }}
```

Use a GitHub App token (or a PAT) rather than the default `github.token`, as pull requests opened with the default token
do not trigger your other workflows. The token needs permission to push branches & manage pull requests.

| Input        | Default               | Description                                                                         |
| ------------ | --------------------- | ----------------------------------------------------------------------------------- |
| `token`      | `${{ github.token }}` | Exported as `GITHUB_TOKEN`, used to push & offered to plugins as a secret.          |
| `args`       | `update`              | The arguments passed to doup, eg: `update --dry-run`. Any doup command can be run.  |
| `gitBackend` | _(doup's default)_    | The git implementation, `git_cli` or `grit`.                                        |
| `version`    | _(the action ref)_    | Download this version of doup instead of the one matching the action's own version. |

Only Linux runners (x86_64 & aarch64) are supported.

Out of the box doup is configured to update the repo the workflow runs in, by setting these env vars, which you can
override by setting them yourself, eg: with the `env:` of the step (see `schemas/bot.schema.json`):

```sh
DOUP_BOT_AUTH__HTTPS__USER=x-access-token
DOUP_BOT_AUTH__HTTPS__PASS=${env:GITHUB_TOKEN}
DOUP_BOT_SECRETS__GITHUB_TOKEN__VALUE=${env:GITHUB_TOKEN}
DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__0=api.github.com  # or the host of your GitHub Enterprise server
DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__1=github.com
DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__2=*.githubusercontent.com
DOUP_BOT_REPOS__0__ORIGIN=https://github.com/<owner>/<repo>.git
```

`DOUP_BOT_REPOS__0__ORIGIN` is not set if you provide your own repos, with other `DOUP_BOT_REPOS__*` env vars or a
`doupbot.yaml` file.

So a repo's `doup.yaml` gives the token to its plugins as `${secret:github_token}`. Plugins only ever see a placeholder
for it, which doup's proxy swaps for the token in requests to GitHub, see [doup-proxy](projects/proxy/README.md). A repo
config can't read `GITHUB_TOKEN` itself, unless you allow it with `DOUP_BOT_REPO_ENV__0=GITHUB_TOKEN`, which hands the
token to plugins as is.

Plugins run containers (eg: `cargo update`) with Docker, through a proxy of their own, which needs Docker Engine 28 or
newer. Responses are cached in `$DOUP_CACHE_DIR/proxy`, cache it between runs (eg: with `actions/cache`) to speed them
up, or empty it with `doup cache clear`.

To turn the proxy off completely, set `DOUP_BOT_PROXY__DISABLED=true` (`proxy.disabled` in a bot config). Plugins then
get the real secrets, none of the network allow/deny rules are enforced & containers need no sidecar, so only do so when
you trust every plugin & repo config.

## Logging

Logs are written to stderr. Each level has a purpose:

| Level | Shows                                                                                     |
| ----- | ----------------------------------------------------------------------------------------- |
| WARN  | Problems that fail nothing, eg: a plugin's request the proxy denied, with the reason.     |
| INFO  | What is happening: milestones & outcomes (cloned, planned, update available, PR opened).  |
| DEBUG | Decisions & per item detail: plugins loaded, branches inspected, plugin container output. |
| TRACE | High volume noise, eg: periodic download progress.                                        |

`-v` shows DEBUG (incl. every request a plugin makes, through its proxy) & `-vv` TRACE logs of doup's own crates, `-q`
only warnings & `-qq` only errors. Third party crates (TLS, wasmtime, docker, ...) stay at warnings unless `-vvv`
(debug) or `-vvvv` (trace) is given, which is extremely noisy. `doup init` and `doup self-update` act as if `-q` were
given, unless any of these flags are, so their logs don't get in the way of their questions.

`DOUP_LOG` overrides the flags. A bare level, eg: `DOUP_LOG=debug`, is the same as `-v`. For anything more precise use
[`EnvFilter` directives](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html), eg:
`DOUP_LOG=doup_core=trace,rustls=debug,warn`.

## Trying out a config locally

`doup update --local [DIR]` runs doup against the repo you have checked out (DIR defaults to the current dir), rather
than the repos in a bot config. Your `doup.yaml` & `doup.lock` are read as they are, uncommitted changes included, while
dependencies are updated from a fresh clone of the repo's `origin` default branch. Your checkout is never touched. Git
uses your own credentials (credential helpers, ssh-agent, ...), so no bot config is needed.

```sh
# The token, offered to plugins as the `github_token` secret, only ever sent to GitHub.
export GITHUB_TOKEN=$(gh auth token)
export DOUP_BOT_SECRETS__GITHUB_TOKEN__VALUE='${env:GITHUB_TOKEN}'
export DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__0=api.github.com

# See what doup would do.
doup update --local --dry-run

# Do it: push branches & open, update or close pull requests.
doup update --local
```

This assumes the repo's `doup.yaml` shares the token with every plugin through its top-level `with`, as a secret:

```yaml
with:
  github_token: ${secret:github_token}
```

Secrets & every other bot config setting can also come from a `doupbot.yaml` in or above the current dir, see
[doup-config](projects/config/README.md).

The token needs permission to manage pull requests (& the doup branches) of the repo. If the repo is also listed in a
`doupbot.yaml`, that entry's `auth` (or the bot config's top-level `auth`) is used for git instead.

Repos match whatever the transport, & the listed repo's origin is the one cloned, so a checkout with an SSH origin can
be updated over HTTPS with the token, without any bot config file:

```sh
export GITHUB_TOKEN=$(gh auth token)
DOUP_BOT_REPOS__0__ORIGIN=https://github.com/owner/repo.git \
DOUP_BOT_REPOS__0__AUTH__USER=x-access-token \
DOUP_BOT_REPOS__0__AUTH__PASS='${env:GITHUB_TOKEN}' \
  doup update --local --dry-run
```
