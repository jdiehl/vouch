# Future work

Nothing here is scheduled and none has an increment ID. These items came out of the first trial of vouch 0.1.0 in another repository. Each gets a spec change and a review before code. Names of keys and options are proposals. The order is the intended order.

## 1. Named input sets

- Why: checks repeat the same long input list, so the config becomes long and its diffs cannot be reviewed.
- Wanted: `[inputs] code = ["**", "!docs/**"]`, used as `inputs = ["@code", "!web/**"]`.
- `@name` is replaced in place and in order, so later `!` entries still apply.
- A set may use another set; a cycle or an unknown name is a config error.
- The fingerprint uses the expanded list, so moving a list into a set keeps all passes. `explain` shows the expanded list.
- Open: a glob that starts with `@` (`@types/**`) is valid today and would become an unknown set.
- Open: whether `@name` also works in `[global] inputs` and `[gate] direct_paths`.
- Done when: the same checks with and without sets have equal fingerprints.

## 2. `[versions]` per check

- Why: one changed tool version reruns every check. `[versions]` is also the only way to notice changes in files git ignores (such as `node_modules`), which is too costly while it affects all checks.
- Wanted: a key `versions = ["go"]` in a check names the entries that go into its fingerprint. Without the key all do, as now; `[]` means none; an unknown name is a config error.
- The audit's `weakened` list must report a change of this key (spec section 9 lists the compared keys).
- Done when: a changed `go` reruns the checks that name it and those without the key; a check with `versions = []` or only other names stays cached.

## 3. `--only` of a covering check records the covered one

- Why: after `vouch run --only big` (with `covers = ["small"]`) passes, `status` still says `missing small`, although a plain run that selects both records it.
- Wanted: whenever a covering check passes, `covered` is recorded for every check it covers, also with `--only` and when the covered one was not selected. The rules of spec sections 3 and 5 about a failure in the same run stay.
- This replaces the sentence "A covered check that is not selected is unaffected" in spec section 5.
- Unchanged: coverage does not chain, it is per config entry (local or protected), and no `covered` line is written if the covered check's inputs changed during the run.
- Done when: `vouch run --only big`, then `status` passes.

## 4. Shorter failure and refusal messages

- Why: agents pay for every line they read.
- Today: a refusal names up to 5 entries with their reasons, then "and N more" (`named` in `src/gate.rs`). The log starts with a `# vouch: <command>` line that the excerpt skips (only that one line), so when `run` has several lines, the lines after the first reach the excerpt (`src/run.rs` about line 837, `src/excerpt.rs` about line 176). A failing `require` prints the name and the whole command, without stderr (`src/run.rs` about line 1277).
- Wanted: the excerpt leaves out the check's own script.
- A refusal shows the count, the first few names and `vouch status` for the rest.
- A failing `require` shows the check's name and its stderr, not its command.
- Done when: a failing check with a multi-line `run` shows no line of its script; a refusal with 10 missing checks shows the count, the first names and `vouch status`; a failing `require` shows name and stderr, not the command.

## 5. `hooks install` names the `core.hooksPath` bypass

- Why: `git -c core.hooksPath=/dev/null ...` skips every hook and vouch cannot see it. The README says so, but whoever installs may not read that far.
- Wanted: one line at install: the hooks do not hold for a command that sets `core.hooksPath`, so deny that in the agent's permissions. No detection.
- The line also names the environment forms the README lists: `GIT_CONFIG_PARAMETERS` and `GIT_CONFIG_COUNT`.
- Done when: `hooks install` prints the line.

## 6. Exclusive checks across runs

- Why: `exclusive` holds only within one run. Two browser test runs in two worktrees of one repository compete for a port or fail on time limits.
- Wanted: a separate key, working name `repo_lock`, so that `exclusive` keeps its meaning. While such a check runs, no other run of the same repository runs one that conflicts with it.
- The waiting run prints one line with what it waits for (check, worktree).
- Waiting does not count towards `timeout`.
- The lock ends with its process, so a killed run leaves nothing to clean up.
- The exact semantics are open and need the spec first.
- Done when: two worktrees started at once give start, end, start, end; killing the holder lets the other go on.

## 7. One check per file of a glob

- Why: many script tests follow one pattern. Each needs its own block, and a new test without a block is silently never run.
- Wanted: `each = "scripts/test-*"` with `{file}` in `run` and `inputs`; it gives `script-test:test-gate` and so on.
- The checks are expanded from the files of the judged source (work tree, index or commit), each with its own fingerprint and record line.
- A new file adds a required check without a config change.
- `--only` accepts the full name, and the base name for all of them. File names are quoted safely.
- It needs a new name rule: `valid_name` in `src/config.rs` allows only `[a-z0-9][a-z0-9_-]*`, so `script-test:test-gate` is invalid today. The rule must cover capitals, dots and equal base names in two directories.
- A branch that deletes a file drops that file's check. This is an exception to "a branch cannot drop a check" (decision 0002, point 1) that the docs must state and that needs the user's decision.
- The user accepted this exception to decision 0002, point 1: deleting a matching file drops its check in one step, because the check is the file and the deletion shows in the diff.
- Largest item, last.
- Done when: a commit that adds a failing `scripts/test-new` is refused without a change of `vouch.toml`.

## 8. Faster test suite

- Why: the `test` check takes about 105–155s, and every change pays for it. About 570 tests in 23 test binaries plus unit tests (0.2.0).
- Target: speed, not the number of tests. About 10x faster (around 15s for the `test` check after a change to `src/`).
- Order: measure the time per binary and find the slow tests first; then for each slow test make it faster, combine it with tests that build the same setup, or replace its coverage more cheaply (a unit test of the function, the decision logic without git or processes, a smaller setup, a check folded into a fast test); remove a test only last. Merge the integration test files into one test binary (saves linking 23 times) as the last, separate commit.
- Rules: production code is not weakened for speed; test-only switches are off by default and cannot be set from `vouch.toml`; tests stay deterministic; every acceptance criterion keeps a test.
- Not wanted: a full mutation baseline (too slow for what it shows) or a target count of tests.
- The review checks each removed test that guarded a wrong pass or a gate bypass by breaking the code it covered and running the remaining suite; if nothing fails, the test comes back.
- Started once in December 2026 and stopped by the user before any change; to be run after M2, with no other branch changing tests at the same time.
- Done when: the `test` check is about 10x faster, and the report lists per slow test what was done and why.

## Small known points

Not blocking.

- On a case-insensitive disk with reftable, a tag `HEADS` or `Heads` still gives `ambiguous ref` (`src/run.rs`; the comparison should ignore ASCII case).
- A very long invalid command-line argument is echoed uncut by `clap`.
- The test suite has not run on Linux yet; the first time is with the release workflow of 0.2.0.
- GitHub retires the Ubuntu 22.04 runners on 17 April 2027, with planned job failures from 23 March 2027. Before then the two Linux release builds must run in an `ubuntu:22.04` container on 24.04 runners, or glibc 2.39 is accepted and the README changed.
- git's background auto maintenance (`maintenance.auto`) stays on for this repository. If lock conflicts appear ("unable to lock ref", `index.lock`) or half-done ref updates while agents merge in parallel, set `git config maintenance.auto false` and run `git maintenance run` by hand.

## Open from M1

The runs outside the sandbox for I-17 and I-18 are pending: see `docs/plan/M1.md`.

## Considered and not planned

These were considered after the trial and are not planned.

- Limiting the repositories vouch runs in (an allowlist in a user file).
- `due_paths` apart from the inputs.
- A switch that keeps `vouch.toml` out of broad globs such as `**`.
- Vouch's own version in the fingerprint. Instead: test cases with fixed expected fingerprints, so a changed rule without a new format tag (`vouch-fp-1` today) fails a test. One such test exists (`fingerprint_of_a_fixed_tree_is_pinned` in `src/fingerprint.rs`, one tree); more cases would cover each rule.
