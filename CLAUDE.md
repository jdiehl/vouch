# vouch

A check runner and merge gate for agent-driven repositories: one globally installed Rust binary that runs a repo's checks (configured in its `vouch.toml`), caches each check's pass by input fingerprint, and lets the protected branch move only to commits that passed. Primary users are coding agents working in sandboxed git worktrees.

Open source (MIT), public on GitHub: `jdiehl/vouch`. Everything committed here, commit messages included, becomes public with the next push: no secrets, no personal data, no internal details of other projects.

Brief: `docs/brief.md`. Plan: `docs/plan/bootstrap.md` (index, decisions taken with the user, command interface), `docs/plan/M1.md`, `docs/plan/M2.md`, `docs/plan/future.md`.

## Way of working
- The main session orchestrates (talks to the user, verifies evidence); subagents do hands-on work and return evidence, each of the type made for its task (`.claude/agents/`).
- Models: implementation (`worker`, `merger`, `docs-writer`, fix rounds) always Sonnet; reviews (`reviewer`, `docs-reviewer`) always Opus. Name the model on every agent start. A Sonnet worker that fails its checks twice is replaced by a fresh Sonnet worker with the reviewer's exact findings.
- The user authorized an autonomous build of M1 and M2: merge each increment into the local `main` after `scripts/check` passes and an Opus review approved; stop only on a real blocker. Never push: the user pushes to `origin`.
- One increment = one worktree (`isolation: "worktree"` on the first agent; later agents get "Worktree: <path>") = one commit on `main` by `git merge --ff-only <branch>`, typed plain from the repository root, then `scripts/check-log main`.
- Every permission prompt is auto-rejected (`.claude/hooks/deny-permission-prompts.sh`, log in `/tmp/claude/vouch/permission-requests.log`). Commands that must run outside the sandbox (`cargo install --path .`, the example's browser tests) are handed to the user as exact commands.
- One short plain command per Bash call; no long chains.
- Show evidence (output), not claims. When corrected, propose a check that prevents the repeat.
- Docs stay light: one spec (`docs/specs/vouch.md`), the plan only in `docs/plan/` (one file per milestone plus `future.md`; increments marked done in the milestone tables), decision records only for major decisions, tech debt only when critical (wrong pass, gate bypass, lost or corrupt record).

## Checks (vouch gates its own repository: `vouch.toml`)
- `scripts/check [--only <name>...] --dir <worktree>` is the allowed entry point: it runs `vouch run` (`--dir` always last), i.e. `fmt`, `clippy` (warnings are errors) and `test`, only those whose inputs changed. `--list` is gone (`vouch list`). `scripts/check-log [<ref>]` is `vouch status <ref>` (default HEAD), exit code passed through. `cargo fmt --all` fixes formatting.
- `scripts/vouch <command> … --dir <path>` builds and runs any vouch command (plain `vouch` once installed). The wrappers (`check`, `check-log`, `report-branch`) always run the main checkout's vouch on the given `--dir`; a branch's own binary is only tested by its checks. `scripts/report-branch` is the merge report (commits, diffstat, `vouch status`). The orchestrator lands only branches whose `scripts/check-log` passes; once `vouch hooks install` has been run in the main checkout, the hooks refuse the rest.

## Things you can't see in the code
- `example/` is a separate git repository (ignored here): knowledge-fabric's bash checks (`scripts/check`, `_log.sh`, `.githooks/`, `scripts/test-gate`) on a small Go/TS notes app. Reference and test bed only; agents clone it to `/tmp/claude/vouch/<task>/` and never change it.
- Shell runs in a macOS sandbox. cargo uses the shared `~/.cargo` registry; build output goes to each worktree's `target/`. Linking prints `xcrun: couldn't create cache file` warnings in the sandbox (system temp dir not writable); harmless.
- Temp files: the literal path `/tmp/claude/vouch/`, never the repo.
- A Bash `cp`/`mkdir` into `.claude/` is denied by the sandbox; use the Write tool.
