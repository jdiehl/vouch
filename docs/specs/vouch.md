# vouch: spec

Source: `docs/brief.md` (why, scenarios), `docs/plan/bootstrap.md` (decisions, command interface), `docs/decisions/0001`, `0002`. This spec fixes formats and rules; where it is silent, the plan and the brief hold.

## Requirements

Defined here once; the sections give the exact format and cite the ID.

- RF-FP-1: A check runs only if its fingerprint has no recorded pass (section 2).
- RF-FP-2: A pass from a dirty working tree counts; inputs are hashed again after the run and the result is discarded if they changed (sections 2, 5).
- RF-REC-1: The record lives under the git common dir, is shared by all worktrees and is appended atomically (section 3).
- RF-REC-2: A record dir or file that vouch cannot trust is refused with exit 2 (section 9).
- RF-SCH-1: `after` orders only; `not_with` is symmetric; `exclusive` runs alone; none of them holds across runs (section 6).
- RF-OUT-1: The stdout of one command stays under 12 KB; an excerpt has at most 60 lines of at most 200 characters (section 7).
- RF-CLI-1: `--dir <path>` is accepted only as the last argument; elsewhere exit 2 (section 8).
- RF-GATE-1: The protected branch moves only by fast-forward, gains no merge commit, and every gained commit passes `status` under both configs (section 9).
- RF-GATE-2: The gate is enforced in `reference-transaction`; `--no-verify` does not skip it (section 9).
- RN-EVT-1: Record and event-log lines are written with one `write` call of at most 4096 bytes on an `O_APPEND` file, so concurrent runs never interleave lines.
- RN-FAST-1: Computing all fingerprints of a repository of about 1,400 files takes under 0.2 s warm, measured on the dev Mac without `computed` and `[versions]` commands.
- RN-NOSHELL-1: Every command of the plan's table is exercised in an integration test as a direct exec (no shell), from an unrelated cwd, with `--dir` last.

## 1. `vouch.toml`

One file at the top directory of a worktree, TOML only. `--config <file>` (for `run` and `plan` only; a path inside the repository) replaces it; the gate never uses it. For a commit other than the checkout, the config is read with `git show <commit>:vouch.toml`. Problems (exit 2; `vouch config check` exits 1, message `vouch: vouch.toml: <problem>`): unknown keys, wrong types, unknown names in `after`/`not_with`/`covers`, a cycle in `after` or `covers`, a duplicate name, `jobs = 0`, `keep_runs < 1`, an invalid glob (including a `**` that is not a whole path segment), regex or duration, `on_file` without a positive `inputs` glob, an empty command string, an empty `[gate] branch`, `findings_exit` outside 1 to 255, `not_with` naming the check itself, an `[env]` value other than `true`, a repository path that is not valid UTF-8 (always exit 2). A glob matching no file is a warning only: `vouch: warning: check <name>: input <glob> matches no file`.

Top-level keys (all optional):

| Key | Type | Default | Meaning |
|---|---|---|---|
| `[run] jobs` | integer >= 1 or `"auto"` | `"auto"` | parallel slots; `auto` = available CPU cores |
| `[run] fail_fast` | bool | `false` | on the first failure, running checks are killed (`killed`, not recorded), unstarted checks are `not_run` |
| `[run] keep_runs` | integer >= 1 | `10` | run-log folders kept per worktree |
| `[run] keep_days` | integer >= 1 | `90` | `prune` drops record lines older than this |
| `[run] fail_patterns` | regex list | `["--- FAIL", "^FAIL", "panic:", "✘", "×", "(?i)\\berror\\b"]` | lines named in a failure excerpt |
| `[run] warn_patterns` | regex list | `["(?i)\\bwarning\\b"]` | lines shown for a pass (at most 20) |
| `[global] inputs` | glob list | `[]` | files that change every fingerprint |
| `[env] <NAME>` | `true` | | the value of this environment variable is an input (unset is its own value) |
| `[versions] <name>` | command string | | the stdout+stderr of this command is an input |
| `[gate] branch` | string | `"main"` | the protected branch; `hooks install` copies it to `git config vouch.branch` |
| `[gate] direct_paths` | glob list | `[]` | paths a direct commit on the protected branch may touch (section 9) |
| `[check.<name>]` | table | | one check; `<name>` matches `[a-z0-9][a-z0-9_-]*` |

Keys of `[check.<name>]`. `run` or `on_file` (or both) is required. Commands (`run`, `on_file`, `require`, `computed`, `[versions]`) execute via `sh -c`.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `run` | string | | command in the top directory of the worktree |
| `inputs` | glob list | `[]` | repo-relative globs; `**` crosses directories; a leading `!` excludes; evaluated in order, the last match wins |
| `on_file` | string | | per-file command for `vouch file`; `{file}` is replaced by the shell-quoted path; matched against `inputs` |
| `manual` | bool | `false` | runs only when named (`--only`) or with `--all`; not required by `status` |
| `covers` | name list | `[]` | see section 5 |
| `findings_exit` | integer | none | exit code meaning "findings": counts as a pass for the gate, `vouch` still exits 1 |
| `require` | string | none | precondition command (section 5) |
| `timeout` | duration (`30s`, `10m`, `1h`) | `30m` | kill after this |
| `retries` | integer >= 0 | `0` | extra attempts after a failure |
| `after` | name list | `[]` | start only after these finished, if they run in this run |
| `not_with` | name list | `[]` | never at the same time as these (both directions) |
| `exclusive` | bool | `false` | runs alone |
| `weight` | integer >= 1 | `1` | slots taken against `jobs`; capped at `jobs` |
| `computed` | string | none | command printing extra input paths, one per line, repo-relative, run in the top directory of the worktree (for `status <ref>` and the gate: in a temporary export of the commit under the temp root, built with `git read-tree <commit>` into a temporary `GIT_INDEX_FILE` and `git checkout-index -a --prefix=<dir>/`, not `git archive`). Each line is a repo-relative path: a line that is absolute, has an empty, `.` or `..` segment (after stripping one leading `./`), names a directory, or lies below a gitlink makes the `computed` command an error naming the line; a valid path that is absent from the source is omitted. Any non-zero exit is an error too, with the last 1 KB of stderr: in `run` the check reports `fail` with note `computed failed (exit <n>): <stderr tail>` and is not recorded; in `status` and the gate the check counts as missing. Timeout 60 s (SIGTERM to its process group, SIGKILL after 5 s) |

Example:

```toml
[run]
jobs = "auto"
fail_fast = false

[global]
inputs = ["go.mod", "go.sum", "web/pnpm-lock.yaml", "rust-toolchain.toml"]

[env]
GOFLAGS = true

[versions]
go = "go version"
node = "node --version"

[gate]
branch = "main"
direct_paths = ["docs/**", "*.md"]

[check.fmt]
run = "test -z \"$(gofmt -l .)\""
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

[check.scripts-test]
run = "scripts/run-script-tests"
inputs = ["scripts/**"]
computed = "grep -lE 'scripts/' scripts/test-*; test $? -le 1"
not_with = ["go-test"]

[check.e2e]
run = "pnpm --dir web exec playwright test"
inputs = ["web/**", "!web/**/*.md"]
manual = true
exclusive = true
require = "test $(df -k . | awk 'NR==2{print $4}') -gt 2000000"
```

Temp files of vouch go under `$TMPDIR` (fallback `/tmp`); there is no config key for it.

## 2. Fingerprint

RF-FP-1, RF-FP-2. A fingerprint is a SHA-256, 64 lowercase hex characters, of this byte stream, each field as `<tag> <length> <bytes>\n`, in this order:

1. `tool`: the string `vouch-fp-1`.
2. `def`: the resolved check definition: a JSON object with only `run`, `inputs`, `computed`, `findings_exit` (defaults filled in), keys sorted, no whitespace. The check name, the config file itself and the other keys are not part of it.
3. `global`: the sorted `(path, mode, blob)` triples of the files matched by `[global] inputs`.
4. `files`: the sorted `(path, mode, blob)` triples of the files matched by the check's `inputs` plus the paths its `computed` command printed.
5. `env`: sorted `NAME=value` (or `NAME unset`) of `[env]`.
6. `versions`: sorted elements, one per `[versions]` command: `version <name>=<output>` (stdout+stderr, trailing whitespace trimmed) when it exits 0; otherwise under a different tag, so no output can imitate a failure: `version-fail <name> exit <code>`, `version-fail <name> exit timeout` (60 s) or `version-fail <name> signal <n>`.

`mode` is `100644`, `100755`, `120000` or `160000` (a gitlink; its content is the commit id). `blob` is the git object id of the content, in the repository's object format. Untracked files ignored by git never match, also not as computed paths; tracked files always match.

Sources of the blob ids:

- worktree (`run`, `plan`, `file`, `which`): the content of every matched file, hashed as `git hash-object --path=<path>` would (attributes and clean filters applied; a symlink by its target, a gitlink by the commit id); tracked files and untracked files not ignored are included. If `core.fileMode` is false, a tracked file takes the mode of the index. A gitlink whose submodule has uncommitted changes (`git status --porcelain` not empty) is an error for each matching check: `submodule <path> has uncommitted changes`. Assume-unchanged flags are ignored; a skip-worktree file absent on disk takes its index blob and mode.
- index (`status` for `pre-commit`): `git ls-files -s` (of `GIT_INDEX_FILE` when the hook has one); intent-to-add entries count as absent.
- commit (`status <ref>`, the gate): `git ls-tree -r <commit>`, no checkout.

A file deleted in the worktree, or absent from the index or commit, is not in the list: deleting or adding a matched file changes the fingerprint. The same content gives the same fingerprint from every source. Gate-time `[env]` and `[versions]` are evaluated in the environment of the hook; a mismatch with the run's values changes the fingerprint, and the gate refuses (fail closed).

### Both configs

`run`, `plan` and `status` evaluate the union of the checks of the worktree's config and of the protected tip's config (`git show <branch>:vouch.toml`, branch from `vouch.branch`, default `main`; section 3), against the same content. Each side computes its fingerprints with its own config's `[global]`, `[env]` and `[versions]`. A protected check collapses into the local check of the same name only if their full fingerprints are equal, `manual` agrees (a protected entry's `manual` comes from the protected config), their `covers` lists are equal and the sets of checks that cover them are equal on both sides and each of those covering checks collapses too, so that coverage is always accepted within one side. Otherwise, or if the local config lacks the name, it is its own entry shown as `<name>@<branch>`, run with the protected definition against the current content. Each entry keeps its own config's keys (`after`, `not_with`, `timeout`, `require`, `retries`, `exclusive`, `weight`); names in a protected entry's `after`/`not_with` refer to protected entries (which may be collapsed with local ones). A collapsed entry takes these keys from the local config, except that `timeout` is the smaller and `require` runs both. `--only` and `--files` apply to both. A side without `vouch.toml` is judged by the other config only; neither has one: `status` and the gate refuse (exit 2 for `status`, refusal for the gate).

## 3. Record

RF-REC-1, RN-EVT-1. Directory: `<git-common-dir>/vouch/` (in the main checkout the common dir is `.git` inside it), or the value of `vouch.recordDir`. vouch reads `vouch.branch` and `vouch.recordDir` only with `git config --file <git-common-dir>/config`, and every git call vouch makes clears `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`, `GIT_REPLACE_REF_BASE`, `GIT_DIR` and the like, and sets `GIT_NO_REPLACE_OBJECTS=1`. No environment variable and no `vouch.toml` key changes the directory. A relative `vouch.recordDir` is resolved against the common dir; `~` is not expanded. Hooks resolve the common dir from the `GIT_DIR` git passes them (`git --git-dir=<GIT_DIR> rev-parse --git-common-dir`), not from the current directory, so a repointed worktree `.git` file cannot show them a different record than the one git writes refs through. `hooks install` creates it with mode `0700`; any later command verifies it (section 9). The record is `record.jsonl` (mode `0600`) in it.

One JSON object per line, one `write` call on an `O_APPEND` file, at most 4096 bytes (a record line has fixed-size fields, so it is under 512 bytes):

```json
{"v":1,"ts":"2026-12-08T10:15:00.123Z","check":"go-test","fp":"<64 hex>","outcome":"pass","attempts":1,"secs":12.4,"run":"r-20261208T101500123-a1b2c3","wt":"<worktree id>"}
```

Outcomes recorded: `pass`, `flaky`, `findings`, `covered`, `fail`, `timeout`. A check has a pass for a fingerprint if a line has that `check` (its name without `@branch`), that `fp`, and outcome `pass`, `flaky`, `findings` or `covered`. A `covered` line also carries `by`, the fingerprint of the covering entry; a judge accepts it for entry E only if E's own config has a check that covers E's name and that covering entry's current fingerprint equals `by` and has a pass. A later `fail` does not remove a pass. A short write or a write error fails the command with exit 2. Readers ignore a line that does not parse, has an unknown `v`, or is the last line without a newline; `vouch doctor` counts them.

Locking: an append (record or events) takes an exclusive `flock` on `<dir>/lock`, opens the file, writes a `\n` first if the file does not end with one, writes the line, closes, unlocks. `prune` holds the same lock while it rewrites `record.jsonl` (temp file in the same directory, rename) and drops lines older than `[run] keep_days`.

`--only` and `--all` results are recorded. A result is recorded only when it was not discarded (section 5).

## 4. Run logs and event log

Run logs: `<dir>/logs/<worktree-id>/<run-id>/<check>.log` (stdout and stderr interleaved, first line `# vouch: <command>`). `<worktree-id>` is the first 12 hex characters of the SHA-256 of the worktree top directory. Run id: `r-<UTC yyyymmddThhmmss>-<6 hex>`. A run folder gets an empty `done` file when the run ends. After a run, only the newest `keep_runs` folders with a `done` marker of that worktree stay; folders without a marker are never deleted. `vouch prune` also removes run folders of worktrees that no longer exist, but only those with a `done` marker or not modified for 24 hours (a worktree added a moment ago may still be running), and the worktree's folder once it is empty. Hint files `<dir>/hints/<check>.json` are written through a temp file and rename.

Event log: `<dir>/events.jsonl`, append-only, same write rule as the record (RN-EVT-1). Common fields: `v` (1), `ts`, `kind`, `wt`. A line that would exceed 4096 bytes has its longest fields cut and `"truncated":true`. Outcome values everywhere (record, events, text, JSON): `pass`, `flaky`, `findings`, `fail`, `timeout`, `discarded`, `not_run`, `killed`, `covered`, `cached`, and `missing` (only in `status`). Kinds:

| `kind` | Further fields |
|---|---|
| `run_start` | `run`, `cmd`, `source` (`worktree`, `index`, `commit`), `checks` (names selected to run) |
| `check_start` | `run`, `check`, `fp`, `attempt` |
| `check_end` | `run`, `check`, `fp`, `outcome`, `attempts`, `secs`, `log` (a `cached` result has `secs` 0 and no `log`; so have `covered` and `not_run` results, which also have no `log`, and a check whose fingerprint failed has `fp` null, `attempts` 0 and no `log`) |
| `run_end` | `run`, `verdict` (`pass`, `fail`), `exit`, `secs` |
| `gate` | `hook`, `ref`, `old`, `new`, `decision` (`allowed`, `refused`), `reason` (empty when allowed); for `pre-commit`: `ref` is the protected branch, `old` is HEAD, `new` is null |

`vouch run` writes `run_start`, `check_start` (per attempt), `check_end` (every selected or cached entry, a cached one without running) and `run_end` under the record's write rule: a write error (of the record or of the event log) is collected and the command exits 2 at the end (the checks still ran). Its `run_end` then has `verdict` `fail` and `exit` 2, while each `check_end` keeps the outcome the check had, also when its record line could not be written; an error that ends the run early also writes `run_end` with exit 2, so every `run_start` has a `run_end`. With `--json` the error object of section 7 is printed alone. Gate events are written best effort: when the event log is not writable (a hook runs in the agent's sandbox), the decision goes to stderr only and stays the same. `vouch events [--since <time>] [--json]` prints events: human form `<ts> <kind> <key=value ...>`; `--json` prints JSON Lines (one event object per line, the lines unchanged), the one exception to "one object" in section 7. `--since` takes an RFC 3339 time or a duration (`2h`, `3d`).

## 5. Execution

- A check runs as `sh -c <run>` in its own process group (`setsid`); stdin is `/dev/null`; the environment is the caller's.
- On timeout, on Ctrl-C (SIGINT or SIGTERM to vouch) and on `fail_fast`: SIGTERM to the group, SIGKILL after 5 s. A timed-out check is `timeout` (a failure, note `after <timeout>`). Ctrl-C ends the run with `killed` for running checks and `not_run` for unstarted ones; nothing is recorded for them; the summary is printed; exit 1.
- Retries: a `fail` (not `timeout`, not `findings`) runs again up to `retries` times. A pass on attempt `n` >= 2 is `flaky` (a pass; shown with the note `passed on attempt <n>`). All attempts write to the same log, separated by `# vouch: attempt <n>`.
- After a check ends, its fingerprint is computed again from the same source. If it differs, the result is `discarded`: nothing is recorded, the note is `inputs changed during the run`, the verdict is `fail`.
- `require` commands run for every check that will run (not for cached ones), in declaration order, before any check starts. The first failing one prints `vouch: precondition for <name> failed: <command>`, exits 2, and nothing runs or is recorded.
- `run` selects the non-manual entries with no pass for their fingerprint. `--only <names>`: exactly these, cache ignored. `--all`: every entry including manual, cache ignored. `--files <path>...`: the smart run limited to the checks the paths touch (see `plan --branch` in section 7 for what touches a check); a directory stands for the tracked and untracked files under it.
- `covers`: if the covering and a covered check are both selected, only the covering one runs. When it passes, vouch records `covered` for the covered check under that check's own fingerprint; later runs treat it as cached like any pass. The user asserts the coverage: a covering check that does not read the covered check's inputs is a config error vouch cannot detect. A covered check that is not selected is unaffected. Coverage is per config entry (the protected entry is covered only by a protected entry).

## 6. Scheduler

RF-SCH-1.

- `jobs` slots; a check takes `weight` slots (at most `jobs`). Ready checks are considered in declaration order; a check that cannot start now (slots, `exclusive`, `not_with`) does not hold up later ready checks.
- `after`: a check starts once every listed check that is selected in this run has finished. A listed check that is not selected (cached, manual not named) does not wait; one that is `covered` by a selected check waits for the covering check. If a predecessor ended `fail`, `timeout`, `discarded`, `killed` or `not_run`, the dependent is `not_run` (note `after <name> failed`, not recorded). `findings` does not block.
- `not_with`: two checks with a `not_with` link in either direction never run at the same time.
- `exclusive`: runs when nothing else runs; nothing starts while it runs.
- `fail_fast`: section 1. Without it, independent checks keep running after a failure.
- Nothing is shared with other runs.

## 7. Output

Plain text, no colour when not a terminal. `--quiet` prints only the verdict line. All path arguments (`--files`, `file`, `which`, `--config`) are relative to `--dir` if given, else the cwd; paths in output are absolute where they name a file the agent may open.

### `run`

```
vouch: run r-20261208T101500123-a1b2c3: 6 selected, 2 cached
pass      fmt         1.2s
fail      go-test     12.4s
    | --- FAIL: TestX (0.00s)
    |     x_test.go:12: want 1, got 2
    | ... 31 more lines that name a failure
    | ... the last 20 of 140 lines:
    | <tail lines>
    log: /path/to/go-test.log
flaky     tsc         4.0s   passed on attempt 2
findings  lint        3.1s   exit 3
cached    clippy      -
not_run   e2e         -      after go-test failed
covered   arch        1.0s   by go-test
vouch: fail: 1 fail (go-test), 1 findings (lint), 1 not_run, 2 cached (13.1s)
```

- Line: `<outcome padded to 9> <name padded to the longest name> <seconds>s` (`-` for `cached` and `not_run`), then an optional note after three spaces. The name of a protected-config entry is `<name>@<branch>`.
- Lines of a passing check that match `warn_patterns` follow, as `    | <line>`, at most 20, then `    | ... <n> more lines that name a warning`.
- RF-OUT-1. For `fail`, `timeout` and `findings`: the first 30 lines matching `fail_patterns`, then tail lines so the excerpt has at most 60 lines; skipped parts are marked as in the example. Each line is cut to 200 characters with `…`. Then `    log: <absolute path>`. The whole stdout of the command stays under 12 KB: excerpts share that budget in check order (a pass's warning lines count too); when it is used up, each further check prints its line plus `    | ... more: vouch log <check>`. In `--json` the `excerpt` arrays follow the same budget.
- Verdict line, last: `vouch: pass: <counts> (<secs>s)` or `vouch: fail: <counts> (<secs>s)`. Counts are the non-zero ones of `<n> <outcome>` in the order `fail`, `timeout`, `discarded`, `killed`, `findings`, `not_run`, `flaky`, `pass`, `covered`, `cached`, joined by `, `; the first three, `killed` and `findings` list names. Nothing to run: `vouch: pass: nothing to run, <n> cached (0.0s)`. A run with `findings` and no failure is `vouch: pass:` with exit 1.
- Exit: 0 pass; 1 any `fail`, `timeout`, `discarded`, `killed`, `findings`; 2 usage, config, precondition, runtime error.

### `plan`

```
vouch plan: 2 to run, 3 cached, 1 manual
run      go-test   internal/server/x.go changed
run      tsc       no pass recorded
cached   fmt       passed 2026-12-08T10:15:00Z
manual   e2e
covered  arch      by go-test
```

Line: `<action padded to 8> <name padded> <reason>`. Reason kinds for `run` (JSON `kind`): `changed` (`<path> changed`, `added`, `removed`; up to 3 paths, then `and <n> more`), `definition` (`definition changed`), `global` (`global input <path> changed`), `env` (`env <NAME> changed`), `version` (`version <name> changed`), `none` (`no pass recorded`). They compare with the hint file written after each run (file map and component digests of the last fingerprint of that check); the hint is untrusted and never decides a pass. `plan --branch [--base <ref>]` lists the checks that the files changed since `merge-base <base> HEAD` touch, work tree included (staged, unstaged, deleted and untracked files); the cache applies as in a smart run, so a touched check with a pass is listed `cached`. A check is touched by a changed file that matches its `inputs` (reason `changed`), by any changed file that matches `[global] inputs` (`global input <path>`), by a changed `vouch.toml` (`vouch.toml changed`, local checks), and always when it has `computed` inputs (`computed inputs`) or no `inputs` (`no inputs: always`); JSON `kind` is `changed`, `global`, `config`, `computed` or `no_inputs`. `run --files` selects by the same rule. Selection may run too much, never too little. Exit 0 (2 on errors).

### `status [<ref>]` (default `HEAD`)

```
missing   go-test         protected branch config
missing   tsc             commit config
vouch status: fail: 2 of 14 entries missing at 1a2b3c4 (go-test, tsc)
```

One line per entry (check, config) that is `missing`; identical definitions collapse into one entry; counts are over entries. Line: `<outcome padded to 9> <name> <config>` with config `protected branch config` or `commit config`. Verdict on pass: `vouch status: pass: <n> entries passed at <short sha>`. A check that passed shows no line. Exit 0 pass, 1 missing, 2 error.

### `which`, `file`, `list`, others

- `which <path>...`: per path and check one line `<path>: run <name> (<glob>)` or `<path>: file <name> (<glob>)`; none: `<path>: no check`. `<glob>` is the last matching positive glob. Exit 0.
- `file <path>...`: per path and check with `on_file` whose `inputs` match, `pass <name> <path> <secs>s` or `fail <name> <path> <secs>s` plus the excerpt (no `log:` line, output is not kept), then `vouch file: pass` or `vouch file: fail`. No match: `vouch file: no check for <path>`, pass. Never cached, never recorded. Exit 0/1.
- `list`: one line `<name> <manual|-> <last outcome for the current fingerprint or -> after=<names> not_with=<names> timeout=<d>`. Exit 0.
- `explain`, `log`, `last`, `init`: free-text output within the 12 KB budget; `--json` uses the generic shape.
- Exit codes of the others: 0 ok; 1 problems found (`config check` with errors, `doctor` with problems); 2 usage or runtime error. Gate hooks fail closed on any error.

### `--json`

Valid on every command: one JSON object on one line, nothing else on stdout. Every object has `"version":1` and `"command"`; field names are fixed; optional fields are `null`, never absent. On any error stdout is `{"version":1,"command":"<c>","error":{"exit":2,"message":"..."}}`. Commands without a shape below print `{"version":1,"command":"<c>","ok":true,"message":"..."}` (`ok` false when the exit is 1).

```json
{"version":1,"command":"run","run":"r-...","verdict":"fail","exit":1,"secs":13.1,
 "checks":[{"check":"go-test","config":"local","outcome":"fail","secs":12.4,"fp":"<64 hex>","attempts":1,
            "note":null,"log":"/path","excerpt":["--- FAIL: TestX"]}]}
{"version":1,"command":"plan","branch":false,
 "checks":[{"check":"go-test","config":"local","action":"run","fp":"<64 hex>",
            "reason":{"kind":"changed","paths":["internal/x.go"]}}]}
{"version":1,"command":"status","ref":"HEAD","commit":"<40 hex>","verdict":"fail","exit":1,
 "checks":[{"check":"go-test","config":"protected","outcome":"missing","fp":"<64 hex>"}]}
{"version":1,"command":"which","paths":[{"path":"a.go","run":[{"check":"go-test","glob":"**/*.go"}],"file":[],"global":null}]}
{"version":1,"command":"list","checks":[{"check":"go-test","manual":false,"after":["fmt"],"not_with":[],
 "timeout":"10m","last":"pass"}]}
```

`config` is `local` (the worktree's, or for `status` the commit's own config) or `protected`. Plan `action` values: `run`, `cached`, `manual`, `covered`; `reason` is `null` unless `run`. In `which`, `global` is the `[global] inputs` glob the path matches (it touches every check), else `null`. When entries are dropped to stay under 12 KB, a top-level `"omitted": N` counts them (`plan`, `which`, `list`).

## 8. CLI

The commands are those of the table "Command interface" in `docs/plan/bootstrap.md`; their purposes are not copied here. `vouch` alone is `vouch run`. `vouch hook <name>` is an internal command the installed hooks call; it ignores every `VOUCH_*` environment variable. Global options are those of the plan; `--jobs` overrides `[run] jobs`, `--fail-fast`/`--no-fail-fast` override `[run] fail_fast`.

- Exit 0 ok, 1 failed or missing or findings or problems found, 2 usage, config, precondition, or runtime error (git missing, record write failure, untrusted record); per command in section 7.
- RF-CLI-1. `--dir <path>` is the last argument. It names any directory inside a git repository whose top directory holds `vouch.toml`; a worktree of that repository is acted on as such. Any other place, or `--dir` in another position or twice: `vouch: --dir must be the last argument` or `vouch: <path>: no vouch.toml`, exit 2.
- An option not valid for a command: exit 2 with usage.

## 9. Gate

`vouch hooks install` writes `reference-transaction` and `pre-commit` (each `#!/bin/sh`, a marker line `# vouch-managed`, and `exec '<absolute vouch path>' hook <name> "$@"`, the path of the running binary pinned; `reference-transaction` exits 0 in the shell unless its state is `prepared`) and sets `vouch.branch` in the common git config from `[gate] branch`; it creates the record directory (mode `0700`). `vouch doctor` reports when `vouch.branch` differs from `[gate] branch` of the protected tip's config; rerunning `hooks install` updates it. The directory is `<git-common-dir>/hooks`, or `core.hooksPath` if set and outside every worktree (inside a worktree: exit 2); a relative `core.hooksPath` is refused (exit 2) because git resolves it per worktree, so it must be absolute (`~/` is expanded). A hook file without the marker is not overwritten (exit 2). A missing pinned binary makes the hook refuse. The command prints that the first merge needs one full `vouch run`. `vouch hooks status` prints the hooks directory, for each hook whether it is installed by vouch (marker), foreign or missing, the pinned binary (missing, this binary or another one) and `vouch.branch` against `[gate] branch` of the config at the tip of `vouch.branch` (`vouch doctor` uses the same comparison; a missing branch or a tip without `vouch.toml` is a problem); exit 0 when both hooks are installed by vouch, unedited, executable (git ignores a hook without the owner execute bit; the remedy is `hooks install`), with an existing pinned binary and the branches agree, else 1. `vouch hooks uninstall` removes only hook files that carry the marker, says which foreign hook it left, keeps the record and `vouch.branch`, and is idempotent. `vouch doctor` prints one `problem:` line with its remedy per problem (hooks, `vouch.branch`, record trust, unparseable and unknown-`v` lines, a torn last line, stale `record.jsonl.prune-<pid>` temp files), then a verdict; exit 0 without problems, 1 with, 2 on a runtime error; an untrusted record is a problem there, not exit 2. `vouch prune` keeps every line the readers would ignore (unparseable or not a full entry, unknown `v`, torn last line), keeps everything when `keep_days` is so large that the cutoff overflows, removes stale `record.jsonl.prune-<pid>` temp files of a crashed prune (pid not alive, or over an hour old; symlinks are unlinked, never followed), and leaves `events.jsonl` alone.

Hooks run as children of git, so inside the agent's sandbox. They only read the record and never write it; they ignore every `VOUCH_*` variable. A hook keeps for its git calls only `GIT_DIR`, the quarantine variables of a push (`GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`: new objects are visible only through them) and, for `pre-commit`, `GIT_INDEX_FILE`; every other git variable is cleared as in section 3. The protected branch is `vouch.branch` (default `main`), read as in section 3, never from a tip.

### `reference-transaction`

RF-GATE-1, RF-GATE-2. Acts in phase `prepared` on `refs/heads/<protected>` only; any other ref passes. For an update from `old` to `new`:

1. Deletion (`new` all zeros) is refused (`<branch> is not deleted or renamed`). A rename onto the branch arrives as a deletion first. The one exception is `pack-refs` and `gc`: the deletion of the loose ref whose `old` is the value `packed-refs` holds.
2. `old` all zeros but the branch exists: `old` is the current value.
3. `new` must descend from `old` (`merge-base --is-ancestor`).
4. No commit of `old..new` has more than one parent.
5. Every commit of `old..new` passes `status` against both configs: the protected config at `old` and the commit's own (section 2, "Both configs"). A creation (no `old`) is judged by the tip's config only.
6. A refusal prints to stderr `vouch: refused: <reason>`, names the first commit without a pass and the remedy (`git reset --soft <branch>` and one commit, or run vouch on that commit) and exits 1. When `GIT_REFLOG_ACTION` of the hook's environment begins with `merge` or `pull` (without `autostash`) and `HEAD` is on the refused branch (git has then already updated the index and work tree), it also prints `vouch: undo the files and keep your other changes: git read-tree -m -u <new> HEAD` with the refused commit; `git reset --merge` would also discard an unrelated staged change. When `MERGE_HEAD` also exists (the refused update was the merge commit of a `git merge`), it prints `vouch: end the merge so the next commit is not one: git merge --quit`, which drops only that state; `git merge --abort` is `reset --merge` and is not advised. A fast-forward to a tip that is itself a merge commit leaves no `MERGE_HEAD` and prints no such line. After a refused commit or `update-ref`, a `pull --autostash`, or a `pull --rebase` that refuses with `HEAD` detached mid-rebase, it prints no such line. Every decision is a `gate` event (best effort).

`direct_paths` is read from the protected tip's committed config and governs only `pre-commit`. With `--no-verify` a direct commit skips `pre-commit` but still needs every check passed here: the guarantee is that no check is bypassed; a path outside `direct_paths` can land directly if all checks passed.

### `pre-commit`

Applies only when the current branch is the protected branch. If a staged path matches no `direct_paths` glob it refuses. Otherwise it records nothing and refuses unless: (a) the tracked files matched by any check's `inputs` equal the index; (b) no untracked non-ignored file matches any check's `inputs`; (c) `status` of the index source passes. The message tells the agent to run `vouch run` (outside the sandbox it records; under (a) and (b) the worktree fingerprint equals the index fingerprint). Computed inputs for the index source run in the worktree.

### Record trust

RF-REC-2. vouch refuses (exit 2; the gate refuses) a record directory or a file in it that is not owned by the current user, is group- or world-writable, or is a symlink. On macOS an entry with an extended ACL is refused too. Parent paths are not checked.

Known v1 limits, stated plainly:

- A check command from an editable `vouch.toml` runs outside the sandbox and could write the record; vouch does not defend against a malicious config.
- `git -c core.hooksPath=...` and its environment forms (`GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`) bypass the hooks.
- Replace refs (`git replace`) do not fool the gate: every git call vouch makes sets `GIT_NO_REPLACE_OBJECTS=1` and clears `GIT_REPLACE_REF_BASE`.
- In the main checkout the common dir is `.git` inside it; only the deny rule protects it there.

Documented deny rule: the sandbox must allow no write to the directories `<git-common-dir>/vouch` and `<git-common-dir>/hooks` themselves and their contents, `<git-common-dir>/config`, `<git-common-dir>/config.worktree` and `<git-common-dir>/worktrees/*/config.worktree` (for Claude Code: `Edit` deny rules and sandbox write denies on these paths). Accepted cost: agents cannot write the common git config (no `git push -u`, `git branch -u`, automatic upstream); the orchestrator or a human does that. The only way to change the record is running `vouch` outside the sandbox. `vouch doctor` checks `core.hooksPath`, the hooks, and the permissions of the record directory.

## 10. Acceptance checks

Each is a test in a throwaway git repository with stub checks.

- AC-1 (M1): a branch changes `internal/a.go` and `web/b.ts`; `run` runs the Go and web checks. After another change to `web/b.ts`, `run` runs only the checks whose inputs match it; the Go-only checks are `cached`.
- AC-2 (M2): `run` on a dirty tree passes; after committing everything, `run` runs nothing, and the protected branch fast-forwards to the commit with no check running.
- AC-3 (M2): `run` on a dirty tree, then commit only part of it (`git add -p`); the gate refuses until the checks whose fingerprints changed have passed.
- AC-4 (M1): a file a running check reads is changed during the run; the result is `discarded` and not recorded.
- AC-5 (M1): after a revert to earlier content, its checks are `cached`.
- AC-6 (M2): two worktrees run at once; all record and event lines parse and all results are present.
- AC-7 (M1): with `jobs = 8`, `not_with` and `after` are respected (observed by start/end timestamps); an `after` cycle fails the config load with exit 2.
- AC-8 (M1): a failing check prints at most 60 excerpt lines of at most 200 characters, the whole stdout stays under 12 KB, and its log path is shown (RF-OUT-1).
- AC-9 (M2): a non-fast-forward `git merge`, a `--no-verify` commit or update, `git branch -D <branch>`, and `git update-ref` to an unpassed commit are refused (RF-GATE-1, RF-GATE-2).
- AC-10 (M2): (a) the deny rule of section 9 is documented; (b) a test: vouch refuses a record directory or file that is a symlink, group- or world-writable, or not owned by the user (exit 2, the gate refuses) (RF-REC-2).

## Decided in this spec

- Config is `vouch.toml` at the top directory; `[gate]` holds `branch` and `direct_paths`; the protected branch name is read from `git config vouch.branch`, never from a tip.
- The check command key is `run`; `inputs` are evaluated in order, last match wins; `{file}` is shell-quoted.
- Fingerprint: SHA-256 over tagged fields; `def` has only `run`, `inputs`, `computed`, `findings_exit`; the config file is not an input; the worktree source hashes every matched file's content; a deleted file is absent; gitlinks use mode 160000.
- Both configs are judged as a union of entries; equal definitions collapse; a different protected definition is `<name>@<branch>`; a side without `vouch.toml` is judged by the other, neither: refuse.
- `--config` is for `run` and `plan` only, inside the repo; the gate never uses it.
- One outcome vocabulary: `pass`, `flaky`, `findings`, `fail`, `timeout`, `discarded`, `not_run`, `killed`, `covered`, `cached`, `missing`.
- The record has no environment override; `git config vouch.recordDir` in the common config can move it; hooks ignore `VOUCH_*`.
- Hooks only read the record; gate events are best effort; `pre-commit` records nothing and requires worktree == index.
- `covers` records `covered` (with `by`, the coverer's fingerprint) for the covered check under its own fingerprint; coverage is asserted by the user, and a judge verifies `by`.
- Protected and local entries collapse only on equal full fingerprints, equal `manual`, equal `covers`, an equal set of covering checks on both sides and each covering check collapsing too; each entry keeps its own config's keys, a collapsed one takes the local keys with the smaller `timeout` and both `require`.
- `vouch.branch` and `vouch.recordDir` are read only from the common git config, with git's config environment variables cleared; the deny rule covers the common config files, and agents give up writing git config.
- Appends take an exclusive `flock` on `<dir>/lock` and repair a missing final newline; `events --json` is JSON Lines.
- A `fail` never removes a pass; `prune` drops record lines older than `keep_days` (90) under an exclusive lock; appenders hold an exclusive lock too (section 3).
- Event and record lines are one `write` of at most 4096 bytes; oversized event fields are truncated (`truncated`); a short write is exit 2.
- Trust check: record dir and files owned by the user, not group/world-writable, not symlinks; parents not checked. A malicious config is out of scope in v1.
- Run logs live under the record directory; only folders with a `done` marker are pruned.
- Output budget: the whole stdout under 12 KB, shared by excerpts in check order; `... more: vouch log <check>` when used up.
- `--json` on every command, versioned `version: 1`; errors use an `error` object.
- A failed, timed-out, discarded, killed or not-run predecessor makes an `after` dependent `not_run`; `findings` does not. A check that cannot start does not block later ready checks.
- `require` runs for every check that will run, before any start; failure exits 2.
- `fail_fast` kills running checks (`killed`, not recorded). Defaults: `timeout` 30m (SIGTERM, SIGKILL after 5 s), `keep_runs` 10, `keep_days` 90.
- `hooks install` refuses a `core.hooksPath` inside a worktree and a hook without the `# vouch-managed` marker.
- Temp files go under `$TMPDIR` (fallback `/tmp`).
- A `discarded` result and a run with `findings` exit 1; Ctrl-C exits 1.
- RN-FAST-1 stays 0.2 s, measured without `computed` and `[versions]`.
