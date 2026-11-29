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

## Trying out a config locally

`doup update --local [DIR]` runs doup against the repo you have checked out (DIR defaults to the current dir), rather
than the repos in a bot config. Your `doup.yaml` & `doup.lock` are read as they are, uncommitted changes included, while
dependencies are updated from a fresh clone of the repo's `origin` default branch. Your checkout is never touched. Git
uses your own credentials (credential helpers, ssh-agent, ...), so no bot config is needed.

```sh
# See what doup would do.
GITHUB_TOKEN=$(gh auth token) doup update --local --dry-run

# Do it: push branches & open, update or close pull requests.
GITHUB_TOKEN=$(gh auth token) doup update --local
```

This assumes the repo's `doup.yaml` shares the token with every plugin through its top-level `with`, which may reference
env vars:

```yaml
with:
  github_token: ${env:GITHUB_TOKEN}
```

The token needs permission to manage pull requests (& the doup branches) of the repo. If the repo is also listed in a
`doupbot.yaml`, that entry's `auth` (or the bot config's top-level `auth`) is used for git instead.
