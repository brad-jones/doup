---
description: How to run Cargo commands in this repo with mbx.
applyTo: "**"
---

### Cargo Builds with mbx

We use [mbx (Mr Boxington)](https://mr-boxington.jdx.dev/), a shared cache for Cargo builds. It reuses compiler output
across checkouts, worktrees and CI, and keeps `target/` within a disk budget. mbx is installed by `pixi.toml`.

Never run `cargo` directly, prefix the same subcommand with `mbx` instead, via pixi (eg: `pixi run -- mbx test -p
doup-cli --bins`, `pixi run -- mbx clippy`). The Taskfile already does this, so prefer `task lint`, `task test` and
`task build` where they fit.

`cargo fmt` is not a build, so it's fine to run directly (eg: `pixi run -- cargo fmt --all`).

#### `target/` is managed by mbx

`target/` is a symlink into the mbx cache (`~/.cache/mbx`) & its files may be read-only hard links shared with the
cache. Do not delete or edit things inside it by hand to work around build errors. Use mbx's own commands instead:

- `mbx doctor` checks the installation, cache and toolchain.
- `mbx clean` removes this workspace's managed target.
- `mbx gc --dry-run` shows what would be pruned from the cache.
- `mbx stats` & `mbx tui` show cache usage & build activity.
