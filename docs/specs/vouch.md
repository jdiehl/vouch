# vouch: spec

Source: `docs/brief.md` (why, scenarios), `docs/plan/bootstrap.md` (decisions, command interface), `docs/decisions/0001`, `0002`. This spec fixes formats and rules; where it is silent, the plan and the brief hold.

## Requirements

Defined here once; the sections give the exact format and cite the ID.

- RF-FP-1: A check runs only if its fingerprint has no recorded pass (section 2).
- RF-FP-2: A pass from a dirty working tree counts; inputs are hashed again after the run and the result is discarded if they changed (sections 2, 5).
- RF-REC-1: The record lives under the git common dir, is shared by all worktrees and is appended atomically (section 3).
- RF-REC-2: A record that vouch cannot trust is refused with exit 2 (section 9).
- RF-SCH-1: `after` orders only; `not_with` is symmetric; `exclusive` runs alone; none of them holds across runs (section 6).
- RF-OUT-1: Output of a failing check in the tool result is at most 60 lines of at most 200 characters and under 12 KB (section 7).
- RF-CLI-1: `--dir <path>` is accepted only as the last argument; elsewhere exit 2 (section 8).
- RF-GATE-1: The protected branch moves only by fast-forward, gains no merge commit, and every gained commit passes `status` under both configs (section 9).
- RF-GATE-2: The gate is enforced in `reference-transaction`; `--no-verify` does not skip it (section 9).
- RN-EVT-1: Record and event-log lines are written with one `write` call of at most 4096 bytes on an `O_APPEND` file, so concurrent runs never interleave lines.
- RN-FAST-1: Computing all fingerprints of a repository of about 1,400 files takes under 0.2 s warm.
- RN-NOSHELL-1: No command needs a shell wrapper, `cd`, or a pipe.

## 1. `vouch.toml`

One file at the top directory of a worktree, TOML only. `--config <file>` replaces the path. For a commit other than the checkout, the config is read with `git show <commit>:vouch.toml`. Unknown keys, wrong types, unknown check names in `after`/`not_with`/`covers`, an `after` cycle, a `covers` cycle, a duplicate name, `jobs = 0`, or an invalid glob or regex: exit 2 with the message `vouch: vouch.toml: <problem>`. A glob matching no file is a warning only: `vouch: warning: check <name>: input <glob> matches no file`.

Top-level keys (all optional):

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[run] jobs` | integer >= 1 or `"auto"` | `"auto"` | parallel slots; `auto` = available CPU cores |
| `[run] fail_fast` | bool | `false` | on the first failure, running checks are killed (not recorded), unstarted checks are "not run" |
| `[run] keep_runs` | integer | `10` | run-log folders kept per worktree |
| `[run] fail_patterns` | regex list | `["--- FAIL", "^FAIL", "panic:", "✘", "×", "(?i)\\berror\\b"]` | lines named in a failure excerpt |
| `[run] warn_patterns` | regex list | `["(?i)\\bwarning\\b"]` | lines shown for a pass (at most 20) |
| `[global] inputs` | glob list | `[]` | files that change every fingerprint; the config file is always one |
| `[env] <NAME>` | `true` | | the value of this environment variable is an input (unset counts as an empty, marked value) |
| `[versions] <name>` | command string | | the stdout+stderr of this command is an input |
| `[gate] branch` | string | `"main"` | the protected branch |
| `[gate] direct_paths` | glob list | `[]` | paths a direct commit on the protected branch may touch (section 9) |
| `[check.<name>]` | table | | one check; `<name>` matches `[a-z0-9][a-z0-9_-]*` |

Keys of `[check.<name>]`. `run` or `on_file` (or both) is required.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `run` | string | | shell command (`sh -c`) in the top directory of the worktree |
| `inputs` | glob list | `[]` | repo-relative globs; `**` crosses directories; a leading `!` excludes; evaluated in order, the last match wins |
| `on_file` | string | | per-file command for `vouch file`; `{file}` is replaced by the quoted path; matched against `inputs` |
| `manual` | bool | `false` | runs only when named (`--only`) or with `--all`; not required by `status` |
| `covers` | name list | `[]` | if this and a covered check are both selected, only this one runs; the covered check counts as passed when this one has a pass at the same commit |
| `findings_exit` | integer | none | exit code meaning "findings"; counts as a pass for the gate, `vouch` still exits 1 |
| `require` | string | none | precondition command; non-zero exit: nothing runs, nothing is recorded, exit 2 |
| `timeout` | duration (`"90s"`, `"10m"`) | `"30m"` | kill after this |
| `retries` | integer | `0` | extra attempts after a failure |
| `after` | name list | `[]` | start only after these finished, if they run in this run |
| `not_with` | name list | `[]` | never at the same time as these (both directions) |
| `exclusive` | bool | `false` | runs alone |
| `weight` | integer >= 1 | `1` | slots taken against `jobs`; capped at `jobs` |
| `computed` | string | none | command printing extra input paths, one per line, repo-relative; run in the top directory of the worktree (for a ref other than the checkout: in a temporary `git archive` export under `$TMPDIR`) |

Example:

```toml
[run]
jobs = "auto"
fail_fast = false

[global]
inputs = ["vouch.toml", "go.mod", "go.sum", "web/pnpm-lock.yaml", "rust-toolchain.toml"]

[env]
GOFLAGS = true

[versions]
go = "go version"
node = "node --version"

[gate]
branch = "main"
direct_paths = ["docs/**", "*.md"]

[check.fmt]
run = "gofmt -l . | test -z \"$(cat)\""
inputs = ["**/*.go"]
on_file = "gofmt -l {file}"

[check.go-test]
run = "go test ./..."
inputs = ["**/*.go", "go.mod", "testdata/**", "!**/*_gen.go"]
timeout = "10m"
retries = 1
weight = 4
after = ["fmt"]

[check.arch]
run = "scripts/check-arch"
inputs = ["internal/**/*.go"]
covers = []

[check.scripts-test]
run = "scripts/run-script-tests"
inputs = ["scripts/**"]
computed = "grep -lE 'scripts/' scripts/test-*"
not_with = ["go-test"]

[check.e2e]
run = "pnpm --dir web exec playwright test"
inputs = ["web/**", "!web/**/*.md"]
manual = true
exclusive = true
require = "test $(df -k . | awk 'NR==2{print $4}') -gt 2000000"
```

## 2. Fingerprint

RF-FP-1, RF-FP-2. A fingerprint is a SHA-256, written as 64 lowercase hex characters, of this byte stream in this order, each field as `<tag> <length> <bytes>\n`:

1. `tool`: the string `vouch-fp-1`.
2. `def`: the resolved check definition: a JSON object of every key of the check with defaults filled in, keys sorted, no whitespace. `manual` and `weight` and `retries` are left out (they do not change what a pass means); the check name is included.
3. `global`: the sorted `(path, mode, blob)` triples of the files matched by `[global] inputs`.
4. `files`: the sorted `(path, mode, blob)` triples of the files matched by the check's `inputs` plus the paths its `computed` command printed (those that exist).
5. `env`: sorted `NAME=value` (or `NAME unset`) of `[env]`.
6. `versions`: sorted `name=output` of `[versions]` commands, trailing whitespace trimmed; a command that fails contributes `name=exit <code>`.

`mode` is `100644`, `100755` or `120000`. `blob` is the git object id of the content, in the repository's object format.

Where the blob ids come from (the source of the run):

- worktree (default for `run`, `plan`, `file`): a tracked file is its working-tree content, hashed as git does (`git hash-object`) when its stat differs from the index, else the index id; untracked files not ignored by git are included; ignored files are never matched.
- index (the `pre-commit` hook): `git ls-files -s`.
- commit (`status <ref>`, the gate): `git ls-tree -r <commit>`, no checkout.

A file deleted in the working tree, or absent from the index or commit, is not in the list: deleting a matched file changes the fingerprint, as does adding one. Config used by a fingerprint is the one of the same source (working file, index, or commit).

A fingerprint computed for a worktree and one computed for the commit that holds the same content are equal.

## 3. Record

RF-REC-1, RN-EVT-1. Location: `<git-common-dir>/vouch/record.jsonl`, shared by all worktrees of a repository; never inside a worktree. Only the user environment variable `VOUCH_RECORD_DIR` replaces the directory; `vouch.toml` cannot (a branch must not move its own record). Directory mode `0700`, file `0600`.

One JSON object per line, one `write` call, under 1 KB:

```json
{"v":1,"ts":"2026-12-08T10:15:00.123Z","check":"go-test","fp":"<64 hex>","outcome":"pass","flaky":false,"attempts":1,"secs":12.4,"run":"r-20261208T101500-a1b2c3","wt":"<worktree top dir>"}
```

`outcome` is `pass`, `findings` or `fail`. A line with an unknown `v`, or that does not parse, is ignored on read and counted by `vouch doctor`.

Lookup: the in-memory index of `(check, fp)` built by reading the file once per command. A check has a pass for a fingerprint if at least one line has that `check`, that `fp` and `outcome` of `pass` or `findings`. A later `fail` line does not remove an earlier pass (the same inputs passed once). `flaky` is `true` on a line whose pass came on attempt 2 or later; it stays a pass.

A result is recorded only when the run was not discarded (section 5) and the check was not run with `--only` on inputs that changed meanwhile. `--only` and `--all` results are recorded.

## 4. Run logs and event log

Run logs: `<git-common-dir>/vouch/logs/<worktree-id>/<run-id>/<check>.log` (stdout and stderr interleaved, plus one header line `# vouch: <command>`). `<worktree-id>` is the first 12 hex characters of the SHA-256 of the worktree top directory. Run id: `r-<UTC yyyymmddThhmmss>-<6 hex>`. After a run, only the newest `[run] keep_runs` folders of that worktree stay. `vouch prune` removes folders of worktrees that no longer exist. A failure output names the log path; `vouch log` prints the excerpt again.

Event log: `<git-common-dir>/vouch/events.jsonl`, append-only, same rules as the record (RN-EVT-1). Common fields: `v` (1), `ts`, `kind`, `wt`. Kinds:

| `kind` | Further fields |
|---|---|
| `run_start` | `run`, `cmd` (the vouch command), `checks` (selected names), `source` |
| `check_end` | `run`, `check`, `fp`, `outcome` (`ok`, `fail`, `findings`, `cached`, `not_run`, `discarded`), `flaky`, `attempts`, `secs`, `log` |
| `run_end` | `run`, `verdict` (`pass`, `fail`), `exit`, `secs` |
| `gate` | `hook` (`reference-transaction` or `pre-commit`), `ref`, `old`, `new`, `decision` (`allowed`, `refused`), `reason` (empty when allowed) |

A `cached` result writes a `check_end` with `secs` 0. `vouch events [--since <time>] [--json]` prints them: human form `<ts> <kind> <key=value ...>`; `--json` prints the lines unchanged. `--since` takes an RFC 3339 time or a duration such as `2h`.

## 5. Execution

- A check runs as `sh -c <run>` in its own process group (`setsid`); stdin is `/dev/null`; the environment is the caller's.
- On timeout, on Ctrl-C (SIGINT or SIGTERM to vouch), and on `fail_fast`: SIGTERM to the group, SIGKILL after 5 s. A timed-out check is `fail` with the note `timed out after <timeout>`. After Ctrl-C vouch records nothing for killed checks, prints the summary of what finished, and exits 1.
- Retries: a failed check (not `findings`, not a timeout) runs again up to `retries` times. A pass on attempt `n` >= 2 is a pass with `flaky: true`, shown as `ok` plus the note `flaky (passed on attempt <n>)`. All attempts write to the same log, separated by a line `# vouch: attempt <n>`.
- After a check ends, its fingerprint is computed again from the same source. If it differs, the result is `discarded`: nothing is recorded, the line shows `discarded` with the note `inputs changed during the run`, and the verdict is `fail` (exit 1).
- `require` runs before any check starts; the first failing one prints `vouch: precondition for <name> failed: <command>` and exits 2.
- `run` selects the non-manual checks with no pass for their current fingerprint (`--only`: exactly these, any, cache ignored; `--all`: all including manual, cache ignored; `--files`: the smart run limited to checks whose `inputs` match a path). A covered check is shown `covered` when its coverer is selected.

## 6. Scheduler

RF-SCH-1.

- `jobs` slots; a check takes `weight` slots (at most `jobs`); it starts when enough slots are free and no rule below blocks it. Start order among ready checks: declaration order in the file.
- `after`: a check starts once every listed check that is selected in this run has finished. A listed check that is not selected (cached, manual not named) does not wait. If a predecessor ended `fail` or `discarded`, or was itself "not run", the dependent is "not run" (note `after <name> failed`) and is not recorded. A predecessor with `findings` does not block.
- `not_with`: two checks with a `not_with` link in either direction never run at the same time.
- `exclusive`: runs when nothing else runs; nothing starts while it runs.
- `fail_fast`: see section 1. Without it, independent checks keep running after a failure.
- Nothing is shared with other runs: two simultaneous runs ignore each other's conflicts.

## 7. Output

Plain text without colour when not a terminal. Every line of the tool result is at most 200 characters (longer: cut and `…`). `--quiet` prints only the verdict line.

### `run`

```
vouch: run r-20261208T101500-a1b2c3: 3 to run, 2 cached
ok        fmt         1.2s
fail      go-test     12.4s
    | --- FAIL: TestX (0.00s)
    |     x_test.go:12: want 1, got 2
    | ... 31 more lines that name a failure
    | ... the last 20 of 140 lines:
    | <tail lines>
    log: /path/to/go-test.log
ok        tsc         4.0s   flaky (passed on attempt 2)
findings  lint        3.1s   exit 3
cached    clippy      -
not run   e2e         -      after go-test failed
covered   arch        -      by go-test
vouch: fail: 1 failed (go-test), 1 findings (lint), 1 not run, 2 cached (13.1s)
```

- Line: `<outcome padded to 8> <name padded to the longest name> <seconds>s` (`-` for cached, not run, covered), then an optional note after three spaces. Outcomes: `ok`, `fail`, `findings`, `cached`, `not run`, `covered`, `discarded`.
- Lines of an ok check that match `warn_patterns` follow, indented as `    | `, at most 20, then `    | ... <n> more lines that name a warning`.
- RF-OUT-1. For `fail` and `findings`: matching lines of `fail_patterns` (the first 30), then the tail so that the excerpt has at most 60 lines; skipped runs are marked by `... <n> more lines that name a failure` and `... the last <k> of <n> lines:`. If the excerpt exceeds 11,000 bytes, the tail shrinks first, then the matching lines. Then `    log: <absolute path>`.
- Verdict line, always last: `vouch: pass: <counts> (<secs>s)` or `vouch: fail: <counts> (<secs>s)`; counts are the non-zero ones of `<n> failed (<names>)`, `<n> findings (<names>)`, `<n> not run`, `<n> discarded`, `<n> ok`, `<n> cached`, joined by `, `. Nothing to run: `vouch: pass: nothing to run, <n> cached (0.0s)`.
- Exit: 0 `pass` with no findings; 1 any `fail`, `findings`, `discarded` or Ctrl-C; 2 usage, config or precondition.

### `plan`

```
vouch plan: 2 to run, 3 cached, 1 manual
run     go-test   internal/server/x.go changed
run     tsc       no pass recorded
cached  fmt       passed 2026-12-08T10:15:00Z
manual  e2e
covered arch      by go-test
```

Line: `<action padded to 7> <name padded> <reason>`. Reasons for `run`: `<path> changed` (up to 3 paths, then `and <n> more`; also `added`, `removed` as `<path> added`), `config changed`, `global input <path> changed`, `env <NAME> changed`, `version <name> changed`, or `no pass recorded`. The reasons compare with the hint file `<git-common-dir>/vouch/hints/<check>.json` written after each run (the file map and component digests of the last fingerprint); the hint is untrusted and never decides a pass. `plan --branch [--base <ref>]` ignores the cache and lists as `run` every check whose inputs match a file changed since `merge-base <base> HEAD`, with `<path> changed`. Exit 0 always (2 on errors).

### `status [<ref>]` (default `HEAD`)

```
missing  go-test   protected branch config
missing  tsc       commit config
vouch status: fail: 2 of 14 checks without a pass at 1a2b3c4 (go-test, tsc)
```

One `missing` line per check lacking a pass (`<outcome padded to 8> <name> <config>`; `<config>` is `protected branch config` or `commit config`). Verdict `vouch status: pass: <n> checks passed at <short sha>`. Exit 0 or 1. The two configs are those of section 9.

### `which <path>...`

One line per path and check: `<path>: run <name> (<glob>)` or `<path>: file <name> (<glob>)`; none: `<path>: no check`. `<glob>` is the last matching positive glob. Exit 0.

### `file <path>...`

For each path, each check with `on_file` whose `inputs` match: `ok <name> <path> <secs>s` or `fail <name> <path> <secs>s` followed by the excerpt of section 7 (`run`) without a `log:` line (the output is not kept), then `vouch file: pass` or `vouch file: fail`. No match: `vouch file: no check for <path>`, pass. Never cached, never recorded. Exit 0/1.

### `--json`

`run`, `plan` and `status` print one JSON object (one line) and nothing else on stdout. Field names are fixed; `schema` is `1` and only changes with a breaking change. Optional fields are `null`, never absent.

```json
{"schema":1,"command":"run","run":"r-...","verdict":"fail","exit":1,"secs":13.1,
 "checks":[{"name":"go-test","outcome":"fail","secs":12.4,"fp":"<64 hex>","flaky":false,"attempts":1,
            "note":null,"log":"/path","excerpt":["--- FAIL: TestX"]}]}
{"schema":1,"command":"plan","branch":false,
 "checks":[{"name":"go-test","action":"run","reason":"internal/x.go changed","fp":"<64 hex>"}]}
{"schema":1,"command":"status","ref":"HEAD","commit":"<40 hex>","verdict":"fail","exit":1,
 "missing":[{"check":"go-test","config":"protected"}],
 "checks":[{"name":"go-test","config":"protected","pass":false,"fp":"<64 hex>"}]}
```

JSON `outcome` values: `ok`, `fail`, `findings`, `cached`, `not_run`, `covered`, `discarded`. `action` values: `run`, `cached`, `manual`, `covered`. `config` values: `protected`, `commit`.

## 8. CLI

The commands are those of the table "Command interface" in `docs/plan/bootstrap.md`; their purposes are not copied here. `vouch` alone is `vouch run`. `vouch hook <name>` is an internal command that the installed hooks call. Global options and exit codes are those of the plan, with:

- Exit 0 pass, 1 fail or findings, 2 usage, config, precondition or untrusted record.
- RF-CLI-1. `--dir <path>` is the last argument. It names any directory inside a git repository whose top directory holds `vouch.toml` (or the `--config` file); a worktree of that repository is acted on as such. Any other place, or `--dir` in another position (or twice): `vouch: --dir must be the last argument` / `vouch: <path>: no vouch.toml`, exit 2.
- Options not valid for a command: exit 2 with usage. `--jobs` overrides `[run] jobs`; `--fail-fast`/`--no-fail-fast` override `[run] fail_fast`.
- RN-NOSHELL-1. Paths in output are absolute where they name a file the agent may open.

## 9. Gate

`vouch hooks install` writes `reference-transaction` and `pre-commit`, each `#!/bin/sh`, a marker line `# vouch-managed`, and `exec '<absolute vouch path>' hook <name> "$@"` with the path of the running binary pinned. The directory is `<git-common-dir>/hooks`, or `core.hooksPath` if set and outside every worktree of the repository (inside a worktree: exit 2, because a branch could change it). A hook file without the marker is not overwritten (exit 2). If the pinned binary is missing at run time, the hook refuses (exit 1). It prints that the first merge needs one full `vouch run`. It runs outside the sandbox; the hooks and the binary are never read from the branch.

### `reference-transaction`

RF-GATE-1, RF-GATE-2. Acts in phase `prepared` on `refs/heads/<[gate] branch>` only; any other ref passes. The branch name is that of the protected branch's config at its current tip. For an update from `old` to `new`:

1. Deletion (`new` all zeros) is refused: `refused: <branch> is not deleted or renamed`. A rename onto the branch arrives as a deletion first. The one exception is `pack-refs` and `gc`: the deletion of the loose ref whose `old` is the value `packed-refs` holds.
2. `old` all zeros but the branch exists: `old` is the current value.
3. `new` must descend from `old` (`merge-base --is-ancestor`), else `refused: <new> is not on top of <branch>`.
4. No commit of `old..new` has more than one parent, else `refused: <commit> is a merge commit`.
5. Every commit of `old..new` passes `status` under the protected branch's config (the config at `old`) and under the commit's own config (`git show <commit>:vouch.toml`), else `refused: <commit> has no pass for <names> (<config>)`. A creation (no `old`) judges the tip's own config only.
6. Refusal prints to stderr `vouch: refused: <reason>` and exits 1; every decision is a `gate` event.

### `pre-commit`

Applies only when the current branch is the protected branch; otherwise it exits 0. If any staged path matches no `[gate] direct_paths` glob, it refuses: `vouch: refused: <path> may not be committed directly on <branch>`. Otherwise it runs the smart run with the index as source; the working-tree content of every file a check reads must equal the index, else `vouch: refused: <path> is changed but not staged`. A failing check refuses; passes are recorded.

### Record trust

RF-REC-2. vouch writes the record and the event log only as the owner of a directory with mode `0700` and files `0600`, no symlinks in the path; any other state (wrong owner, group/other-writable, symlink) is `vouch: record <path> is not trustworthy: <why>`, exit 2, and the gate refuses. The repository documents this deny rule for the sandbox, which `vouch doctor` checks as far as it can: agents must be unable to write `<git-common-dir>/vouch/**` and `<git-common-dir>/hooks/**` (for Claude Code: `Edit` deny rules on these paths, no write access to them in the sandbox), and the only allowlisted way to change the record is running `vouch` outside the sandbox. vouch does not sign lines; the trust is the file system.

## 10. Acceptance checks

Each is a test in a throwaway git repository with stub checks.

- AC-1 (M1): a branch changes `internal/a.go` and `web/b.ts`; `run` runs the Go and web checks. After another change to `web/b.ts`, `run` runs only the checks whose inputs match it; the Go-only checks are `cached`.
- AC-2 (M2): `run` on a dirty tree passes; after committing everything, `run` runs nothing, and the protected branch fast-forwards to the commit with no check running.
- AC-3 (M2): `run` on a dirty tree, then commit only part of it (`git add -p`); the gate refuses until the checks whose fingerprints changed have passed.
- AC-4 (M1): a file a running check reads is changed during the run; the result is `discarded` and not recorded.
- AC-5 (M1): after a revert to earlier content, its checks are `cached`.
- AC-6 (M2): two worktrees run at once; all record and event lines parse and all results are present.
- AC-7 (M1): with `jobs = 8`, `not_with` and `after` are respected (observed by start/end timestamps); an `after` cycle fails the config load with exit 2.
- AC-8 (M1): a failing check prints at most 60 excerpt lines of at most 200 characters, under 12 KB in total, and its log path (RF-OUT-1).
- AC-9 (M2): a non-fast-forward `git merge`, a `--no-verify` commit or update, `git branch -D <branch>`, and `git update-ref` to an unpassed commit are refused (RF-GATE-1, RF-GATE-2).
- AC-10 (M2): the sandbox deny rule is documented (section 9), and `vouch` refuses a record or directory with the wrong owner, mode or a symlink (RF-REC-2).

## Decided in this spec

- The config file is `vouch.toml` at the top directory; the protected branch and `direct_paths` live in `[gate]`; `keep_runs` default 10.
- The check command key is `run`; `inputs` is evaluated in order, last match wins.
- A failed, discarded or "not run" predecessor makes an `after` dependent "not run"; `findings` does not.
- `fail_fast` kills running checks and does not record them.
- `manual`, `weight` and `retries` are left out of the fingerprint's definition part.
- Fingerprint is SHA-256 over tagged fields; file entries are `(path, mode, blob)`; a deleted file is simply absent.
- The record keeps `pass`, `findings` and `fail` lines; only the first two count as a pass; a later `fail` never removes a pass.
- The record directory moves only through the user env `VOUCH_RECORD_DIR`, never through `vouch.toml`.
- Logs live under the git common dir, `logs/<worktree-id>/<run-id>/`, so `vouch log` can read them outside the sandbox; the plan's temp root is not used for logs.
- A covered check counts as passed when its coverer has a pass at the same commit.
- Computed inputs for a ref other than the checkout run in a temporary `git archive` export.
- `plan` reasons come from an untrusted per-check hint file, which never decides a pass.
- Creation of the protected branch is judged by the commit's own config only.
- `pre-commit` refuses when a file checks read differs between the working tree and the index.
- `hooks install` refuses a `core.hooksPath` inside a worktree and never overwrites a hook without the `# vouch-managed` marker.
- `timeout` default is 30 minutes; kill is SIGTERM, SIGKILL after 5 s.
- Record trust is file-system trust (owner, mode, no symlink); lines are not signed.
- Exit 1 for a `discarded` result; Ctrl-C exits 1 and records nothing for killed checks.
