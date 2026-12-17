# vouch: spec

Source: `docs/brief.md` (why, scenarios), `docs/plan/bootstrap.md` (decisions, command interface), `docs/decisions/0001`, `0002`, `0004`. This spec fixes formats and rules; where it is silent, the plan and the brief hold.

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
- RF-GATE-3: `pre-commit` refuses only a staged path outside `direct_paths` or an index without a pass (section 9).
- RF-REC-3: For one check and fingerprint the last effective record line decides; `fail` and `timeout` end a pass (section 3).
- RF-EXP-1: `computed` commands of a commit or index source run in an export that is a small git repository of its own (section 2, "Export").
- RF-EXP-2: vouch never opens the original repository for writing while it builds or uses an export, and a command in the export cannot change it except by its absolute path (section 2, "Export").
- RF-EXP-3: A `computed` command that fails is named in the `missing` entry, in the gate's refusal and in `--json` (sections 1, 7).
- RF-STG-1: `vouch run --staged` runs the selected checks on a snapshot of the index in an export and records under the index fingerprint; the work tree and the index stay untouched (section 5).
- RF-CLI-2: `--against <ref>` takes the protected config of `run`, `plan` and `status <ref>` from `<ref>`; it never affects the gate (sections 2, 8).
- RF-CLI-3: A `<ref>`, `<base>` or `--against` name resolves in one fixed order; an ambiguous name is exit 2 (section 8).
- RF-AUD-1: `status <ref> --since <base>` fails on a base that is not an ancestor, a merge commit in the range, a commit with an invalid config and a commit without its passes; every other commit is still judged (section 9, "Audit").
- RF-AUD-2: Each commit of the audit is judged by the union of its parent's config and its own; changed config in the range is listed (section 9, "Audit").
- RF-AUD-3: The audit appends permanent `audited` lines; only the audit reads them (sections 3, 9).
- RF-AUD-4: A missing commit gets a recovery message; `prune` records its cutoff so the message can name a pruned pass (section 9, "Audit").
- RF-AUD-5: `status` and `run` warn when the gate is off (section 9, "Audit").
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
| `[run] keep_days` | integer >= 1 | `90` | `prune` drops a record line older than this only if every line of the same check and fingerprint is older too (section 3) |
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
| `computed` | string | none | command printing extra input paths, one per line, repo-relative, run in the top directory of the worktree (for `status <ref>`, the audit, the gate and the index source: in an export, section 2; it must give the same lines there as in the work tree). Each line is a repo-relative path: a line that is absolute, has an empty, `.` or `..` segment (after stripping one leading `./`), names a directory, or lies below a gitlink makes the `computed` command an error naming the line; a valid path that is absent from the source is omitted. Any non-zero exit is an error too, with the last 1 KB of stderr: in `run` the check reports `fail` with note `computed failed (exit <n>): <stderr tail>` and is not recorded; in `status` and the gate the entry is `missing` with the reason `computed failed (exit <n>): <stderr tail>` (RF-EXP-3, section 7). Timeout 60 s (SIGTERM to its process group, SIGKILL after 5 s) |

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
- index (`status` for `pre-commit`, `run --staged`): `git ls-files -s` (of `GIT_INDEX_FILE` when the hook has one; `run --staged` reads the snapshot tree of section 5 as a commit); intent-to-add entries count as absent.
- commit (`status <ref>`, the gate): `git ls-tree -r <commit>`, no checkout.

A file deleted in the worktree, or absent from the index or commit, is not in the list: deleting or adding a matched file changes the fingerprint. The same content gives the same fingerprint from every source. Gate-time `[env]` and `[versions]` are evaluated in the environment of the hook; a mismatch with the run's values changes the fingerprint, and the gate refuses (fail closed).

### Both configs

`run`, `plan` and `status` evaluate the union of the checks of the worktree's config and of the protected tip's config (`git show <branch>:vouch.toml`, branch from `vouch.branch`, default `main`; section 3), against the same content. Each side computes its fingerprints with its own config's `[global]`, `[env]` and `[versions]`. A protected check collapses into the local check of the same name only if their full fingerprints are equal, `manual` agrees (a protected entry's `manual` comes from the protected config), their `covers` lists are equal and the sets of checks that cover them are equal on both sides and each of those covering checks collapses too, so that coverage is always accepted within one side. Otherwise, or if the local config lacks the name, it is its own entry shown as `<name>@<branch>`, run with the protected definition against the current content. Each entry keeps its own config's keys (`after`, `not_with`, `timeout`, `require`, `retries`, `exclusive`, `weight`); names in a protected entry's `after`/`not_with` refer to protected entries (which may be collapsed with local ones). A collapsed entry takes these keys from the local config. Neither `timeout` nor `require` is in the fingerprint, so a record could otherwise hold a pass made under looser ones. Therefore every entry, collapsed or not, whose name and definition (`run`, `inputs`, `computed`, `findings_exit`) equal those of a protected check runs under the smaller `timeout` and also runs that check's `require`. The definition is compared, not the fingerprint: the fingerprint also holds file contents and the shared `[global]`, `[env]` and `[versions]`, which can differ during a run and be equal on the commit the gate judges. The cost is that a local entry with the protected definition but another `[global]`, `[env]` or `[versions]` gets the smaller `timeout` and the protected `require` too. `--only` and `--files` apply to both. A side without `vouch.toml` is judged by the other config only; neither has one: `status` and the gate refuse (exit 2 for `status`, refusal for the gate).

RF-CLI-2. `run`, `plan` and `status <ref>` take `--against <ref>`: the protected side is then `git show <ref>:vouch.toml` of the commit `<ref>` resolves to (RF-CLI-3), not the tip of the protected branch; every other rule above holds.

- The display name of its entries is `<name>@<short>` (`<short>`: the first 7 hex characters of that commit); the record and `--json` use the plain name as before.
- A `<ref>` that is no commit is exit 2. `--against` with `--since` is exit 2. The gate and the hooks never read it.
- `vouch status <commit> --against <commit>^` judges one commit as the audit does and lists every missing check.
- `vouch run --against <commit>^` in a clean detached worktree of `<commit>` is the recovery of section 9, "Audit".
- The tip of the protected branch is also read with `--against`: the rule of "Both configs" for `timeout` and `require` then applies to the tip's checks, to entries local or from `<ref>`. The tip adds no entries and no output lines. A broken tip config is an error as without `--against`.
- With `--against` the worktree needs no `vouch.toml`: the commit judged may be the one that deleted it. The local config is then empty; if neither side has a config the command is exit 2. Without `--against` a missing `vouch.toml` is exit 2 as before.
- `status <ref> --against <base>`: if `<base>` is the parent of a root commit it does not exist and is exit 2 `unknown ref`, while the audit judges a root by its own config. A merge is judged like any commit against the named `<base>`, and a missing or unreadable config is exit 2, where the audit reports `merge` or `error`.

### Export

RF-EXP-1, RF-EXP-2. `computed` commands of the commit and index sources (`status <ref>`, the audit, the gate, `pre-commit`, `run --staged`) run in an export: a temporary repository of its own under the temp root (mode `0700`), removed when the command ends. No export is made when no check has `computed`.

- It is not `git worktree`: that writes to the common `.git/worktrees`, which is read-only in the sandbox where the gate runs, and a killed run would leave an entry.
- It is not `git archive`: that applies `export-ignore` and `export-subst`, so its files differ from a checkout, and it leaves no repository.

Build, in this order (the temp files and the export are in the temp root; the original is only read). Every git call on the original during the build removes all `GIT_*` variables, then sets only `GIT_DIR` (and `GIT_WORK_TREE`, `GIT_INDEX_FILE` where named), the object variables where named, and `GIT_NO_LAZY_FETCH=1` (which every git call of vouch sets, the helper's among them; vouch requires git 2.44 or later, because an older git ignores the variable and fetches lazily, and `vouch doctor` reports an older git), and passes `-c core.splitIndex=false -c core.fsmonitor=false -c core.hooksPath=/dev/null` and the flags of section 3. The first keeps a partial clone from fetching into the original, the second keeps `read-tree` from writing a shared index into the original's git dir, the third keeps every hook (`post-index-change` of `checkout-index -u` among them, from the original or from a global `core.hooksPath`) from running during the build. No hook runs during the build, in the export or the original.

1. The repository: `git init --template= --object-format=<the original's>` with `GIT_DEFAULT_REF_FORMAT=files` and `-c core.hooksPath=/dev/null` (no template, so no hooks and no `info/exclude`; the `files` ref format, because step 5 and 6 write `packed-refs` and `HEAD` as files, whatever a global `init.defaultRefFormat` says; `init.defaultObjectFormat` and `init.templateDir` have no effect either); its `.git/objects` exists before step 2 writes to it. The directory is made with mode `0700`, whatever the umask.
2. The tree. Commit source: the commit's tree. Index source (`pre-commit`, `run --staged`): a byte copy of the index file (the hook's `GIT_INDEX_FILE` if set, else `<git-dir>/index`) in the temp root, split or not; its tree is written with `GIT_INDEX_FILE=<copy>`, `GIT_OBJECT_DIRECTORY=<export>/.git/objects` and the original's objects (and a push's quarantine) as `GIT_ALTERNATE_OBJECT_DIRECTORIES`, so `<git-dir>/index` and the original's objects stay unchanged; git may refresh the mtime of the original's shared index file. Unmerged entries are exit 2 `index has unmerged paths`; intent-to-add entries are left out.
3. The files. `read-tree --no-sparse-checkout <tree>` into a new index `<export>/.git/index` (never the copy, so no skip-worktree bit is carried over), then `checkout-index -a -u` with `GIT_DIR` the original's git dir, `GIT_WORK_TREE` the export and `GIT_INDEX_FILE` the new index, both calls with the object variables of step 2 (for the commit source only those of a push), and no `--prefix` (with it git reads the `.gitattributes` of the original's work tree). So every `filter.<name>.*` command, `core.autocrlf`, `eol` and the committed or staged attribute rules apply, and a filter that reads the git directory (git-crypt) finds it; `-u` records the stat data, so no `update-index --refresh` follows. A filter that fails is an error naming it: git writes the raw blob and exits 0 when an optional smudge filter fails, which would pass a different tree, so the `checkout-index` call sets `filter.<name>.required=true` (through `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`) for every driver whose last `process` value is not empty, or, when it has none, whose last `smudge` value is not empty (a `process` value that is set and empty makes git run no filter; the driver name is taken as bytes). A driver with a `clean` command only is left out: git refuses to check out a required driver that has no smudge command. A path with a colon in a list of objects is quoted, as git reads `GIT_ALTERNATE_OBJECT_DIRECTORIES`; a newline in a path of the repository is exit 2 `a path of the repository has a newline`. Values of the config that are not UTF-8 are copied byte for byte. A gitlink is an empty directory. Ignored files (`node_modules`, build output) are not there.
4. The rest of the repository: `objects/info/alternates` with absolute paths (the original's objects directory and its own alternates, and the quarantine directories of a push), a copy of `shallow`, `info/attributes` and `info/exclude`, the config below, the refs and HEAD.
5. Refs: `refs/heads/*` and `refs/tags/*` are copied. Remote-tracking, notes and replace refs are not.
6. HEAD: for `status <ref>`, the audit and the gate the judged commit, detached. For the index source the current HEAD commit of the original, detached (unborn if there is none). `git status` in the export shows nothing for a commit and exactly the staged changes for an index.

- Hashing a file of the export (clean filter) runs with `GIT_DIR` the original's git dir and `GIT_WORK_TREE` the export.
- Config: the export's own config file is written directly (mode `0600`, never through `git config <key> <value>`, whose arguments show in the process list) from the effective values, in all scopes, of an allow list of keys (values are quoted by git's config rules): `core.*` except `core.hooksPath`, `core.worktree`, `core.bare`, `core.fsmonitor`, `core.repositoryFormatVersion`, `core.splitIndex`, `core.sshCommand`, `core.askPass`, `core.gitProxy`, `core.commitGraph` and the sparse keys, plus `filter.*`, `diff.*`, `grep.*`, `status.*` and `i18n.*`. Nothing else is copied, so a token under any other key never reaches the temp root; git in the export reads the global and system files itself.
  - The export sets `core.hooksPath=/dev/null` (wins over a global one; no hook runs, whatever `init.templateDir` says), `core.fsmonitor=false` and `core.commitGraph=false`.
  - A filter that needs the original's git dir fails for the git commands a check runs in the export; this is a limit.
- Environment: for `computed` commands and checks that run in an export, and for every git call that uses it, every variable whose name begins with `GIT_` is removed; vouch then sets only what that call needs. The git helper of section 9 adds the hook's `GIT_DIR` and `GIT_INDEX_FILE` back for calls on the original; a call on the export must not inherit them.
  - Exception: git calls on the original during a push keep `GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES` (the new objects are visible only through them); the export lists that quarantine as an alternate.
- Isolation: a command that writes refs, config or objects in the export changes only the export. This is not a sandbox: a command can still reach the original by its absolute path.
- Shapes: it works from a linked worktree (the original's objects, config and `info` are those of the common dir), in a shallow clone (the export copies `shallow`) and with a sha256 object format. A partial clone with missing objects is an error naming the object (exit 2, the gate refuses), never a pass.
- Leftovers: the export is removed when the command ends; a killed command leaves it. `vouch prune` removes the directories of the temp root that match the export name pattern, belong to the current user, are older than one hour and hold a free `flock` (the lock file is inside the export's `.git/`); it never follows a symlink and removes nothing else.
  - Limit: a hook in a sandbox may use another temp root, whose leftovers `prune` does not find.
  - Limit: a `computed` command that leaves a background process can recreate the export's directory after its removal; such a leftover has no lock file, so `prune` must handle a matching directory without one.
  - Signals: the gate hooks (`pre-commit`, `reference-transaction`) handle SIGINT and SIGTERM like `status`: the running command is stopped, no further command is started (a command that starts in the moment of the signal gets SIGTERM at once), the export is removed and the hook refuses (exit 1, the refusal printed once and the event `refused`, also when the command ignored SIGTERM and printed the right path); a signal never ends in an accepted update.
- Limit: two paths that differ only in case on a case-insensitive disk make `checkout-index` fail (`already exists, no checkout`, exit 2).
- A `computed` command must print the same lines in the work tree (`run`) and in the export, so it must not depend on HEAD, on refs or on ignored files. This is the same class as an incomplete `inputs` list, and vouch cannot enforce it.
  - A different set gives a different fingerprint: the entry is `missing`, unless a pass was recorded for exactly that set and content, which then counts.
  - So a command that breaks the rule can yield a pass that belongs to a smaller set of inputs.
- An export's `fail` has the fingerprint of the same content in the work tree, so by RF-REC-3 it ends a pass there until the check is rerun.
- `[versions]` and `[env]` are read in the work tree while the check runs in the export.

## 3. Record

RF-REC-1, RN-EVT-1. Directory: `<git-common-dir>/vouch/` (in the main checkout the common dir is `.git` inside it), or the value of `vouch.recordDir`. vouch reads `vouch.branch` and `vouch.recordDir` only with `git config --file <git-common-dir>/config`, and every git call vouch makes clears `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`, `GIT_CONFIG_VALUE_<n>`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`, `GIT_REPLACE_REF_BASE`, `GIT_SHALLOW_FILE` and `GIT_DIR`, and every other `GIT_*` variable, and sets `GIT_NO_REPLACE_OBJECTS=1` and `GIT_GRAFT_FILE=/dev/null`, and passes `-c core.commitGraph=false` and `-c advice.graftFileDeprecated=false`. Each stops a forged file from hiding a commit's parents from the gate or the audit: `<git-dir>/info/grafts` (not switched off by `GIT_NO_REPLACE_OBJECTS`) and a forged `<git-dir>/objects/info/commit-graph` with a wrong parent for a middle commit. A forged `<common-dir>/shallow` cannot hide a commit behind a pass: a cut either breaks the ancestry check or leaves the merge commit visible, which is refused; the audit may then not list the side branch's commits, but it still reports the merge. Git does not re-hash every loose object it reads, so a forged object file is not detected; this is a limit. Every call on the original also removes all `GIT_*` variables and adds back only what it needs (section 9). No environment variable and no `vouch.toml` key changes the directory. A relative `vouch.recordDir` is resolved against the common dir; `~` is not expanded. Hooks resolve the common dir from the `GIT_DIR` git passes them (`git --git-dir=<GIT_DIR> rev-parse --git-common-dir`), not from the current directory, so a repointed worktree `.git` file cannot show them a different record than the one git writes refs through. `hooks install` creates it with mode `0700`; any later command verifies it (section 9). The record is `record.jsonl` (mode `0600`) in it.

One JSON object per line, one `write` call on an `O_APPEND` file, at most 4096 bytes (a record line has fixed-size fields, so it is under 512 bytes):

```json
{"v":1,"ts":"2026-12-08T10:15:00.123Z","check":"go-test","fp":"<64 hex>","outcome":"pass","attempts":1,"secs":12.4,"run":"r-20261208T101500123-a1b2c3","wt":"<worktree id>"}
```

Outcomes recorded: `pass`, `flaky`, `findings`, `covered`, `fail`, `timeout`. A `covered` line also carries `by`, the fingerprint of the covering entry; it holds for entry E only if E's own config has a check that covers E's name and that covering entry's current fingerprint equals `by` and has a pass. A `covered` line that does not hold is skipped as if absent.

RF-REC-3. The lines with one `check` (its name without `@branch`) and one `fp` are read in file order, not by `ts`; the last line that is not skipped decides. `pass`, `flaky`, `findings` and `covered` give a pass; `fail` and `timeout` end it; a newer pass line restores it. `flaky` is a single line of a run that passed after a retry, so it is a pass. If no line is left after skipping, the entry has no pass and no reason (`reason` null, plan kind `none`).

- The covering entry needs a pass of its own (a line that is not `covered`); coverage does not chain, so a cycle gives no pass.
- A covering entry whose pass has ended no longer covers, so the entries it covers lose that pass.
- A failure of a run is not undone by a `covered` line of the same run: when the own command of a check ended `fail` or `timeout` in this run, vouch writes no `covered` line for that check name and fingerprint, whichever finishes first. The covered entry's result is `not_run` with the note `<name> failed on the same inputs`, and nothing is recorded for it. The check of the failure and the append of a `covered` line are one step under one lock, so no order of finishing leaves a `covered` line after the `fail`; a `covered` line written before it is decided by the later `fail`. A `covered` line of a later run restores the pass as above.
- A check that fails after a pass is `missing` in `status` and refused by the gate.
- Known limit: rerunning a flaky check until it passes restores the pass.
- Known limit: the same-run rule concerns `covered` lines only. Entries that differ only in `timeout` collapse into one that runs once with the smaller `timeout` (the union rule, section 2), so raising only `timeout` does not get past a protected entry. Two entries of one check name and fingerprint exist side by side only when `manual`, `covers` or the set of covering checks differs as well; when both then run their own command (also when `timeout` differs too), they write lines for one name and fingerprint, and the last line decides. A later own `pass` of the same run counts, but such an entry runs under the protected `timeout` too ("Both configs"), so raising its own `timeout` does not get past it.
- Known limit: passes recorded before the tip's `timeout` or `require` became stricter still count, because the record stores neither key.

Audited lines (RF-AUD-3) are a second kind of line, written only by the audit (section 9):

```json
{"v":1,"ts":"2026-12-08T10:15:00.123Z","kind":"audited","commit":"<40 or 64 hex>","wt":"<worktree id>"}
```

- The line has no `check`, `fp` or `outcome`, so it is never a pass. An older vouch finds a line that is not an entry: it ignores it and `vouch doctor` counts it as unparseable; its `prune` keeps it as an unreadable line. Nothing grants a pass by it there.
- Only the audit reads or writes it; `status <ref>`, `run`, `plan` and the gate ignore it. A new vouch's `doctor` counts it as valid.
- The record write rule of this section holds (one `write`, under 512 bytes).

A short write or a write error fails the command with exit 2. Readers ignore a line that does not parse, has an unknown `v`, or is the last line without a newline; `vouch doctor` counts them.

Locking: an append (record or events) takes an exclusive `flock` on `<dir>/lock`, opens the file, writes a `\n` first if the file does not end with one, writes the line, closes, unlocks. `prune` holds the same lock while it rewrites `record.jsonl` (temp file in the same directory, rename). It drops a line only if its `ts` is older than `[run] keep_days` and every other line of the same check and fingerprint is older too (by `ts`, whatever the file order), so it never turns a missing entry into a pass (RF-REC-3): no `fail` or `timeout` goes while an older pass of its group stays. Groups are judged one by one, so pruning the old pass of a covering check can make an entry it covers missing. It keeps every audited line.

- When it drops at least one line it writes `prune.json` in the record directory (mode `0600`, temp file and rename, under the same lock) before it renames the new `record.jsonl` into place, so a crash between the two leaves a cutoff for lines that are still there, never lines gone without one.
- Content: `{"v":1,"ts":"<time of the prune>","cutoff":"<RFC 3339 cutoff>","dropped":<n>}`, replacing an older one (`cutoff` stays the later of the two); a prune that drops nothing leaves it.
- `prune.json` is checked like the record files (Record trust). A file that does not parse, has an unknown `v`, has no readable `cutoff` or has a `cutoff` that is not RFC 3339 is corrupt: it counts as "no cutoff known", the audit prints `vouch: note: prune.json is corrupt: <reason>` and says a pass may have been pruned on every missing commit, and `vouch doctor` reports it; the next prune that drops lines rewrites it. A `ts` that is not RFC 3339 does not make it corrupt: the audit names the prune as `an unknown time`. Anything in its place that is not a regular file, such as a directory, is corrupt too, and a prune that would drop lines then exits 2 and drops nothing (the rename onto it fails before `record.jsonl` is touched) until the thing is removed by hand; no line is lost.
- The audit reads `record.jsonl` first and `prune.json` second, because a prune writes `prune.json` before it replaces `record.jsonl`: a pass the audit did not see is then already covered by a cutoff.
- Known limit: a prune by vouch 0.1.0 dropped lines without writing `prune.json`, so the audit says nothing about it; a pass it dropped is `missing` with the causes sentence, exit 1, but no pruned line.
- The temp file of `prune.json` is `prune.json.tmp-<pid>`, created with `create_new`: a prune never unlinks a temp file that it did not create itself. A prune that fails to create its temp file of `record.jsonl` leaves `prune.json` written (a cutoff for lines that are still there).
- The audit writes no audited line while the repository is shallow (`git rev-parse --is-shallow-repository`) and none for a commit whose parents as `git rev-list --parents` reports them differ from the `parent` lines of its commit object (`git cat-file commit`): a boundary of a shallow clone or a forged `<common-dir>/shallow` shows a commit without parents, which would otherwise be judged as a root by its own config and pass for good. Such a commit is `error` (`the parents of <short> that git lists are not those of the commit`), and the audit prints `vouch: note: audited lines not written: the repository is shallow` when the range is an ancestor range of a shallow repository.

`--only` and `--all` results are recorded. A result is recorded only when it was not discarded (section 5).

## 4. Run logs and event log

Run logs: `<dir>/logs/<worktree-id>/<run-id>/<check>.log` (stdout and stderr interleaved, first line `# vouch: <command>`). `<worktree-id>` is the first 12 hex characters of the SHA-256 of the worktree top directory. Run id: `r-<UTC yyyymmddThhmmss>-<6 hex>`. A run folder gets an empty `done` file when the run ends. After a run, only the newest `keep_runs` folders with a `done` marker of that worktree stay; folders without a marker are never deleted. `vouch prune` also removes run folders of worktrees that no longer exist, but only those with a `done` marker or not modified for 24 hours (a worktree added a moment ago may still be running), and the worktree's folder once it is empty. Hint files `<dir>/hints/<check>.json` are written through a temp file and rename. `run --against` writes no hint for its protected entries, which would pile up as `<check>@<short>.json` per commit.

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

- A check runs as `sh -c <run>` in its own process group (`setsid`); stdin is `/dev/null`; the environment is the caller's minus a fixed list of git variables that vouch clears (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_WORK_TREE` and the config variables of section 3), and in an export every `GIT_*` variable is removed (section 2, "Export").
- On timeout, on Ctrl-C (SIGINT or SIGTERM to vouch) and on `fail_fast`: SIGTERM to the group, SIGKILL after 5 s. A timed-out check is `timeout` (a failure, note `after <timeout>`). Ctrl-C ends the run with `killed` for running checks and `not_run` for unstarted ones; nothing is recorded for them; the summary is printed; exit 1.
- Retries: a `fail` (not `timeout`, not `findings`) runs again up to `retries` times. A pass on attempt `n` >= 2 is `flaky` (a pass; shown with the note `passed on attempt <n>`). All attempts write to the same log, separated by `# vouch: attempt <n>`.
- After a check ends, its fingerprint is computed again from the same source. If it differs, the result is `discarded`: nothing is recorded, the note is `inputs changed during the run`, the verdict is `fail`.
- `require` commands run for every check that will run (not for cached ones), in declaration order, before any check starts. The first failing one prints `vouch: precondition for <name> failed: <command>`, exits 2, and nothing runs or is recorded.
- `run` selects the non-manual entries with no pass for their fingerprint. `--only <names>`: exactly these, cache ignored. `--all`: every entry including manual, cache ignored. `--against <ref>`: the protected side comes from `<ref>` (section 2). `--files <path>...`: the smart run limited to the checks the paths touch (see `plan --branch` in section 7 for what touches a check); a directory stands for the tracked and untracked files under it.
- `run --staged` (RF-STG-1; `run` only):
  - At the start the index is written as a tree from a copy of the index file, in the export's object store, as in section 2, "Export" (`.git/index` and the original's objects stay unchanged; unmerged entries are exit 2). Its `vouch.toml` is the local config; the protected side is as in section 2.
  - Selection is the smart run judged against that tree as the index source. `--only`, `--all`, `--files` and `--against` combine with it; `--config` does not (exit 2: the staged `vouch.toml` is the local config).
  - The checks run in an export of the tree (section 2, "Export"; HEAD is the current HEAD of the original), in the export's root; `require` runs there too. `[versions]` and `[env]` are evaluated in the top directory of the work tree, as `pre-commit` does, and `computed` in the export, so the fingerprints equal those `pre-commit` computes for the same index.
  - A selected entry whose `[env]` declares a name beginning with `GIT_` is exit 2 `[env] <name> of <check> begins with GIT_` before anything runs: the export removes it, so the check would not see the value its pass is recorded for. `status`, the gate and the audit compare the values only and run no check, so they accept such a name.
  - Results are recorded under the fingerprint of the tree; `run_start.source` is `index`; no hint files are written.
  - Before the first check the fingerprints are computed once more from the export's files as for a work tree; a difference is exit 2 (`export differs from the index in <check>`), because the check would run on other content than the one it is recorded for.
  - RF-FP-2 for an export: after a check ends, the same computation from the export decides. A check that changed a file of its inputs there, or created a non-ignored file that matches them, is `discarded`. A change of the real index or work tree during the run does not discard: the pass belongs to the snapshot.
  - The work tree and the real index are never touched, also not after Ctrl-C. The export is removed at the end and on Ctrl-C; a run killed with SIGKILL leaves it in the temp root.
  - Limit: the export holds no ignored files (`node_modules`, build output), so checks that need them fail or start cold; meant for direct commits of docs and the like.
- `covers`: if the covering and a covered check are both selected, only the covering one runs. When it passes, vouch records `covered` for the covered check under that check's own fingerprint; later runs treat it as cached like any pass. It records none for a check name and fingerprint whose own command ended `fail` or `timeout` in the same run (for example the local entry of the same name when the protected entry is covered); that covered entry is `not_run` with the note `<name> failed on the same inputs`. The user asserts the coverage: a covering check that does not read the covered check's inputs is a config error vouch cannot detect. A covered check that is not selected is unaffected. Coverage is per config entry (the protected entry is covered only by a protected entry).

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
- Gate warning (RF-AUD-5): when `git config vouch.branch` is set in the common git config (hooks were installed once) and the gate is off (section 9, "Audit"), `run` prints `vouch: warning: gate off: <reason>` to stderr first; the exit code is unchanged. Without `vouch.branch` it prints nothing, so vouch used as a plain runner is quiet. There is no opt-out key.

### `plan`

```
vouch plan: 2 to run, 3 cached, 1 manual
run      go-test   internal/server/x.go changed
run      tsc       no pass recorded
cached   fmt       passed 2026-12-08T10:15:00Z
manual   e2e
covered  arch      by go-test
```

Line: `<action padded to 8> <name padded> <reason>`. Reason kinds for `run` (JSON `kind`): `changed` (`<path> changed`, `added`, `removed`; up to 3 paths, then `and <n> more`), `definition` (`definition changed`), `global` (`global input <path> changed`), `env` (`env <NAME> changed`), `version` (`version <name> changed`), `failed` (`failed after its last pass`: the current fingerprint has an effective pass line and the last effective line is `fail` or `timeout`, RF-REC-3; it takes precedence over the others), `none` (`no pass recorded`). The others compare with the hint file written after each run (file map and component digests of the last fingerprint of that check); the hint is untrusted and never decides a pass. `plan --branch [--base <ref>]` lists the checks that the files changed since `merge-base <base> HEAD` touch, work tree included (staged, unstaged, deleted and untracked files); the cache applies as in a smart run, so a touched check with a pass is listed `cached`. A check is touched by a changed file that matches its `inputs` (reason `changed`), by any changed file that matches `[global] inputs` (`global input <path>`), by a changed `vouch.toml` (`vouch.toml changed`, local checks), and always when it has `computed` inputs (`computed inputs`) or no `inputs` (`no inputs: always`); JSON `kind` is `changed`, `global`, `config`, `computed` or `no_inputs`. `run --files` selects by the same rule. Selection may run too much, never too little. Exit 0 (2 on errors).

### `status [<ref>]` (default `HEAD`)

```
missing   go-test         protected branch config
missing   tsc             commit config
vouch status: fail: 2 of 14 entries missing at 1a2b3c4 (go-test, tsc)
```

One line per entry (check, config) that is `missing`; identical definitions collapse into one entry; counts are over entries. Line: `<outcome padded to 9> <name> <config>` with config `protected branch config` or `commit config`, then, when there is a reason, `: <reason>`: `failed after its last pass` (RF-REC-3) or `computed failed (exit <n>): <stderr tail>` (RF-EXP-3; the tail is the last 3 lines of the last 1 KB of stderr, each cut to 200 characters, joined with ` / `).

- At most 20 `missing` lines, then `... <n> more entries`; the verdict counts all. With `--against <ref>` (RF-CLI-2) the protected entries are named `<name>@<short>`.
- Verdict on pass: `vouch status: pass: <n> entries passed at <short sha>`. A check that passed shows no line.
- The gate's refusal names the reasons of the missing entries it lists (at most 5).
- The gate warning of section 9 ("Audit") comes first, on stderr. Exit 0 pass, 1 missing, 2 error.

### `status <ref> --since <base>`

Judges every commit of `<base>..<ref>` (section 9, "Audit"). Lines, each `<kind padded to 9> <short sha> <detail>`:

```
vouch: warning: gate off: pre-commit hook missing
vouch: base: origin/main -> 0a1b2c3d4e5f60718293a4b5c6d7e8f901234567
vouch: warning: config changed in a1b2c3d..4e5f6a7 (informational):
weakened  9a8b7c6 removed arch
weakened  9a8b7c6 definition changed go-test
weakened  9a8b7c6 gate changed
merge     5d6e7f8 merge commit
error     7c8d9e0 vouch.toml on the commit 7c8d9e0: <message>
missing   1a2b3c4 2 of 14 entries missing: go-test, tsc
vouch: a pass may have been pruned: vouch prune of 2026-12-01T09:00:00Z dropped lines older than 2026-09-02T09:00:00Z
vouch: a missing pass can have these causes: the commit landed without it; a check of its parent's config changed or was removed in the same landing (the gate judged it by the old tip's config); a tool upgrade changed `[versions]` or `[env]` (an upgrade before the first audit has no audited lines to protect the commits that landed before it); a prune dropped it. To check a commit again: git worktree add --detach <dir> <commit>; in <dir>: vouch run --against <commit>^; then repeat this command. A root commit has no parent: in <dir> run `vouch run --against <commit>` instead. `vouch status <commit> --against <commit>^` lists every missing check. For a root commit: `vouch status <commit> --against <commit>`.
vouch status: fail: 3 of 5 commits not passed in a1b2c3d..4e5f6a7 (1a2b3c4, 5d6e7f8, 7c8d9e0)
```

- `vouch: base: <name> -> <full commit id>` is the first line: the commit `<base>` resolved to (a name an agent can move; the caller may pass a commit id). `--json` has `since`.
- `ancestry  <base short> is not an ancestor of <ref short>` replaces the commit lines; nothing else is judged. The verdict is `vouch status: fail: <base short> is not an ancestor of <ref short>, nothing judged`; `--json` has `ancestor` false and empty `commits` and `weakened`.
- The audit reads the configs of the commits, not the work tree's: it works when the work tree has no `vouch.toml`. A `[versions]` command runs once per audit (its output is kept for the commits that follow, keyed by the repository, the command text and its timeout; it does not depend on the commit), as does the object format query.
- `weakened` lines (RF-AUD-2) come first, as a block under the warning, at most 20 (then `... <n> more`); they print whatever the verdict, also for audited commits. The `change` words (JSON in brackets) are `removed` [`removed`], `definition changed` [`definition`], `made manual` [`manual`], `coverage changed` [`coverage`], `global inputs changed` [`global`], `env changed` [`env`], `versions changed` [`versions`], `gate changed` [`gate`], `retries changed` [`retries`], `require changed` [`require`], `timeout changed` [`timeout`] and `config deleted` [`config_deleted`]. `global`, `env`, `versions`, `gate` and `config deleted` name no check (JSON `check` null); `gate` means `branch` or `direct_paths` changed.
- `merge`, `error` and `missing` lines together are at most 20, in range order, then `... <n> more commits not passed`; the verdict counts all. `missing` names at most 3 checks, then `and <n> more`. Every line except the causes sentence and the verdict is cut to 200 characters (RF-OUT-1). A line of a `missing` commit uses the reasons of the plain status.
- Budget: the plain and the audit form share the 12,000 bytes of RF-OUT-1 (`OUTPUT_BYTES`, counted in bytes, not characters), and room is kept for the base line, the notes, the causes sentence and the verdict before any line is printed. The verdict names at most 5 commits (or, in the plain form, 5 checks), then `and <n> more`. The causes sentence, the recovery command and the commit ids of the lines printed are never cut.
- `--json` stays under the same budget and drops `pass` and `audited` entries before failures, counting them in `omitted` (the key is there only when something was dropped). The `missing` list of a commit is cut to 20 entries and its `error` to 300 characters; when the failing commits still do not fit, to 3 entries and 120 characters, then to none and 40, then to none and 10, so that as many failing commits as possible are named; `missing_omitted` on every commit object counts the entries left out (0 when nothing was cut). A check name is cut to 80 characters, also in `weakened`. A ref or base name that is echoed (the base line, `ref`, messages) is cut to 80 characters; the resolved commit id is never cut.
- `--config` cannot be combined with `--since` (exit 2, message `--config cannot be combined with --since: ...`): the audit reads the configs of the commits. (Plain `status <ref>` checks that the file given with `--config` exists and lies inside the repository, but judges the commit's own `vouch.toml`; the file is not used.)
- The pruned line appears only when a commit is `missing` and `prune.json` exists (section 3) or is corrupt (then it reads `vouch: a pass may have been pruned: no cutoff is known`); the causes sentence appears once when any commit is `missing` and lists causes, it does not name one. After the commit lines the order is: the corrupt-`prune.json` note (`vouch: note: prune.json is corrupt: <why>`, also when every commit passed), the pruned line, the causes sentence, the not-written note, the verdict.
- An audited commit is judged like any other except that its pass check is skipped: the merge ban, a config that cannot be read and a range without any `vouch.toml` still apply to it. The verdict of a passed range says `(<k> audited earlier)`.
- `audit_note` holds the note without its `vouch: note: ` prefix. `pass_may_be_pruned` is false (not `null`) on commits that are not `missing`.
- A commit skipped because of an audited line shows no line and counts as passed. Verdict on pass: `vouch status: pass: <n> commits passed in <base short>..<ref short> (<k> audited earlier)`; empty range: `vouch status: pass: 0 commits in <base short>..<ref short>`.
- When the audited lines could not be written (record not writable): one line `vouch: note: audited lines not written: <reason>` before the verdict; verdict and exit code stay.
- Exit 0 pass; 1 any violation; 2 error (unknown ref, config, untrusted record).

### `which`, `file`, `list`, others

- `which <path>...`: per path and check one line `<path>: run <name> (<glob>)` or `<path>: file <name> (<glob>)`; none: `<path>: no check`. `<glob>` is the last matching positive glob. Exit 0.
- `file <path>...`: per path and check with `on_file` whose `inputs` match, `pass <name> <path> <secs>s` or `fail <name> <path> <secs>s` plus the excerpt (no `log:` line, output is not kept), then `vouch file: pass` or `vouch file: fail`. No match: `vouch file: no check for <path>`, pass. Never cached, never recorded. Exit 0/1.
- `list`: one line `<name> <manual|-> <last outcome for the current fingerprint or -> after=<names> not_with=<names> timeout=<d>`. Exit 0.
- `explain`, `log`, `last`, `init`: free-text output within the 12 KB budget; `--json` uses the generic shape.
- Exit codes of the others: 0 ok; 1 problems found (`config check` with errors, `doctor` with problems); 2 usage or runtime error. Gate hooks fail closed on any error.

### `--json`

Valid on every command: one JSON object on one line, nothing else on stdout. Every object has `"version":1` and `"command"`; field names are fixed; optional fields are `null`, never absent. On any error stdout is `{"version":1,"command":"<c>","error":{"exit":2,"message":"..."}}`. Commands without a shape below print `{"version":1,"command":"<c>","ok":true,"message":"..."}` (`ok` false when the exit is 1).

```json
{"version":1,"command":"run","run":"r-...","verdict":"fail","exit":1,"secs":13.1,"gate":"on","gate_reason":null,
 "checks":[{"check":"go-test","config":"local","outcome":"fail","secs":12.4,"fp":"<64 hex>","attempts":1,
            "note":null,"log":"/path","excerpt":["--- FAIL: TestX"]}]}
{"version":1,"command":"plan","branch":false,
 "checks":[{"check":"go-test","config":"local","action":"run","fp":"<64 hex>",
            "reason":{"kind":"changed","paths":["internal/x.go"]}}]}
{"version":1,"command":"status","ref":"HEAD","commit":"<40 hex>","verdict":"fail","exit":1,
 "gate":"off","gate_reason":"pre-commit hook missing","since":null,"ancestor":null,"commits":null,
 "weakened":null,"audited_written":null,"audit_note":null,
 "checks":[{"check":"go-test","config":"protected","outcome":"missing","fp":"<64 hex>","reason":null}]}
{"version":1,"command":"status","ref":"main","commit":"<40 hex>","verdict":"fail","exit":1,
 "gate":"on","gate_reason":null,"since":"<40 hex>","ancestor":true,"checks":null,
 "commits":[{"commit":"<40 hex>","result":"missing","missing":[{"check":"go-test","config":"local","reason":null}],
             "missing_omitted":0,"error":null,"pass_may_be_pruned":true}],
 "weakened":[{"commit":"<40 hex>","check":"arch","change":"removed"}],
 "audited_written":1,"audit_note":null}
{"version":1,"command":"which","paths":[{"path":"a.go","run":[{"check":"go-test","glob":"**/*.go"}],"file":[],"global":null}]}
{"version":1,"command":"list","checks":[{"check":"go-test","manual":false,"after":["fmt"],"not_with":[],
 "timeout":"10m","last":"pass"}]}
```

`config` is `local` (the worktree's, or for `status` the commit's own config) or `protected`; with `--against` the protected entries keep `protected` and the plain name. Plan `action` values: `run`, `cached`, `manual`, `covered`; `reason` is `null` unless `run`; its `kind` is one of those of the plan section and `failed`.

Fields of `status` and `run` for RF-AUD-1 to RF-AUD-5: `gate` (`on`, `off`) and `gate_reason` (`null` when on) are always present; `run` fills them whether or not the text warning shows.

- `gate_reason` is `null` when the gate is `on`, else exactly one of these strings: the first problem found per hook in `hooks status` order (`reference-transaction`, then `pre-commit`), each hook checked through in the order of the list below before the next hook, and hook problems before branch problems (`<hook>` is `reference-transaction` or `pre-commit`; so an edited `reference-transaction` with a missing `pre-commit` gives `reference-transaction hook edited`): `hooks directory invalid`, `<hook> hook missing`, `<hook> hook foreign`, `<hook> hook unreadable`, `<hook> hook names no binary`, `pinned vouch missing`, `<hook> hook not executable`, `<hook> hook edited`, `vouch.branch does not exist`, `vouch config unreadable` (the config or `[gate] branch` at the tip cannot be read), `vouch.branch differs from [gate] branch`, `no vouch.toml at the protected tip`. These are the problems `hooks status` reports (section 9); no other string occurs. A hook written by an older vouch does not turn the gate off: the text note `vouch: note: <hook> hook is from vouch <version>; run vouch hooks install` goes to stderr.
- In `status` the `reason` of a `checks` or `missing` entry is `null` or the text of section 7 (`failed after its last pass`, `computed failed (exit <n>): <tail>`).
- With `--since`: `since` is the commit `<base>` resolved to (40 or 64 hex), `ancestor` a bool, `checks` is `null`. Without it, `since`, `ancestor`, `commits`, `weakened`, `audited_written` and `audit_note` are `null`.
- When `ancestor` is false: `commits` is `[]`, `weakened` is `[]`, `audited_written` is 0, `verdict` `fail`, `exit` 1.
- `commits` has one object per commit of the range with `result` `pass`, `audited`, `missing`, `merge` or `error`; `missing` lists its entries (else `null`; cut as section 7 says) and `missing_omitted` counts those left out (always present, 0 when none); `error` is the message of an `error` commit (else `null`); `pass_may_be_pruned` is true on a `missing` commit when `prune.json` exists or is corrupt.
- `weakened` lists `{commit, check, change}` with `change` one of the JSON words of section 7 (`check` is `null` where that section says so). `audited_written` is the number of lines written, `audit_note` the text of the not-written note.
- A violation sets `verdict` `fail` and `exit` 1; `commits` and `weakened` follow the 12 KB budget with `omitted`. In `which`, `global` is the `[global] inputs` glob the path matches (it touches every check), else `null`. When entries are dropped to stay under 12 KB, a top-level `"omitted": N` counts them (`plan`, `which`, `list`).

## 8. CLI

The commands are those of the table "Command interface" in `docs/plan/bootstrap.md`; their purposes are not copied here. `vouch` alone is `vouch run`. `vouch hook <name>` is an internal command the installed hooks call; it ignores every `VOUCH_*` environment variable. Global options are those of the plan; `--jobs` overrides `[run] jobs`, `--fail-fast`/`--no-fail-fast` override `[run] fail_fast`.

- Exit 0 ok, 1 failed or missing or findings or problems found, 2 usage, config, precondition, or runtime error (git missing, record write failure, untrusted record); per command in section 7.
- RF-CLI-1. `--dir <path>` is the last argument. It names any directory inside a git repository whose top directory holds `vouch.toml` (with `--against` the file may be missing, RF-CLI-2); a worktree of that repository is acted on as such. Any other place, or `--dir` in another position or twice: `vouch: --dir must be the last argument` or `vouch: <path>: no vouch.toml`, exit 2.
- RF-CLI-3. A `<ref>`, `<base>` or `--against` name resolves in this order, the first rule that applies decides:
  1. A full hex id of the repository's hash length is that commit.
  2. `HEAD` and `@` are HEAD. A name that begins with `refs/` is exactly that ref.
  3. For any other name vouch itself collects what exists among `refs/heads/<name>`, `refs/tags/<name>`, `refs/remotes/<name>`, `refs/remotes/<name>/HEAD`, `refs/<name>`, `<git-dir>/<name>` (such as `ORIG_HEAD`) and a commit with that abbreviated id. It does not rely on git's warning, which `core.warnAmbiguousRefs` can switch off.
  4. `refs/heads/<name>` alone, or with only `refs/tags/<name>` beside it, is that branch. One candidate of another kind is that one. Every other combination is exit 2 `ambiguous ref <name>`.
  5. No candidate: git's normal resolution.
  - For a revision expression the order applies to the name before the first `~`, `^`, `@{` or `:`. The name is replaced by the full ref name it resolved to (not by the commit id, which has no reflog). An empty name (`@{1}`) is left to git. For `@{upstream}`, `@{u}` and `@{push}` the branch's short name is used. A result that is not a commit is exit 2.
- Options of M2: `run --staged` (section 5), `run --against <ref>`, `plan --against <ref>` and `status <ref> --against <ref>` (section 2), `status --since <base>` (section 9, "Audit"; `<ref>` defaults to `HEAD`). On any other command, or `--staged`/`--since` with the options excluded in their section: exit 2 with usage.
- An option not valid for a command: exit 2 with usage.

## 9. Gate

`vouch hooks install` writes `reference-transaction` and `pre-commit` (each `#!/bin/sh`, a marker line `# vouch-managed <vouch version>`, and `exec '<absolute vouch path>' hook <name> "$@"`, the path of the running binary pinned; `reference-transaction` exits 0 in the shell unless its state is `prepared`) and sets `vouch.branch` in the common git config from `[gate] branch`; it creates the record directory (mode `0700`). `vouch doctor` reports when `vouch.branch` differs from `[gate] branch` of the protected tip's config; rerunning `hooks install` updates it. The directory is `<git-common-dir>/hooks`, or `core.hooksPath` if set and outside every worktree (inside a worktree: exit 2); a relative `core.hooksPath` is refused (exit 2) because git resolves it per worktree, so it must be absolute (`~/` is expanded). A hook file without the marker is not overwritten (exit 2). A missing pinned binary makes the hook refuse.

The marker is the line `# vouch-managed` (no version, shown as `(unversioned)` in `hooks status` and in the note: written by a vouch before the version was added, counts as older) or `# vouch-managed <version>`. "Edited" is decided by reading the marker version and the pinned path from the file, rebuilding the text this binary writes with that path and comparing it with the file; a hook of an older version is compared with the running binary's template, so only a difference beyond the version and the path is an edit. Old templates are kept when the template changes, so an unedited older hook is not "edited". A newer version is compared with the running binary's template too. Equal apart from version and path: a problem with the remedy to upgrade vouch, and the gate stays `on`. Any other difference, or a version that does not parse (three numbers `x.y.z`, optionally followed by `-<pre-release>`, ordered as semver orders them), is `<hook> hook edited` and the gate is `off`; if a newer vouch really wrote it, the remedy is the same upgrade. An older binary sees the new marker line as foreign. The crate version is raised in the increment that adds the version to the marker. The command prints that the first merge needs one full `vouch run`. `vouch hooks status` prints the hooks directory, for each hook whether it is installed by vouch (marker), foreign or missing, the pinned binary (missing, this binary or another one), the version in the marker (a hook written by an older vouch than the running one is a problem there and in `vouch doctor`: remedy `hooks install`; the gate stays `on`, see "Audit") and `vouch.branch` against `[gate] branch` of the config at the tip of `vouch.branch` (`vouch doctor` uses the same comparison; a missing branch or a tip without `vouch.toml` is a problem); exit 0 when both hooks are installed by vouch, unedited, executable (git ignores a hook without the owner execute bit; the remedy is `hooks install`), with an existing pinned binary and the branches agree, else 1. `vouch hooks uninstall` removes only hook files that carry the marker, says which foreign hook it left, keeps the record and `vouch.branch`, and is idempotent. `vouch doctor` prints one `problem:` line with its remedy per problem (git older than 2.44, hooks, `vouch.branch`, record trust, unparseable and unknown-`v` lines, a torn last line, stale `record.jsonl.prune-<pid>` and `prune.json.tmp-<pid>` temp files), then a verdict; exit 0 without problems, 1 with, 2 on a runtime error; an untrusted record is a problem there, not exit 2. `vouch prune` keeps every line the readers would ignore (unparseable or not a full entry, unknown `v`, torn last line), keeps everything when `keep_days` is so large that the cutoff overflows, removes stale `record.jsonl.prune-<pid>` and `prune.json.tmp-<pid>` temp files of a crashed prune (pid not alive, or over an hour old; symlinks are unlinked, never followed), removes leftover export directories (section 2, "Export"), and leaves `events.jsonl` alone.

Hooks run as children of git, so inside the agent's sandbox. They only read the record and never write it; they ignore every `VOUCH_*` variable. A hook keeps for its git calls only `GIT_DIR`, the quarantine variables of a push (`GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`: new objects are visible only through them) and, for `pre-commit`, `GIT_INDEX_FILE`; every other git variable is cleared as in section 3, and the variables and `-c` options of section 3 against grafts and a forged commit-graph are set. A call on an export does not get those variables back (section 2, "Export"). The protected branch is `vouch.branch` (default `main`), read as in section 3, never from a tip.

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

RF-GATE-3. Applies only when the current branch is the protected branch. It refuses if a staged path matches no `direct_paths` glob, or if `status` of the index source has no pass for an entry. It records nothing.

- `computed` inputs of the index source run in an export of the index built as in section 2, "Export": from a copy of the hook's `GIT_INDEX_FILE`, with the export's object store (the original's objects as alternates), so the hook leaves `<git-dir>/index` and the original's object store unchanged; the work tree and untracked files play no part.
- The refusal names `vouch run --staged` (outside the sandbox it records the pass for the index).
- `git commit -a` and `git commit <path>` give the hook a temporary index (`GIT_INDEX_FILE`) that `run --staged` does not see: the user stages first (`git add`), then runs `vouch run --staged`, then commits.

### Audit

RF-AUD-1 to RF-AUD-5. The hooks cannot see every move of the protected branch: `git branch -C <other> <protected>` moves it and git (2.54.0) calls no `reference-transaction` hook, for loose and packed refs; hooks may be missing and `core.hooksPath` may point elsewhere.

`vouch status <ref> --since <base>` judges the commits that landed (output in section 7). Run it after every landing and before a push (`vouch status main --since origin/main`). A repository that adopts vouch uses the adoption commit as its first base: older commits have no passes.

- RF-AUD-1. Violations, each printed, exit 1: `<base>` is not an ancestor of `<ref>` (then nothing else is judged; the ancestor test runs with the protections of section 3); a merge commit in `<base>..<ref>` (kind `merge`; its passes are not judged); a commit whose config cannot be read (kind `error`); a commit of the range that lacks a pass for any entry (the judging of `status <ref>`, RF-REC-3).
  - One bad commit does not stop the audit: every other commit is still judged and printed.
  - The base itself is not judged; an empty range passes. Exit 2 for errors outside the commits (unknown or ambiguous ref, untrusted record).
  - A commit whose content really fails keeps the audit red until the base moves past it; there is no waiver.
  - The base is a local ref that an agent can move: the audit prints the commit id `<base>` resolved to (text and `--json`), and the caller can pass a commit id.
- RF-AUD-2. Each commit is judged by the union of its parent's config and its own (the parent takes the place of the protected side). So a commit that removes a check still needs that check's pass, and later commits do not.
  - A commit with no parent (a merge of unrelated histories puts one in the range) is judged by its own config only.
  - Neither side has a `vouch.toml`: kind `error`, `no vouch.toml in <short> or its parent`. Only one side has it: that one judges, as in section 2. A commit that deletes `vouch.toml` is judged by its parent's and lists `config deleted`.
  - A merge commit is not judged for passes; its changed config is listed against its first parent.
  - An invalid `vouch.toml` on either side of a commit: kind `error` with the message, for that commit only.
  - The audit is looser than the gate: it uses the parent's config, so a commit that removes a check does not need it in the next commit. It is stricter in one way: commits that land together and add or change a check and then change or remove it are judged by the gate all by the old tip's config, by the audit by each parent's, so a correct landing can be red (known limit below).
  - Therefore the audit lists every changed config within the range, whatever the verdict and also for audited commits: the `change` words of section 7 (a check removed, its definition (`run`, `inputs`, `computed`, `findings_exit`), `manual`, `covers`, `retries`, `require`, `timeout`, `[global] inputs`, `[env]`, `[versions]`, `[gate]` `branch` or `direct_paths`, or a deleted `vouch.toml`). A check that is added is listed (as `coverage changed`) only when it has a non-empty `covers`, because it can switch other checks off; an added check without `covers` only tightens and is not listed. A commit whose `vouch.toml` or whose parent's cannot be read or parsed is not compared, so it lists nothing; it is an `error` (exit 1) in any case.
  - Both sides are read by the code the gate uses (`vouch.toml` of the commit and of its parent), so an error names which side it is (`vouch.toml on the commit <short>: <problem>`, `vouch.toml on the parent <short>: <problem>`).
  - The list is informational (stricter changes are listed too) and changes no exit code.
- RF-AUD-3. For each commit whose passes were verified, the audit appends an audited line (section 3) keyed by the full commit id. A later audit skips the pass check for such a commit.
  - The lines cover only the passes: ancestry, the merge ban and the weakened-config list are computed over the whole range every time.
  - Reason: fingerprints include `[versions]` and `[env]` evaluated at judging time, so after a tool upgrade landed commits would look unpassed.
  - Only the audit reads or writes the lines; `status <ref>`, `run`, `plan` and the gate ignore them; `prune` keeps them.
  - A later `fail` of the same content does not undo an audited commit, but plain `status <commit>` reports it; a landed commit that is not audited yet is affected by such a fail.
  - Writing happens outside the agent sandbox. When the record is not writable, verdict and exit code stay and one note says the lines were not written. An untrusted record is exit 2 as elsewhere.
- RF-AUD-4. `prune` deletes lines, so vouch cannot know that a pass existed. When `prune.json` exists (section 3), the message of a `missing` commit says that a pass may have been pruned, with the time and cutoff of that prune; exit stays 1.
  - The output also lists the possible causes of a missing pass once, without naming one (landed without it; a check changed in the same landing; a tool upgrade; a prune) and the remedy: check the commit out detached in a worktree (`git worktree add --detach <dir> <commit>`), run `vouch run --against <commit>^` there (for a root commit, which has no parent, `vouch run --against <commit>`), and repeat the audit.
  - When the old check of the parent's config cannot pass any more on that content, the run fails and the audit stays red until the base moves past the commit.
  - A commit that never passed does not get through without that run.
  - `--against` is needed because `run` takes the protected side from the branch tip, so a check that exists only in the parent's config would not run (section 2).
  - The detached worktree must be clean: a pass recorded from a dirty tree has another fingerprint.
- RF-AUD-5. `status` (with and without `--since`) prints to stderr `vouch: warning: gate off: <reason>` when the gate is off; the exit code is unchanged.
  - The gate is `on` when `hooks status` has no problem other than the marker version of a hook (older or newer than this vouch), else `off` with the first problem as `gate_reason` (the closed set of section 7, "--json"; per hook in `hooks status` order, the first problem of that hook; hook problems before branch problems). `--json` has `gate` and `gate_reason`.
  - After an upgrade of vouch, `vouch hooks install` is run again (it rewrites the marker version and the pinned path).
  - `run` prints the warning only when `vouch.branch` is set in the common git config (section 7); its `--json` fields are always present. No config key switches it off.

### Record trust

RF-REC-2. vouch refuses (exit 2; the gate refuses) a record directory or a file in it that is not owned by the current user, is group- or world-writable, or is a symlink. On macOS an entry with an extended ACL is refused too. Parent paths are not checked.

Known v1 limits, stated plainly:

- A check command from an editable `vouch.toml` runs outside the sandbox and could write the record; vouch does not defend against a malicious config.
- `git -c core.hooksPath=...` and its environment forms (`GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`) bypass the hooks.
- `git branch -C <other> <protected>` moves the protected branch without any hook call (git 2.54.0, loose and packed refs). The gate cannot refuse it; the audit finds it afterwards (section 9, "Audit").
- Replace refs (`git replace`), graft files (`<git-dir>/info/grafts`), a forged `<common-dir>/shallow` (section 3) and a forged `commit-graph` do not fool the gate or the audit: every git call vouch makes sets the variables and options of section 3.
- A forged loose object file is not detected (git does not re-hash what it reads); a git object store the agent can write is outside what vouch defends.
- `git branch -M other <protected>` is refused and the protected branch stays, but `other` is gone: git deletes it in an earlier transaction. `git branch -M <protected> other` is refused, for loose and packed refs.
- A filter that needs the original's git dir fails for the git commands a check runs in the export (section 2, "Export").
- Every smudge filter must succeed: vouch makes each driver with a smudge or process command required for the export, and says so in the error (`vouch requires every smudge filter of the repository to succeed`). A `process` filter that offers only `capability=clean` is refused too, although a plain checkout accepts it (git then writes the raw blob). A driver whose last `process` value is set and empty is not made required: git runs no filter for it.
- A quoted entry in an inherited `GIT_ALTERNATE_OBJECT_DIRECTORIES` (a path with a colon, quoted as git reads it) is split wrongly when vouch lists the original's alternates for the export of an index. The gate then refuses; it never passes wrongly.
- The audit judges a landing of several commits that change a check by each commit's parent, the gate by the old tip; a correct landing can be red. Land one commit at a time when a check changes (section 9, "Audit", RF-AUD-2).
- The base of the audit is a local ref an agent can move; compare the commit id the audit prints with the one you expect.
- Limits of an export (section 2, "Export"): a `computed` command that depends on HEAD, refs or ignored files; a `fail` of an export ends the pass of the same content in the work tree; `[versions]` is read in the work tree while the check runs in the export.
- In the main checkout the common dir is `.git` inside it; only the deny rule protects it there.

Documented deny rule: the sandbox must allow no write to the directories `<git-common-dir>/vouch` and `<git-common-dir>/hooks` themselves and their contents, `<git-common-dir>/config`, `<git-common-dir>/config.worktree` and `<git-common-dir>/worktrees/*/config.worktree` (for Claude Code: `Edit` deny rules and sandbox write denies on these paths). Accepted cost: agents cannot write the common git config (no `git push -u`, `git branch -u`, automatic upstream); the orchestrator or a human does that. The only way to change the record is running `vouch` outside the sandbox. `vouch doctor` checks `core.hooksPath`, the hooks, and the permissions of the record directory.

## 10. Acceptance checks

Each is a test in a throwaway git repository with stub checks.

- AC-1 (M1 part 1): a branch changes `internal/a.go` and `web/b.ts`; `run` runs the Go and web checks. After another change to `web/b.ts`, `run` runs only the checks whose inputs match it; the Go-only checks are `cached`.
- AC-2 (M1 part 2): `run` on a dirty tree passes; after committing everything, `run` runs nothing, and the protected branch fast-forwards to the commit with no check running.
- AC-3 (M1 part 2): `run` on a dirty tree, then commit only part of it (`git add -p`); the gate refuses until the checks whose fingerprints changed have passed.
- AC-4 (M1 part 1): a file a running check reads is changed during the run; the result is `discarded` and not recorded.
- AC-5 (M1 part 1): after a revert to earlier content, its checks are `cached`.
- AC-6 (M1 part 2): two worktrees run at once; all record and event lines parse and all results are present.
- AC-7 (M1 part 1): with `jobs = 8`, `not_with` and `after` are respected (observed by start/end timestamps); an `after` cycle fails the config load with exit 2.
- AC-8 (M1 part 1): a failing check prints at most 60 excerpt lines of at most 200 characters, the whole stdout stays under 12 KB, and its log path is shown (RF-OUT-1).
- AC-9 (M1 part 2): a non-fast-forward `git merge`, a `--no-verify` commit or update, `git branch -D <branch>`, and `git update-ref` to an unpassed commit are refused (RF-GATE-1, RF-GATE-2).
- AC-10 (M1 part 2): (a) the deny rule of section 9 is documented; (b) a test: vouch refuses a record directory or file that is a symlink, group- or world-writable, or not owned by the user (exit 2, the gate refuses) (RF-REC-2).

M2 (each in a throwaway repository with stub checks):

- AC-11 (RF-REC-3): a check passes, then fails on the same inputs: `status` says `missing ...: failed after its last pass`, `plan` gives the reason kind `failed`, the gate refuses.
  - Pass, fail, pass: pass again. The same for a covered check whose covering check fails after its pass, restored when the covering check passes again.
  - A `covered` line that does not hold is skipped and the last effective line decides; when none is left `status` shows `reason` `null` and `plan` the kind `none`. The covering entry needs a pass of its own: a covering entry that is itself only `covered` gives no pass (no chain).
  - A `flaky` line stays a pass.
  - A failure is not undone by a `covered` line of the same run: the protected config has `big` cover `small`, the branch only sets `manual = true` on `big`; `small` runs for the branch and fails while `big@main` passes. In both orders of finishing the run exits 1, the record has no `covered` line after the `fail`, `status` says `missing`, and the gate refuses a real ref update. A later run in which `small` does not fail covers it with `big@main` and restores the pass.
  - `prune` with timestamps out of order never leaves an older pass without the later `fail` of the same check and fingerprint.
- AC-12 (RF-AUD-1): `git branch -C evil main` with loose refs and with packed refs, hooks installed: `vouch status main --since <old main>` exits 1 and names the commit; the same when the copied commit drops the failing check from its config (the parent's config still requires it). Base not an ancestor, a merge commit in the range: exit 1. Empty range: exit 0. Unknown ref: exit 2. The base's resolved commit id is printed (text and `--json`). Text output with 50 unpassed commits stays under 12 KB and has the line `... <n> more commits not passed` before the causes sentence, if any, and the verdict; the verdict names at most 5 commits.
  - Text output with 50 unpassed commits stays under 12 KB and has the line `... <n> more commits not passed` before the causes sentence, if any, and the verdict; `--json` follows the budget with `omitted`.
- AC-13 (RF-AUD-2): the list of changed config shows each `change` word of section 7 (a removed check, a changed definition, `manual`, `coverage`, `[global] inputs`, `[env]`, `[versions]`, `[gate]` `branch` and `direct_paths`, `retries`, `require`, `timeout`, a deleted `vouch.toml`), in text and in `--json`, with exit code unchanged and also for commits that are audited.
- AC-14 (RF-AUD-3): after a pass, the audit appends one audited line per verified commit; the output of a `[versions]` command changes; an audited commit still passes, an unaudited landed commit is `missing` with the recovery message.
  - `prune` keeps audited lines; `status <commit>`, `run`, `plan` and the gate ignore them.
  - A later `fail` on an audited commit's content leaves the audit green but shows in `status <commit>`.
  - A record that is not writable: verdict and exit code unchanged plus the not-written note; an untrusted record: exit 2.
- AC-15 (RF-AUD-4): after a `prune` that dropped lines, a `missing` commit's message says a pass may have been pruned, exit 1; the causes sentence lists the four causes and names none.
  - A corrupt `prune.json` (not JSON, unknown `v`, no `cutoff`) counts as no cutoff known: the note appears, every `missing` commit says a pass may have been pruned, `doctor` reports it. A `prune.json` that is a directory is corrupt and a dropping prune exits 2 and keeps every line; an unreadable `ts` prints `an unknown time`.
  - With a crash simulated between the write of `prune.json` and the rename of `record.jsonl`, `prune.json` exists and the old lines are all still there.
- AC-16 (RF-AUD-5): `status` with hooks never installed, one hook deleted and a foreign hook prints the warning and `gate` `off`/`gate_reason` in `--json`, exit code unchanged; `run` warns only when `vouch.branch` is set and always has the fields. Each `gate_reason` of the closed set of section 7 is produced by a test. A hook with the bare marker `# vouch-managed` (no version) or an older version, unedited: `hooks status` and `doctor` exit 1, the gate stays `on`, the stderr note appears and the hook is not "edited"; the same hook with an edit is "edited"; an unedited hook with a newer version is a problem with the gate `on`; the same hook with an added `exit 0` is "edited" with the gate `off`.
- AC-17 (RF-EXP-1, RF-EXP-3): `computed = "git ls-files a.txt"`: `run` passes and `status <ref>` and the gate pass too. A failing `computed` gives `missing <check> <config>: computed failed (exit <n>): <tail>` in `status`, in the gate's refusal and in `--json`.
- AC-18 (RF-EXP-1, RF-EXP-2): in the export, HEAD is the judged commit, detached; branches and history are there; `git status` is clean with `core.autocrlf` and a clean/smudge filter set in the original; a gitlink is an empty directory.
  - No hook runs, with the global keys `core.hooksPath` (a directory with a hook) and `init.templateDir` (a template with a hook) both set; the `git commit` the test runs in the export sets its own identity.
  - The export has the `files` ref format, the original's object format and no hook from the template, with the global keys `init.defaultRefFormat=reftable`, `init.defaultObjectFormat=sha256` and `init.templateDir` set; a hook of the original (`post-index-change`) does not run during the build.
  - A smudge filter that fails (exit 3) is not a pass.
  - A push's quarantine objects are readable.
  - A command that runs `git update-ref`, `git config` and `git commit` there leaves refs, config and objects of the original unchanged.
- AC-19 (RF-STG-1): the example of the README: `README.md` changed and unstaged, `docs/plan.md` staged, check `docs` with `inputs = ["**"]`: after `vouch run --staged` the commit goes through; the same with an untracked file.
  - A fault only in the staged content fails the run; a fault only in the work tree does not.
  - The work tree and `.git/index` are byte-identical after the run and after Ctrl-C, the original's object store has no new object, and the export is gone.
- AC-20 (RF-STG-1, RF-GATE-3): the fingerprints of `run --staged` equal those `pre-commit` computes (with `[versions]` and `[env]`); a check that rewrites its own input in the export is `discarded`; `--config` with `--staged` is exit 2; an `[env]` name beginning with `GIT_` in a selected entry is exit 2 and `status` and the gate accept it.
  - `pre-commit` refuses a staged path outside `direct_paths` and an index without a pass, naming `vouch run --staged`, and records nothing.
  - `git commit -a` refuses until the files are staged and run.
- AC-21 (RF-GATE-1, RF-AUD-1; section 3): each forgery below hides an unpassed commit from neither the gate nor the audit, in a history of at least three commits (git reads the tip's parents from the real object, so two commits prove nothing):
  - a graft file `<git-dir>/info/grafts` that hides a commit in the middle of the audit's range (`GIT_NO_REPLACE_OBJECTS` alone does not stop it), and a graft that makes a base that is not an ancestor look like one, which still gives `ancestry`, exit 1;
  - a `<git-dir>/objects/info/commit-graph` with a wrong parent for a middle commit;
  - a `<common-dir>/shallow` that cuts a merged side branch, and one that cuts a linear range: the gate refuses both and the audit is exit 1; in a `--depth 1` clone the gate accepts a passed fast-forward and refuses an unpassed one;
  - a forged `<common-dir>/shallow` that makes a commit with a weakened config look like a root, and a real `--depth` clone whose boundary hides the side branch of a merge: the audit writes no audited line for any commit (the forged file, the shallow clone) and reports the commit whose parents differ from its object as `error`, never as a pass; exit 1.
  - stderr has no `grafts is deprecated` hint.
- AC-22 (RF-CLI-3): one case per rule of the order: a full id (also one that equals a branch name); `HEAD` with a branch called `HEAD`; a name that is a local and a remote-tracking branch, and one that is a local branch and an abbreviated id, each exit 2 `ambiguous ref`; a tag named like the protected branch (`status main`, `--since main`, `--against main` judge the branch); a name that is a tag and a remote-tracking branch, not a local branch, exit 2. Expressions: `main~1`, `main^` and `main@{1}` use the rule on `main`; `main:vouch.toml` is exit 2 (not a commit); `refs/remotes/origin/main` and `@` mean the real ones when branches `refs/heads/refs/remotes/origin/main` and `refs/heads/@` exist; a tag and a remote-tracking branch of one name is exit 2 also with `core.warnAmbiguousRefs=false`; `<commit>^` resolves normally.
- AC-23 (RF-AUD-2): two commits land together; the first adds or changes check C, the second changes or removes it: the gate accepts the landing, the audit is red for the second commit with the causes sentence, and the changed config is listed.
  - Recovery by `vouch run --against <commit>^` in a clean detached worktree, then the audit passes, when the old C can pass on that content; when it cannot, the run fails and the audit stays red. For a root commit the printed commands are `vouch run --against <commit>` and `vouch status <commit> --against <commit>`, and following them gives a green audit.
  - Landing the same two commits one at a time keeps the audit green.
- AC-24 (RF-CLI-2): `status <commit> --against <commit>^` lists every missing check of that commit as the audit judges it; `--against` with `--since` is exit 2; the gate ignores `--against`; `run --against` and `plan --against` use `<name>@<short>` for protected entries.
- AC-25 (RF-AUD-1, RF-AUD-2): a range holds a commit with an invalid `vouch.toml`, a commit without `vouch.toml` on both sides, a root commit (merge of unrelated histories) and a merge commit: each gives its own line (`error`, `error`, judged by its own config, `merge`), exit 1, and every other commit is still judged.
- AC-26 (RF-EXP-1): a smudge filter and a clean filter that read a file of the original's git directory (as git-crypt does) check out and hash right in the export; an unstaged `.gitattributes` change and a skip-worktree file leave the export equal to the staged tree; `core.splitIndex=true` works; no git call of vouch makes a lazy fetch into the original of a partial clone (`GIT_NO_LAZY_FETCH=1` in every call, the config reads of `status <ref>` and `--against` included: a missing `vouch.toml` blob is exit 2 naming the object; git 2.44 or later is required and `doctor` reports an older git, tested with a fake `git` earlier in `PATH`). The content of `.git/index` (not the mtime of a shared index) and of the object store of the original is unchanged after `status <ref>`, `pre-commit` and `run --staged`.
- AC-27 (RF-EXP-1, RF-EXP-2): `core.quotePath=false` and a non-ASCII file name: `git ls-files` in the export prints the same as in the work tree; a token planted under an unknown key (and under `sendemail.smtpPass` and `submodule.<name>.url`) is not in the export's config; the file has mode `0600`; `core.fsmonitor` is `false`; the test of the push case sets the quarantine variables itself, because `reference-transaction` in phase `prepared` does not get them from git.
  - An export built inside a `pre-commit` hook (`GIT_DIR`, `GIT_INDEX_FILE` set) and one built during a push (quarantine variables set) work, and a `computed` command in them sees no `GIT_*` variable.
- AC-28 (RF-EXP-1): an export from a linked worktree, from a shallow clone (also `--depth 1`) and from a sha256 repository; a partial clone with a missing object is exit 2 naming it and the gate refuses; a leftover export directory of a killed run is removed by `vouch prune` and an export of a running command is not.
- AC-29 (RF-GATE-1): `git branch -M other main` and `git branch -M main other` with hooks installed are refused, loose and packed; the protected branch is unchanged (that `other` is gone after the first is a known limit).
- AC-30 (section 2, "Export"): a `fail` recorded from an export ends the pass for the same content in the work tree until the check is rerun.

## Decided in this spec

- Config is `vouch.toml` at the top directory; `[gate]` holds `branch` and `direct_paths`; the protected branch name is read from `git config vouch.branch`, never from a tip.
- The check command key is `run`; `inputs` are evaluated in order, last match wins; `{file}` is shell-quoted.
- Fingerprint: SHA-256 over tagged fields; `def` has only `run`, `inputs`, `computed`, `findings_exit`; the config file is not an input; the worktree source hashes every matched file's content; a deleted file is absent; gitlinks use mode 160000.
- Both configs are judged as a union of entries; equal definitions collapse; a different protected definition is `<name>@<branch>`; a side without `vouch.toml` is judged by the other, neither: refuse.
- `--config` is for `run` and `plan` only, inside the repo; the gate never uses it.
- One outcome vocabulary: `pass`, `flaky`, `findings`, `fail`, `timeout`, `discarded`, `not_run`, `killed`, `covered`, `cached`, `missing`.
- The record has no environment override; `git config vouch.recordDir` in the common config can move it; hooks ignore `VOUCH_*`.
- Hooks only read the record; gate events are best effort; `pre-commit` records nothing and judges the index only (RF-GATE-3); `vouch run --staged` records the pass for it from an export.
- `covers` records `covered` (with `by`, the coverer's fingerprint) for the covered check under its own fingerprint; coverage is asserted by the user, and a judge verifies `by`.
- Protected and local entries collapse only on equal full fingerprints, equal `manual`, equal `covers`, an equal set of covering checks on both sides and each covering check collapsing too; each entry keeps its own config's keys, a collapsed one takes the local keys; every entry with the name and definition of a protected check also runs under its smaller `timeout` and its `require`.
- `vouch.branch` and `vouch.recordDir` are read only from the common git config, with git's config environment variables cleared; the deny rule covers the common config files, and agents give up writing git config.
- Appends take an exclusive `flock` on `<dir>/lock` and repair a missing final newline; `events --json` is JSON Lines.
- The latest result decides: a later `fail` or `timeout` ends a pass (RF-REC-3, decision 0004); `prune` drops record lines older than `keep_days` (90) under an exclusive lock, never turns a missing entry into a pass, keeps audited lines and stores its cutoff in `prune.json`; appenders hold an exclusive lock too (section 3).
- The audit (`status <ref> --since <base>`) finds what the hooks cannot see; each commit is judged by its parent's config and its own; audited lines make a verified commit permanent; `--against <ref>` serves the recovery and never the gate (section 9, "Audit").
- `computed` of the commit and index sources runs in an export that is a small git repository of its own, not `git worktree`, not `git archive`; its files come from a checkout run in the original with a temporary index, its objects from a separate store, its config only the allow list of section 2, and `GIT_*` is removed (section 2, "Export").
- Every git call of vouch sets the variables and options against grafts and a forged commit-graph (section 3); names resolve in the order of RF-CLI-3 (section 8).
- `vouch run --staged` runs on a snapshot of the index in an export; `pre-commit` no longer compares the work tree with the index.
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
