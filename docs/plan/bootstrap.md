# Plan: building vouch from `docs/brief.md`

Status: accepted by the user for an autonomous build, 2026-12-08.

Method: the `agentic-project-setup` skill (bootstrap mode), with two changes the user asked for:

- **The checks are left out.** The skill's bash gate (`scripts/check`, `check-log`, `_log.sh`, `test-gate`, `.githooks/*`) is not installed here, and no check is proven failing for the harness. vouch *is* that gate's replacement; the bash version serves only as the reference, in `example/`. Until vouch can gate itself (end of M2), a branch lands when `cargo fmt --check`, `cargo clippy -- -D warnings` and `cargo test` pass on it, run by the merger, and an Opus review approved it.
- **Models:** every implementation agent (worker, merger, docs-writer, fix rounds) runs on **Sonnet**; every review (reviewer, docs-reviewer, spec/plan review) runs on **Opus**. No Opus worker, also not for the risky parts: there the Opus review comes before the merge, and a Sonnet worker that fails its checks twice is replaced by a fresh Sonnet worker with the reviewer's exact findings list.

## Reference material in `example/`

`example/` is its own git repository (3 commits): knowledge-fabric's checks, copied unchanged, on a minimal notes app (Go server, 27 `.go` files; React/TS web UI).

| What | Where | Used for |
|---|---|---|
| The old runner | `example/scripts/check` (533 lines): `steps_for` path table, `--plan`, `--only`, `--all`, `--dir`, short output, per-run logs, disk precondition | behaviour vouch must match or improve; source of the `vouch.toml` translation |
| The old record and judge | `example/scripts/_log.sh` (94), `scripts/check-log` (43) | record semantics (pass per tree, judge installed from main) |
| The old gate | `example/.githooks/pre-commit` (47), `.githooks/reference-transaction` (74) | the gate rules and edge cases (packed-refs, `branch -D`, rename onto main) |
| The old gate tests | `example/scripts/test-gate` (1,123 lines) | a catalogue of gate cases to port to vouch's Rust integration tests |
| The small project | the notes app with ~16 steps (`docs`, `openapi`, `go-lint`, `tidy`, `arch`, `go-test`, `biome`, `tsc`, `vitest`, `knip`, `e2e`, …) | shadow-mode comparison and a real end-to-end run in M3 |

Known state of the example (`example/EXAMPLE.md`): `openapi`, `migrations`, `client`, `suppressions`, `biome`, `tsc`, `vitest`, `knip` passed; `docs`, `arch`, `go-test`, `tidy`, `sized-tests` fail for example-only reasons; `e2e` needs Chromium outside the sandbox. For vouch this is fine: the shadow comparison is about *which* checks run, and the real runs use a mix of passing and failing steps on purpose.

Agents never change `example/` in place: they clone it to `/tmp/claude/vouch/example-<task>/` and work there. `example/` goes into vouch's `.gitignore`.

## Phase 0 — setup (orchestrator, no agents)

1. `CLAUDE.md` in phase-1 form (name vouch, one-line purpose, way-of-working bullets, pointer to the brief).
2. Brief: moved to `docs/brief.md`. Its open questions are answered under "Decisions" below and in `docs/decisions/0001`–`0003`; its 10 acceptance scenarios become the spec's acceptance checks in I-S1. Moving it to `docs/brief.md` is done.
3. Stack: already decided (Rust crate, one static binary, `cargo install`). Record it as `docs/decisions/0001-rust-binary.md`. Candidate crates (checked with Context7 before use): `clap` (CLI), `toml` + `serde` (config), `globset`/`ignore` (globs), `sha1` or `gix` for blob ids (or shelling to `git`; measured fast enough in the brief), `serde_json` (events, `--json`), `nix`/`libc` (process groups, kill), `tempfile` + `assert_cmd` (integration tests).
4. Settings and sandbox probe: propose the missing user settings (`templates/user-settings.md`), then probe inside the sandbox: `cargo build` with the shared `~/.cargo` registry and a target dir outside the repo, `cargo test`, `git init`/commit in a temp repo, `git worktree add`. Exact narrow settings for any block go to the user.
5. Install the harness from the skill templates **without the gate**. Done: `.claude/settings.json` (force-push and main-checkout reset denies, `bash-guard.sh` before every Bash call, `deny-permission-prompts.sh` rejecting **every** permission prompt for the main session and agents, logged to `/tmp/claude/vouch/permission-requests.log`) and `.claude/hooks/{bash-guard.sh,_lib.sh}`. Still to do: `.claude/agents/{worker,merger,reviewer,docs-writer,docs-reviewer}.md` (no screen-reviewer: no UI), models set as above. `after-edit.sh` runs `rustfmt` on the edited file only. Then `git init`, first commit, restart once so the agents are listed.

## Phase 1 — one light spec (Sonnet writes, Opus reviews)

Docs stay light in this project: one spec file, no area specs, no separate milestone files. This plan is the plan; increments are marked done in its tables. Technical debt is recorded only when it is critical (a wrong pass, a gate bypass, a lost or corrupt record), as a short list at the end of this file.

- **I-S1 spec** — `docs-writer` (Sonnet) writes `docs/specs/vouch.md`, a few pages at most: the `vouch.toml` format with one full example, the fingerprint rule, the record and event-log locations and line formats, the exact output lines, the `--json` shape for `run`/`plan`/`status`, and the 10 acceptance scenarios as the acceptance checks. Short `RF-`/`RN-` IDs only where a test cites them. `docs-reviewer` (Opus) holds it against `docs/brief.md`, this plan's decisions and the command interface. It must be in place before I-07. — done

## Milestones (each increment: one branch, one worktree, Sonnet worker → Opus review → Sonnet merger)

### M1 — the runner (no gate yet)
| ID | Increment | After |
|---|---|---|
| I-01 | Crate skeleton: `clap` CLI (`run`, `plan`, `status`, `hooks`), exit codes 0/1/2, `--dir <path>` accepted only as the last argument and for any repo with a `vouch.toml`, temp root under `$TMPDIR`; one integration test in a throwaway git repo — done | — |
| I-02 | Config: TOML load, checks/global/env/version inputs, `manual`, `covers`, `findings_exit`, `require`, `timeout`; errors on unknown names, `after` cycles, warning on globs matching nothing — done | I-01 |
| I-03 | Fingerprints: blob ids from index, dirty/untracked files, `ls-tree <commit>`; glob matching with `**` and `!`; env and version-command inputs; computed inputs — done | I-02 |
| I-04 | Record: store next to the git common dir, atomic append, shared by worktrees; lookup by fingerprint — done | I-03 |
| I-05 | Scheduler: parallel `jobs`/`auto`, `weight`, `after`, `not_with` (both ways), `exclusive`, `fail_fast`, "not run" propagation — done | I-02 |
| I-06 | Execution: process groups, timeout and Ctrl-C kill, per-check log files with retention, re-hash after the run and discard on change — done | I-04, I-05 |
| I-07 | Agent output: one line per check, failure excerpt (patterns + tail, ≤60 lines × 200 chars, <12 KB), warnings on pass, verdict line, `--json`; `plan` with reasons — done | I-06 |
| I-07b | Agent queries: `plan --branch [--base]`, `which <path>`, `run --files`, `list`, `explain`, `log`, `last`, `config check` — done | I-07 |
| I-07c | `vouch file <path>...` (per-file `on_file` checks for the after-edit hook) and `vouch init` — done | I-03 |
| I-08 | M1 acceptance: scenarios 1, 4, 5, 7, 8 as integration tests with stub checks — done | all above |

### M2 — the gate and the event log
| ID | Increment | After |
|---|---|---|
| I-09 | `status [<ref>]` from `ls-tree` fingerprints — done | M1 |
| I-10 | `hooks install`: installed binary path, hooks written outside the branch; `reference-transaction` (fast-forward only, no merge commits, every gained commit passes, no deletion) and `pre-commit` (direct paths, staged content checked; records nothing, spec section 9) — done | I-09 |
| I-11 | Event log: JSONL, atomic concurrent append, gate decisions; reader command (`vouch events`) — done | I-04 |
| I-11b | `hooks status`/`uninstall`, `vouch doctor`, `vouch prune` — done | I-10 |
| I-12 | Port the relevant cases of `example/scripts/test-gate` to Rust hook tests driving real `git` — done | I-10 |
| I-13 | Record trust: documented deny rule; refuse a record it cannot trust, if feasible — done | I-10 |
| I-14 | M2 acceptance: scenarios 2, 3, 6, 9, 10; then **vouch gates its own repo** (a `vouch.toml` with fmt/clippy/test) and replaces the interim cargo merge rule — done | all above |
| I-14b | Run events (run_start, check_start, check_end, run_end) from vouch run, spec section 4 — done | I-11 |

### M3 — the example as proof
| ID | Increment | After |
|---|---|---|
| I-15 | Translate `example/scripts/check`'s `steps_for` into `vouch.toml` for the example, including computed inputs for script tests (grep of test scripts that name a script) and `e2e-extended` as `manual` — done (`fixtures/example/vouch.toml`) | M2 |
| I-16 | Shadow comparison: a script that compares, per path, the example's `scripts/check --steps-for` with `vouch which` plus the computed inputs, over the changed and all tracked files of each real commit and synthetic diffs, and one branch scenario (`scripts/check --plan` against `vouch plan --branch`); lists every difference, bash-only is a wrong pass — done (`fixtures/example/shadow.py`) | I-15 |
| I-17 | Real run on a clone of the example: full run outside the sandbox (incl. `e2e` with Chromium), then a web-only change reruns only web checks; gate installed on the clone and scenario 9 repeated there — partly done, pending the user's run outside the sandbox: `e2e` (Chromium cannot launch inside: `bootstrap_check_in ... Permission denied`) and the gate cases `update-ref` to an unpassed commit, `update-ref -d` and a push refused and accepted (the sandbox blocked them). Done: on a clone of the example (`ex`, commit `1003847`) a full run passes 27 of 40 checks (`e2e` aside); the other 11 fail in the example itself (a trimmed copy without `deploy/`, `skills/`, `.claude/`, kf's lists), as the bash runner does. Scenario 9 ran on `gate2`, a clone with a 26-check config (`e2e` dropped, it needs Chromium; `scripts-guard` dropped, it needs a test section per script): it refused a merge commit, a `--no-verify` commit, a fast-forward to an unpassed commit and `branch -D`, and accepted a fast-forward to a passed commit. Under the full config only one unpassed fast-forward was repeated, on `ex`. A web-only edit on `gate2` ran exactly `client`, `suppressions`, `biome`, `tsc`, `vitest` and `knip`; all Go checks stayed cached | I-15 |
| I-18 | M3 acceptance: measured times (bash full run vs. vouch cold vs. vouch warm), README with install and the knowledge-fabric adoption steps — done for the README and the timings below; the timing with `e2e` follows the user's run of I-17 | all above |

M3 timings: one run each in I-17, in the sandbox, on a clone of the example at commit `d8b41a4` (with the `vouch.toml` commit `1003847`), the same check set on both sides: bash `scripts/check --only <steps>` against `vouch run`. The 26-check set is the gate config of `gate2` (the 27 checks that pass, minus `scripts-guard`). `e2e` failed at the Chromium launch on both sides, so the full-run figures exclude it; the timing with `e2e` is pending the user's run.

| Check set | bash `scripts/check --only <steps>` | vouch cold | vouch warm |
|---|---|---|---|
| Full config, 39 checks (`arch` left out of bash's `--only` and `not_run` in vouch after `go-test` failed) | 87.1 s | 41.1 s | 21.0 s (27 cached; the 12 failing checks rerun) |
| The 26 checks that pass in the sandbox | 55.7 s | 26.9 s | 0.65 s (all cached; vouch's `run_end` 0.649 s) |
| vouch's own repository, 3 checks (`fmt`, `clippy`, `test`) | n/a | n/a | 0.4 s (all cached, `vouch run`) |

The spec's only timing requirement is RN-FAST-1 (fingerprints of about 1,400 files under 0.2 s warm, without `computed` and `[versions]`). `scripts/bench` on a release build, 1,499 files, best of 5: `status` 0.138 s, `which` 0.076 s, `plan` 0.190 s, `run` with everything cached 0.200 s, `plan --branch` 0.241 s wall. RN-FAST-1 met: `scripts/bench` times whole commands, process start included, so each figure is an upper bound on fingerprinting; `plan`, which fingerprints every check of the worktree, takes 0.190 s (little headroom); `run` (0.200 s, also writes the run folder, the events and the hints) and `plan --branch` (0.241 s, also diffs against the base) do more than fingerprinting. The example's warm run of 0.65 s includes the `[versions]` commands, which RN-FAST-1 excludes. A cold vouch run takes about half the bash time; a second run reruns only checks without a pass.

Adoption in knowledge-fabric itself stays out of this repo, as the brief says.

### M4 — what the first trial needs

Spec: `docs/specs/vouch.md` (RF-AUD-*, RF-REC-3, RF-EXP-*, RF-STG-1, RF-CLI-2, RF-CLI-3, RF-GATE-3, AC-11 to AC-30), `docs/decisions/0004`. The spec and a review precede the code. An increment's ACs need no later increment.

| ID | Increment | ACs | After |
|---|---|---|---|
| I-19 | Fixes in code on `main` today: `GIT_GRAFT_FILE=/dev/null`, `-c core.commitGraph=false` and `-c advice.graftFileDeprecated=false` in every git call, the order of RF-CLI-3, `git branch -M` test — done | AC-21 (gate part), AC-22 (`status <ref>`), AC-29 | M3 |
| I-20 | Latest result decides: record reading, `plan` reason `failed`, covering that ends, `prune` rule — done | AC-11 | I-19 |
| I-21 | Audit (a): `status <ref> --since <base>`: range judging, violations incl. `error`/`merge`/root, changed-config list, text caps and the byte budget, `--json`. Until I-24 `gate` and `gate_reason` are `null` in `status` (not determined) and absent in `run`; until I-23 `pass_may_be_pruned` is `null`, `audited_written` is 0, `audit_note` is `null` and there is no causes sentence. Before `--since` uses the resolver: a local branch that points at a missing object is skipped in RF-CLI-3 and a tag of the same name is judged; it must be exit 2. A pseudo-ref that is itself a symbolic ref (`git symbolic-ref ORIG_HEAD refs/heads/main`) beside a branch of the same name is not recognised and the branch is judged; it must be exit 2 too. `status` prints at most 20 `missing` lines, then `... <n> more entries`, as the spec says; the code has no cap today — done | AC-12, AC-13 (without audited commits), AC-21 (audit part), AC-22 (`--since`), AC-23 (red landing), AC-25 | I-20 |
| I-22 | Audit (b): `--against <ref>` for `run`, `plan` and `status`; recovery — not done | AC-24, AC-23 (recovery), AC-22 (`--against`) | I-21 |
| I-23 | Audit (c): audited lines, `prune.json` (write order, corrupt file), the causes message (it names `--against`), `pass_may_be_pruned` — not done | AC-14, AC-15, AC-13 (audited commits), AC-23 (causes message) | I-22 |
| I-24 | Audit (d): gate-off warning, `gate`/`gate_reason` (the closed set), hook version marker and its comparison, crate version raised to 0.2.0 (no release candidate) — not done | AC-16 | I-23 |
| I-25 | Export (a): building the export as a small git repository (steps of section 2), `computed` in it for `status <ref>` and `pre-commit`, config allow list, shapes — not done | AC-17 (passes), AC-18, AC-26 (`status`, `pre-commit`), AC-27 (the test sets the quarantine variables of the push itself), AC-28 (shapes) | I-21 |
| I-26 | Export (b): `computed failed` reasons, partial-clone error, leftover export removal in `prune` — not done | AC-17 (`computed failed`), AC-28 (partial clone, leftovers) | I-25 |
| I-27 | `vouch run --staged` and the new `pre-commit`, `[env]` names with `GIT_` — not done | AC-19, AC-20, AC-26 (`run --staged`), AC-30 | I-24, I-26 |
| I-28 | Release workflow: `.github/workflows/release.yml` builds, tests and packages four targets on native runners when a `v*` tag is pushed, checks tag against `Cargo.toml` version, publishes archives with `SHA256SUMS` as one release (draft, upload, publish); README install and releasing notes — done | — | — |

Every branch that changes the scheduler, fingerprinting, record or hooks gets the Opus review before merge (the skill's rule for check scripts applies here to the whole product).

## Decisions (user, 2026-12-08)

1. **Which config judges a branch:** both. The gate requires every non-manual check of the protected branch's config **and** of the branch's own config, each with its own definition. A branch can add or tighten checks, not drop one.
2. **Flaky tests:** `retries = 0` by default, configurable per check; a pass after a retry counts but is shown and logged as `flaky`.
3. **Output format:** settled in I-S1 (spec plus JSON shape), reviewed by Opus, before I-07.
13. **Docs stay light:** one spec, this plan as the only plan file, tech debt only when critical.
4. **`needs`:** dropped for v1; only `after`.
5. **Bootstrap:** no special case; the first merge needs one full run, and `hooks install` says so.
6. **License:** MIT.
7. **Name and install:** `vouch`, one global binary (`cargo install --path .` into `~/.cargo/bin`), used by many projects, each with its own `vouch.toml` (TOML only).
8. **Primary users are agents** (Claude Code in sandboxed worktrees); humans second.
9. **Any directory:** `--dir <path>` accepts any directory whose git repository holds a `vouch.toml`. It is always the **last** argument (the parser refuses it anywhere else), so a permission rule such as `Bash(vouch run --dir *)` can allow it without allowing other trailing options.
10. **Per-file checks:** `vouch file <path>...` replaces `scripts/check-file` in the after-edit hook.
11. **Autonomy:** M1–M3 run without check-ins; I merge after the cargo checks and the Opus review; I stop only on a real blocker. `cargo install` and the example's browser run happen outside the sandbox. Every permission prompt is auto-rejected (`.claude/hooks/deny-permission-prompts.sh`), so those come back to the user as exact commands.
12. **Bash usage:** one short plain command per call, no long chains.

## Command interface (agent-first)

Default: `vouch` with no command is `vouch run`, the smart run: only checks whose input fingerprint has no recorded pass.

| Command | Purpose |
|---|---|
| `vouch [run]` | Smart run: run what has no pass for its current fingerprint; record results. |
| `vouch run --only <check>[,<check>...]` | Run exactly these checks (cache ignored for them, result still recorded). |
| `vouch run --all` | Every check including `manual` ones, cache ignored. |
| `vouch run --files <path>...` | Smart run limited to the checks whose inputs match these paths. |
| `vouch run --staged` | M4. Run the selected checks on a snapshot of the index in an export; record under the index fingerprint; the work tree and index stay untouched. |
| `vouch run --against <ref>` / `plan --against <ref>` / `status <ref> --against <ref>` | M4. Take the protected config from `<ref>` instead of the protected branch's tip (recovery of an audit: `vouch run --against <commit>^`). Never affects the gate. |
| `vouch plan` | What a smart run would run now and why (`go-test ← internal/x.go changed`), and what it skips as passed. Runs nothing. |
| `vouch plan --branch [--base <ref>]` | Which checks the branch's changes select since `merge-base <base> HEAD` (default base: the protected branch), work tree and untracked files included; the checks the changes touch (own inputs, global inputs, changed config, computed or no inputs), with the cache applied as in a smart run: "what does this branch need?" |
| `vouch which <path>...` | Which checks a file selects (its run checks and its `vouch file` checks), with the matching glob. Works for files that do not exist yet. |
| `vouch file <path>...` | Per-file fast checks (`on_file = "rustfmt {file}"`) for the after-edit hook; never cached; bounded output. |
| `vouch status [<ref>]` | Whether a commit passed (every required check has a pass for its fingerprint in that commit); exit 0/1; lists what is missing. |
| `vouch status <ref> --since <base>` | M4. The audit: every commit of `<base>..<ref>` has its passes, no merge commit, `<base>` an ancestor; lists weakened config; appends audited lines. |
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
