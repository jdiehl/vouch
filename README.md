# vouch

A check runner and merge gate for repositories worked on by coding agents.

vouch runs a repository's checks, as configured in its `vouch.toml`, and remembers each check's pass by a fingerprint of its inputs. A check runs again only when its inputs changed, across commits, reverts and worktrees. Its git hooks let the protected branch (`main`) move only forward and only to commits whose checks passed.

## Status

In development. Nothing is built yet: the brief is in `docs/brief.md` and the build plan, with the planned command interface, in `docs/plan/bootstrap.md`.

## Install

Planned: `cargo install --path .` puts one `vouch` binary into `~/.cargo/bin`, used by every repository that has a `vouch.toml`.

## License

MIT, see `LICENSE`.
