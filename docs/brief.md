# Project brief: a check runner and merge gate for agent-driven repositories

Working name: open (the binary is called `<tool>` below).

## Why

Repositories worked on by coding agents (Claude Code and similar) need a gate: no change lands on the protected branch (`main`) unless its checks passed. Agents run the checks very often, in several git worktrees at once, and every needless rerun costs minutes and context.

The first user is the first adopting repository (Go server, TypeScript web UI, about 40 checks, a full run of about 7 minutes). It gates today with bash (`scripts/check`, `scripts/_log.sh`, `.githooks/pre-commit`, `.githooks/reference-transaction`), which:
- remembers passes only per whole git tree, and only for a clean working tree;
- picks checks from the diff since `merge-base main HEAD`, so a branch with server and web changes reruns the server checks after a web-only fix;
- reruns everything after a commit whose content was already checked while uncommitted.

`<tool>` replaces both the check runner and the gate, as one reusable tool that any repository configures with one file.

## Decisions taken

1. **Its own Rust crate and repo**, installed with `cargo install` (one static binary). Each repository holds only its config. The binary does not come from the branch it judges.
2. **It replaces the gate as well as the runner**: the git hooks call `<tool>`, which decides whether the protected branch may move.
3. **Results are cached per check, by input fingerprint**, not per commit or tree:
   - fingerprint = hash of (the check's resolved config entry, the global inputs, the blob ids of every file its input globs match, the declared environment inputs);
   - file hashes are git blob ids: tracked files from the index (`git ls-files -s`), dirty and untracked files hashed the way git hashes them, and a commit's files from `git ls-tree -r <commit>`, which needs no checkout. Measured on that repository (1,386 files): 0.01–0.04 s for each of these;
   - a check runs only if its fingerprint has no recorded pass. That one rule covers "rerun only what is left" (server checks already passed, web checks remain), "check, commit, check again: nothing runs", reverts, and sharing results between worktrees;
   - **a pass from a dirty working tree counts.** The inputs are hashed again after the run, and the result is thrown away if they changed during it. A partial commit (`git add -p`) gives different fingerprints, so its checks run again.
4. **Parallel by default, configurable.** Ordering and conflicts are declared per check, with no lock files:
   - `after = [...]`: starts once those have finished, if they run in this run. It orders checks and never selects one. If a check in `after` fails, the dependent check is reported "not run";
   - `needs = [...]` (if kept): selecting this check also selects those;
   - `not_with = [...]`: never at the same time; it holds in both directions, so declaring it on one side is enough;
   - `exclusive = true`: runs alone;
   - `[run] jobs = N | "auto"`, `fail_fast = true|false`, optional `weight` per check against `jobs`.
   - Conflicts hold only inside one run. There is no coordination between worktrees until a real need shows up.

## Requirements

### Config (one file in the repo, TOML suggested)
- Checks: name, `cmd` (a shell command), `inputs` (globs, `**` supported, `!` to exclude), and the ordering keys above.
- Global inputs that invalidate every check: the config file itself, lockfiles, a toolchain file.
- Inputs that are not files: environment variable values, and the output of version commands (`go version`, `node --version`). Gitignored files such as `node_modules` are covered only this way.
- Computed inputs, optional: a command that prints extra paths. The first adopting repository needs it because a script's tests are the test scripts that name it, found by grep.
- Opt-in checks that no change selects (`manual = true`): they run only when named or with `--all`, and the gate does not require them. Example: the extended browser tests with screenshots and an accessibility scan.
- One check may cover another (`covers = ["arch"]`): if both are selected, only the covering one runs.
- Result mapping: exit 0 is pass. A configurable exit code means "findings": reported, `<tool>` exits non-zero, but the result counts as passed for the gate. Anything else is a failure.
- Preconditions per check (`require = "<command>"`), for example enough free disk. If one fails, nothing runs, nothing is recorded, and the exit is a usage error.
- Timeout per check. On timeout or Ctrl-C the whole process group is killed.
- Loading the config fails on unknown check names, a cycle in `after`, or a glob that matches no file (a warning, at least).

### Commands (sketch)
- `<tool>` / `<tool> run`: runs the checks whose fingerprint has no pass, and records the results.
- `<tool> plan`: prints what would run and why ("go-test ← internal/server/x.go changed"), and what is skipped as already passed. Runs nothing.
- `<tool> run --only <check>...` and `<tool> run --all` (ignore the cache; includes manual checks).
- `<tool> status [<ref>]`: whether a commit passed (every non-manual check has a pass for its fingerprint in that commit). Exits 0 or 1.
- `<tool> --dir <worktree> ...`: acts on another worktree of the same repository and refuses any other directory. Agents cannot rely on `cd` carrying over between their shell calls.
- `<tool> hooks install`: installs the gate hooks.
- `--json` on `run`, `plan` and `status`.

### The gate
- The protected branch (configurable, default `main`) moves only forward (fast-forward), never to a merge commit, and only if every commit it gains passes `status`. Enforced in `reference-transaction`, so `--no-verify` does not skip it. Deletion of the branch is refused.
- Direct commits on the protected branch are allowed only for configured paths, such as docs. The staged content (not the working tree) is checked and recorded.
- The record of results can be written only by `<tool>` running outside the agent sandbox. Its location lies outside the worktrees, shared by all worktrees of the repository (default: next to the git common dir, configurable), so a repository can put a deny-edit rule on it. An agent that can edit the record can fake a pass.
- A branch must not bring its own judge: the hooks and the binary are installed, not read from the checked-out branch. Which config judges a branch is an open question (below).

### Output for agents
- One line per check: name, outcome (ok / fail / findings / skipped-cached / not run), seconds.
- For a failure: the lines that name a failure (`--- FAIL`, `FAIL`, `panic:`, `✘`, `×`, configurable patterns) plus the last lines. At most about 60 lines of at most 200 characters each, under 12 KB in total. Agent tools save larger output to a file the agent may not be able to read. Then the path of the full log.
- For a pass: only lines that name a warning (configurable pattern, at most 20).
- The full output of each check goes to its own log file per run. Only the last N runs per worktree are kept.
- The last line is the verdict; exit codes: 0 pass, 1 fail or findings, 2 usage or precondition.

### Event log
- Append-only JSONL, shared by all worktrees, written atomically (concurrent runs in several worktrees): run start/end, check start/end with outcome, seconds and fingerprint, cache hits, gate decisions (allowed / refused, with the reason).
- A reader command or a documented format, so other scripts can report on phases and times.

### Sandbox constraints (Claude Code on macOS)
- Agents' shell commands run in a sandbox. Browsers (Chromium for Playwright) cannot start inside it, and the record must not be writable from it. The user allowlists exactly one plain command to run outside the sandbox: `<tool> ...`. So `<tool>` must need no shell wrapper, no `cd &&` chain and no pipe to do its job.
- Temp files go under `$TMPDIR` or a configured temp root, never into the repository.

## Out of scope for v1
- CI integration: the first adopting repository's CI runs no checks; the gate is local.
- Remote or shared caches between machines.
- Locks between worktrees.

## Open questions (decide before or early in the build)
1. **Which config judges a branch:** the branch's own (as the first adopting repository does today: a branch may change its checks) or the protected branch's? A branch that deletes a check would otherwise pass more easily.
2. **Flaky tests:** retry a failed check once (configurable)? Record a pass that only came on a retry as "flaky" in the log and the output?
3. **Output format details:** the exact text lines, and the JSON schema.
4. **`needs`:** keep it, or have only `after`?
5. **Bootstrap:** the first run on a repository with no record. Should the gate require a full pass of the protected branch first?

## Acceptance scenarios
1. A branch changes `internal/a.go` and `web/b.ts`. Run: Go and web checks run. Change `web/b.ts` again. Run: only the checks whose inputs match `web/b.ts` run; the Go-only checks are skipped as cached.
2. Run on a dirty tree, all pass. Commit everything. Run: nothing runs. The gate lets the protected branch fast-forward to the commit without running anything.
3. Run on a dirty tree, then commit only part of it (`git add -p`). The gate refuses until the checks whose fingerprints changed have run.
4. A file changes while a check that reads it is running: the result is not recorded.
5. A revert to an earlier content: its checks are skipped as passed.
6. Two worktrees run at once: both records are complete and the event log holds no broken lines.
7. `not_with` and `after` are respected with `jobs = 8`. A cycle in `after` fails the config load.
8. A failing check shows at most about 60 lines and the path of its full log. Its output in the agent's tool result stays under 12 KB.
9. `git merge` of a non-fast-forward, `--no-verify`, `branch -D main`, `update-ref` to an unpassed commit: all refused by the gate.
10. The record cannot be changed by a sandboxed process (documented setup, plus a test that the tool refuses a record it cannot trust, if feasible).

## Testing approach
- Integration tests in throwaway git repositories (temp dirs) with stub checks (`sh -c 'exit 0'`, sleeps, files written), covering every scenario above.
- Hook tests drive real `git` commands against an installed gate.

## Adoption in the first adopting repository (later, in that repo)
- Translate `steps_for` in `scripts/check` into the config, including the computed inputs for script tests.
- Shadow mode first: run both the bash check and `<tool> plan` for a while, and compare which checks each would run.
- Then switch the hooks and remove `scripts/check`, `scripts/_log.sh`, `scripts/check-log` and their tests (`scripts/test-gate`, 1,123 lines), with a decision record.
