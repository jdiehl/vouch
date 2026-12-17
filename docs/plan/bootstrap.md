# Plan: building vouch from `docs/brief.md`

Status: accepted by the user for an autonomous build, 2026-12-08.

This file holds the shared part of the plan and is the index of the plan files. Increments are marked done in the tables of the milestone files.

| File | State |
|---|---|
| `docs/plan/M1.md` | The first build, vouch 0.1.0, in three parts. Done, except the user's runs outside the sandbox for I-17 and I-18. |
| `docs/plan/M2.md` | What the first trial needs, vouch 0.2.0. Current work. |
| `docs/plan/future.md` | Future work after the trial. Nothing scheduled. |

Old names: commit messages and `docs/decisions/0003` use the earlier four milestones. Old M1, M2 and M3 are M1 parts 1 to 3; old M4 is M2. The test files `tests/acceptance_m1.rs` (AC-1, 4, 5, 7, 8) and `tests/acceptance_m2.rs` (AC-2, 3, 6, 9, 10) keep the old names and belong to M1 parts 1 and 2; the acceptance checks of M2 (AC-11 on) do not go there.

Each increment: one branch, one worktree, Sonnet worker → Opus review → Sonnet merger.

Method: the `agentic-project-setup` skill (bootstrap mode), with two changes the user asked for:

- **The checks are left out.** The skill's bash gate (`scripts/check`, `check-log`, `_log.sh`, `test-gate`, `.githooks/*`) is not installed here, and no check is proven failing for the harness. vouch *is* that gate's replacement; the bash version serves only as the reference, in `example/`. Until vouch can gate itself (end of M1 part 2), a branch lands when `cargo fmt --check`, `cargo clippy -- -D warnings` and `cargo test` pass on it, run by the merger, and an Opus review approved it.
- **Models:** every implementation agent (worker, merger, docs-writer, fix rounds) runs on **Sonnet**; every review (reviewer, docs-reviewer, spec/plan review) runs on **Opus**. No Opus worker, also not for the risky parts: there the Opus review comes before the merge, and a Sonnet worker that fails its checks twice is replaced by a fresh Sonnet worker with the reviewer's exact findings list.

Every branch that changes the scheduler, fingerprinting, record or hooks gets the Opus review before the merge (the skill's rule for check scripts applies here to the whole product).

Technical debt is recorded only when it is critical (a wrong pass, a gate bypass, a lost or corrupt record), as a short list at the end of this file. None is recorded.

## Reference material in `example/`

`example/` is its own git repository (3 commits): knowledge-fabric's checks, copied unchanged, on a minimal notes app (Go server, 27 `.go` files; React/TS web UI).

| What | Where | Used for |
|---|---|---|
| The old runner | `example/scripts/check` (533 lines): `steps_for` path table, `--plan`, `--only`, `--all`, `--dir`, short output, per-run logs, disk precondition | behaviour vouch must match or improve; source of the `vouch.toml` translation |
| The old record and judge | `example/scripts/_log.sh` (94), `scripts/check-log` (43) | record semantics (pass per tree, judge installed from main) |
| The old gate | `example/.githooks/pre-commit` (47), `.githooks/reference-transaction` (74) | the gate rules and edge cases (packed-refs, `branch -D`, rename onto main) |
| The old gate tests | `example/scripts/test-gate` (1,123 lines) | a catalogue of gate cases to port to vouch's Rust integration tests |
| The small project | the notes app with ~16 steps (`docs`, `openapi`, `go-lint`, `tidy`, `arch`, `go-test`, `biome`, `tsc`, `vitest`, `knip`, `e2e`, …) | shadow-mode comparison and a real end-to-end run in M1 part 3 |

Known state of the example (`example/EXAMPLE.md`): `openapi`, `migrations`, `client`, `suppressions`, `biome`, `tsc`, `vitest`, `knip` passed; `docs`, `arch`, `go-test`, `tidy`, `sized-tests` fail for example-only reasons; `e2e` needs Chromium outside the sandbox. For vouch this is fine: the shadow comparison is about *which* checks run, and the real runs use a mix of passing and failing steps on purpose.

Agents never change `example/` in place: they clone it to `/tmp/claude/vouch/example-<task>/` and work there. `example/` goes into vouch's `.gitignore`.

## Decisions (user, 2026-12-08)

1. **Which config judges a branch:** both. The gate requires every non-manual check of the protected branch's config **and** of the branch's own config, each with its own definition. A branch can add or tighten checks, not drop one.
2. **Flaky tests:** `retries = 0` by default, configurable per check; a pass after a retry counts but is shown and logged as `flaky`.
3. **Output format:** settled in I-S1 (spec plus JSON shape), reviewed by Opus, before I-07.
13. **Docs stay light:** one spec, the plan only in `docs/plan/` (one file per milestone plus future work; user, 2026-12-17), tech debt only when critical.
4. **`needs`:** dropped for v1; only `after`.
5. **Bootstrap:** no special case; the first merge needs one full run, and `hooks install` says so.
6. **License:** MIT.
7. **Name and install:** `vouch`, one global binary (`cargo install --path .` into `~/.cargo/bin`), used by many projects, each with its own `vouch.toml` (TOML only).
8. **Primary users are agents** (Claude Code in sandboxed worktrees); humans second.
9. **Any directory:** `--dir <path>` accepts any directory whose git repository holds a `vouch.toml`. It is always the **last** argument (the parser refuses it anywhere else), so a permission rule such as `Bash(vouch run --dir *)` can allow it without allowing other trailing options.
10. **Per-file checks:** `vouch file <path>...` replaces `scripts/check-file` in the after-edit hook.
11. **Autonomy:** M1 (all three parts) runs without check-ins; I merge after the cargo checks and the Opus review; I stop only on a real blocker. `cargo install` and the example's browser run happen outside the sandbox. Every permission prompt is auto-rejected (`.claude/hooks/deny-permission-prompts.sh`), so those come back to the user as exact commands.
12. **Bash usage:** one short plain command per call, no long chains.

## Command interface (agent-first)

Default: `vouch` with no command is `vouch run`, the smart run: only checks whose input fingerprint has no recorded pass.

| Command | Purpose |
|---|---|
| `vouch [run]` | Smart run: run what has no pass for its current fingerprint; record results. |
| `vouch run --only <check>[,<check>...]` | Run exactly these checks (cache ignored for them, result still recorded). |
| `vouch run --all` | Every check including `manual` ones, cache ignored. |
| `vouch run --files <path>...` | Smart run limited to the checks whose inputs match these paths. |
| `vouch run --staged` | M2. Run the selected checks on a snapshot of the index in an export; record under the index fingerprint; the work tree and index stay untouched. |
| `vouch run --against <ref>` / `plan --against <ref>` / `status <ref> --against <ref>` | M2. Take the protected config from `<ref>` instead of the protected branch's tip (recovery of an audit: `vouch run --against <commit>^`). Never affects the gate. |
| `vouch plan` | What a smart run would run now and why (`go-test ← internal/x.go changed`), and what it skips as passed. Runs nothing. |
| `vouch plan --branch [--base <ref>]` | Which checks the branch's changes select since `merge-base <base> HEAD` (default base: the protected branch), work tree and untracked files included; the checks the changes touch (own inputs, global inputs, changed config, computed or no inputs), with the cache applied as in a smart run: "what does this branch need?" |
| `vouch which <path>...` | Which checks a file selects (its run checks and its `vouch file` checks), with the matching glob. Works for files that do not exist yet. |
| `vouch file <path>...` | Per-file fast checks (`on_file = "rustfmt {file}"`) for the after-edit hook; never cached; bounded output. |
| `vouch status [<ref>]` | Whether a commit passed (every required check has a pass for its fingerprint in that commit); exit 0/1; lists what is missing. |
| `vouch status <ref> --since <base>` | M2. The audit: every commit of `<base>..<ref>` has its passes, no merge commit, `<base>` an ancestor; lists weakened config; appends audited lines. |
| `vouch list` | The checks: name, manual, `after`/`not_with`, timeout, last result for the current fingerprint. |
| `vouch explain <check>` | The check's fingerprint inputs: matched files, env values, version outputs, computed inputs; why it is or is not cached. |
| `vouch log [<check>] [--run <id>]` | Re-print the bounded excerpt of the last (or named) run, plus the full-log path; reads logs agents cannot reach in the sandbox. |
| `vouch last` | The last run's summary again, without running anything. |
| `vouch config check` | Validate `vouch.toml` (unknown names, `after` cycles, globs matching nothing) without running. |
| `vouch init` | Write a starter `vouch.toml`, detecting the stack (Cargo, Go, pnpm/npm). |
| `vouch hooks install` / `hooks status` / `hooks uninstall` | Install, show or remove the gate hooks (binary path pinned, not read from the branch). |
| `vouch doctor` | Check the setup: binary on PATH, hooks installed and current, record location writable here and not inside a worktree, config valid. |
| `vouch events [--since <time>] [--json]` | Read the event log. |
| `vouch prune` | Drop old run logs and records of fingerprints no longer reachable. |

Global options on every command: `--json` (stable schema), `--jobs <n>`, `--fail-fast` / `--no-fail-fast`, `--config <file>`, `--quiet`, and `--dir <path>` as the last argument. Exit codes: 0 pass, 1 fail or findings, 2 usage, config or precondition error. No colour when not on a terminal. No shell wrapper, `cd`, or pipe is ever needed.
