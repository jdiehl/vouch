# vouch

A check runner and merge gate for repositories worked on by coding agents.

vouch runs a repository's checks, as configured in its `vouch.toml`, and remembers each check's pass by a fingerprint of its inputs. A check runs again only when its inputs changed, across commits, reverts and worktrees. Its git hooks let the protected branch (`main`) move only forward and only to commits whose checks passed.

Format and rules: `docs/specs/vouch.md`. Why: `docs/brief.md`.

## Install

From GitHub (https://github.com/jdiehl/vouch), with a Rust toolchain and git 2.44 or later installed (an older git ignores `GIT_NO_LAZY_FETCH`, so a partial clone would fetch missing objects while vouch reads it; `vouch doctor` reports an older git):

```sh
cargo install --locked --git https://github.com/jdiehl/vouch
```

This builds the current `main`. Once a release exists, pin it with `--tag v<version>` (for example `--tag v0.2.0`). To build from a clone instead: `git clone https://github.com/jdiehl/vouch`, then `cargo install --locked --path .` inside it.

Or, if the releases page of this repository lists a release, download its archive and `SHA256SUMS`. Archives exist for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`; there is no Windows build. The Linux archives are built on Ubuntu 22.04 and need glibc 2.35 or newer.

```sh
grep "vouch-<tag>-<target>.tar.gz" SHA256SUMS | shasum -a 256 -c   # archive and SHA256SUMS in one folder; sha256sum -c where shasum is missing
tar -xzf vouch-<tag>-<target>.tar.gz
cp vouch-<tag>-<target>/vouch ~/.local/bin/    # any folder on the PATH
vouch hooks install                            # again, in every repository with the gate
```

The macOS builds are not signed: a binary downloaded with a browser may be quarantined, and `xattr -d com.apple.quarantine vouch` removes the mark (files fetched with `curl` carry none).

To update, run the same `cargo install` command again (from a clone, `git pull` first); cargo reinstalls when the source changed, and `--force` makes it rebuild when it reports the package as already installed. If you installed with `--tag v0.2.0`, name the newer tag. With an archive, replace the binary. Then run `vouch hooks install` in each repository that uses the gate.

One `vouch` binary is used by every repository that has a `vouch.toml`; `cargo install` puts it into `~/.cargo/bin`. `vouch hooks install` pins the absolute path of the binary that runs it into the hooks, and a hook whose pinned binary is missing refuses. If the binary moves, or you installed the hooks with a build from `target/`, rerun `vouch hooks install` with the installed binary.

### Releasing

A release is built by `.github/workflows/release.yml` when a tag `v*` is pushed. To release: raise `version` in `Cargo.toml` and the matching entry in `Cargo.lock`, commit, tag `v<version>` (for example `v0.2.0`; a suffix such as `v0.2.0-rc.1` makes a pre-release) and push the tag. The workflow fails when the tag differs from `v` plus the `Cargo.toml` version or when `Cargo.lock` is out of date, tests and builds the four targets, and publishes the archives with `SHA256SUMS` only if all of them succeeded. A rerun replaces a leftover draft and never touches a published release.

## Quick start

A small `vouch.toml`:

```toml
[global]
inputs = ["Cargo.toml", "Cargo.lock"]   # a change here reruns every check

[versions]
rustc = "rustc -V"                      # a new toolchain invalidates earlier passes

[gate]
branch = "main"
direct_paths = ["docs/**", "README.md"] # may be committed directly on main if all checks still pass

[check.fmt]
run = "cargo fmt --check"
inputs = ["src/**", "tests/**"]

[check.test]
run = "cargo test -q"
inputs = ["src/**", "tests/**"]
```

`--dir <path>` (any directory inside the repository) is always the last argument. Output of these commands on a clone of this repository with the config above, committed:

```
$ vouch run --dir .
vouch: run r-20261208T050020420-d5e896: 2 selected, 0 cached
pass      fmt  0.2s
pass      test 63.9s
vouch: pass: 2 pass (64.1s)
$ vouch run --dir .
vouch: pass: nothing to run, 2 cached (0.1s)
$ vouch status --dir .
vouch status: pass: 2 entries passed at 39c1ef4
$ vouch plan --dir .
vouch plan: 2 cached
cached   fmt  passed 2026-12-08T05:00:20.776Z
cached   test passed 2026-12-08T05:01:24.380Z
$ vouch which src/main.rs --dir .
src/main.rs: run fmt (src/**)
src/main.rs: run test (src/**)
```

- `vouch run` runs the checks that have no pass for their current fingerprint, and records the passes.
- `vouch status` says whether a commit (default `HEAD`) passed, `vouch plan` what a run would run and why, `vouch which <file>` which checks a file selects.
- `vouch hooks install --dir .` installs the gate; `vouch hooks status` and `vouch doctor` report what is wrong with the setup. The first merge after `hooks install` needs one full `vouch run`.
- The latest result decides: a check that fails or times out after a pass on the same inputs is no longer passed (`status` says `failed after its last pass`, the gate refuses, `run` runs it again), until a newer pass restores it. Rerunning a flaky check until it passes restores the pass too.
- `vouch --help` and `vouch <command> --help` list every command and option.

`vouch run` writes the record, so an agent whose sandbox denies writes to it (see the deny rules below) must run it outside the sandbox: a record write failure exits 2. In Claude Code, allow `Bash(vouch run --dir *)` as a permission rule and let it run outside the sandbox; `--dir` is always the last argument, so the rule allows no other trailing option. `status`, `plan`, `which` and the hooks only read the record and work inside the sandbox.

## Adopting vouch in a repository with a bash gate

Adoption happens in the adopting repository, not in this one; `fixtures/example/` is a trimmed copy of the first adopting repository's checks used as proof. `<repo>` is the checkout.

1. Install: `cargo install --path .` in this repository.
2. Generate the config to a temporary file: `python3 fixtures/example/gen.py <repo> /tmp/claude/vouch/repo.toml`. `gen.py` holds the example's hand-written table of which path selects which checks; a difference found in step 3 is fixed by editing that table in `gen.py` and rerunning it, not by editing the output.
3. Compare it with the bash runner on a clean clone of the repository outside this repository (`shadow.py` refuses a dirty clone): `python3 fixtures/example/shadow.py <clean clone> <vouch binary> --fixture /tmp/claude/vouch/repo.toml`. Every difference is listed; a check that only bash selects is a wrong pass and must be fixed before going on.
4. Add to `/tmp/claude/vouch/repo.toml` a `[versions]` section, for example `go = "go version"` and `node = "node --version"`, so a toolchain update reruns the checks.
5. Put the checked config into the repository: copy it to `<repo>/vouch.toml`, commit it on a branch and run `vouch run --dir <repo>` there (outside the sandbox). Then fast-forward `main`, or commit on `main` before the hooks exist and run `vouch run` once. Without a `vouch.toml` at the tip of `main`, `pre-commit` refuses and `vouch doctor` reports a problem.
6. `vouch hooks install --dir <repo>`, outside the sandbox.
7. Add the deny rules for agents, as sandbox write denies and as `Edit` deny rules (spec section 9, "Record trust"). In the main checkout the common dir is `.git`. No write to:
   - `<git-common-dir>/vouch`, `<git-common-dir>/hooks`, `<git-common-dir>/config` and `<git-common-dir>/config.worktree`;
   - `<git-common-dir>/worktrees/*/config.worktree`;
   - the directory that `git config vouch.recordDir` names, if it is set (it moves the record).
8. `vouch doctor --dir <repo>` must print no problem.

Agents then cannot write the common git config (no `git push -u`, `git branch -u`); a human or the orchestrator does that.

## Coming with 0.2.0

Specified in `docs/specs/vouch.md`; not built yet.

- `vouch status main --since origin/main` audits the commits that landed: ancestor, no merge commit, every commit passed. It finds what the hooks cannot see, such as `git branch -C <other> main`. Run it after every landing and before a push. A repository that adopts vouch uses the adoption commit as the first base, because older commits have no passes. An unpassed commit gets a recovery message: check it out detached in a worktree, run `vouch run --against <commit>^`, repeat the audit.
- `vouch status <commit> --against <commit>^` lists every check a landed commit lacks, as the audit judges it. The audit prints the commit its base resolved to: compare it with the one you expect, because a local ref can be moved. If a landing changes a check, land one commit at a time: the audit judges each commit by its parent's config, the gate by the old tip's, so a correct landing of several can be red.
- `status` and `run` print `vouch: warning: gate off: <reason>` when the hooks are missing or replaced. After upgrading vouch, run `vouch hooks install` again: `hooks status` reports a hook written by an older version (the gate stays on).
- `vouch run --staged` runs the checks on a snapshot of the index, so docs can be committed directly on `main` while other files are changed or untracked. The snapshot holds no ignored files (`node_modules`, build output): checks that need them fail or start cold. `git commit -a` and `git commit <path>` need the files staged first. A check whose `[env]` declares a `GIT_` name cannot run with `--staged`.
- `computed` commands run in a small git repository of their own in `status` and the gate, so `git ls-files` works there as in `run`. A command that prints different paths there than in the work tree gives a missing pass, or, if a pass for exactly that smaller set exists, a wrong pass: it is the same kind of error as an incomplete `inputs` list, so do not depend on HEAD, refs or ignored files.

## Known limits

- A check command of an editable `vouch.toml` runs outside the sandbox and can write the record; vouch does not defend against a malicious config.
- `git -c core.hooksPath=...` and its environment forms (`GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>`) bypass the hooks.
- Agents must not be able to write the common git config or the hooks: the deny rules above are the only protection. Parent paths of the record directory are not checked.
- A `reference-transaction` hook of any kind slows `git fetch` of many refs (measured when the gate was written: about 40 s instead of 2.4 s for 2,000 refs; commit 9772576).
- `events.jsonl` is never pruned; `vouch prune` only touches run logs and record lines.
- A run killed with SIGKILL leaves its run folder "in progress".
- `git branch -C <other> <protected>` moves the protected branch without a hook call (git 2.54.0); the gate cannot refuse it and the audit (0.2.0) finds it afterwards.
- `git branch -M other <protected>` is refused and the protected branch stays, but `other` is gone.
- A forged loose object file is not detected; a forged `info/grafts` or `commit-graph` file is ignored by vouch, and a forged `shallow` file hides no commit behind a pass.
- A protected ref that is a dangling symbolic ref is an error, not a repair.
- In a push into a bare repository, `computed` commands run on the server in an export of the pushed commit.
- After a refused commit or `update-ref`, a `pull --autostash`, or a `pull --rebase` that refuses mid-rebase, the gate prints no undo advice.
- `plan --branch` counts every check with `computed` inputs as touched.

## License

MIT, see `LICENSE`.
