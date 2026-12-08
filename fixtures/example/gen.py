#!/usr/bin/env python3
"""Writes the example's vouch.toml (and its path snapshot) from its bash runner.

  python3 fixtures/example/gen.py <checkout> fixtures/example/vouch.toml
  python3 fixtures/example/gen.py --snapshot <checkout> fixtures/example/paths.tsv fixtures/example/names.tsv

<checkout> is a checkout of the example (knowledge-fabric): the script reads
its scripts/test-* (which one carries "# path table: own paths only"), and for
the snapshot runs its `scripts/check --steps-for`. Standard library only. Run it
again when the path table (steps_for) or a script test of the example changes;
the guard check of the config fails when a test script was added or its marker
changed without it.
"""
import json
import os
import re
import subprocess
import sys

MARKER = "# path table: own paths only"


def q(s):
    return json.dumps(s)


def arr(items):
    return "[\n" + "".join("  %s,\n" % q(i) for i in items) + "]"


# ---- the steps -------------------------------------------------------------
def script_tests(ex):
    """The scripts/test-* files and the subset that read their own paths only."""
    tests = sorted(
        f
        for f in os.listdir(os.path.join(ex, "scripts"))
        if f.startswith("test-") and os.path.isfile(os.path.join(ex, "scripts", f))
    )
    own_only = set()
    for t in tests:
        with open(os.path.join(ex, "scripts", t)) as fh:
            if MARKER in [l.rstrip("\n") for l in fh]:
                own_only.add(t)
    return tests, own_only


SIX = [
    "internal/architecture/docs_test.go",
    "internal/architecture/requirements_test.go",
    "internal/server/answers_test.go",
    "internal/server/paging_test.go",
    "internal/server/access_contract_test.go",
    "internal/server/contract_test.go",
]

REST = [
    "openapi", "go-lint", "migrations", "tidy", "arch", "go-test", "sized-tests",
    "client", "suppressions", "biome", "tsc", "vitest", "knip", "e2e",
]

PROGRAM = {
    "docs": ["scripts/check-docs"],
    "suppressions": ["scripts/check-suppressions"],
    "migrations": ["scripts/check-migrations"],
    "sized-tests": ["scripts/check-performance", "scripts/_sized-go-test"],
    "e2e": ["scripts/_e2e"],
    "e2e-extended": ["scripts/_e2e"],
}

# The bash `*` of a `case` pattern crosses `/` and may be empty; a vouch `*`
# is one path segment and `**/` stands for any number of folders, none
# included. `internal/*/testdata/*` therefore needs one folder before
# testdata/ (`internal/*/**/testdata/**`), `cmd/*/*.go` one folder between cmd/
# and the file (`cmd/*/**/*.go`), `scripts/_*.sh` also reaches a file in a
# folder whose name starts with `_` (`scripts/_*/**/*.sh`).
UNDERSCORE_DIRS = "scripts/_*/**/*.sh"


def build_classes(tests, own_only):
    """The path table in the order of the bash `case` (first match wins)."""
    wide = {"docs"} | {t for t in tests if t not in own_only} | set(REST)
    # bash: go="docs openapi go-lint migrations tidy go-test sized-tests client e2e";
    # arch is dropped there when go-test runs; here go-test covers it, so arch
    # reads the same paths as go-test.
    go = {"docs", "openapi", "go-lint", "migrations", "tidy", "go-test", "sized-tests",
          "client", "e2e", "arch", "e2e-extended"}
    web = {"docs", "arch", "client", "suppressions", "biome", "tsc", "vitest", "knip",
           "e2e", "e2e-extended"}
    wide = wide | {"e2e-extended"}
    all_tests = set(tests)
    classes = [
        (["api/openapi.json", "internal/*/**/testdata/**"], go | web),
        (["scripts/ruleguard/**"], {"docs", "arch", "test-go-checks", "go-lint"}),
        (SIX, go | {"test-report-branch"}),
        (["internal/mcpserver/**/*_test.go"], go),
        (["internal/mcpserver/**/*.go"], go | {"test-call-mcp"}),
        (["cmd/*/**/*.go", "internal/*/**/*.go"], go),
        (["**/*.go"], wide),
        (["LICENSE"], {"docs", "arch", "test-build-zip"}),
        (["docs/**/*.md"], {"docs", "arch"}),
        (
            [
                "web/src/**/*.ts", "web/src/**/*.tsx", "web/src/**/*.css",
                "web/e2e/**/*.ts", "web/index.html",
            ],
            web,
        ),
        (
            [
                "internal/store/migrations/**/*.sql", "internal/ui/dist/.gitkeep",
                "fixtures/seed/**/*.zip", "fixtures/seed/**/*.json",
            ],
            go,
        ),
        (["internal/version/VERSION"], wide | {"test-version"}),
        ([".gitlab-ci.yml"], wide | {"test-release"}),
        (["deploy/**/*.md"], {"docs", "arch"}),
        (["deploy/Dockerfile"], go | {"test-build-image", "test-build-zip"}),
        (["deploy/**"], go | {"test-build-zip"}),
        (["scripts/_seed.sh"], {"docs", "arch", "e2e", "e2e-extended"}),
        (["scripts/_*.sh", UNDERSCORE_DIRS], {"docs", "arch"} | all_tests),
        (["scripts/**"], {"docs", "arch"}),
        ([".githooks/**"], {"docs", "arch", "test-gate"}),
        ([".claude/hooks/**", ".claude/settings.json"], {"docs", "arch", "test-hooks"}),
        ([".claude/**"], {"docs", "arch"}),
        (["skills/**"], {"docs", "arch", "test-build-zip"}),
        (["*.md"], {"docs", "arch"}),
    ]
    return wide, classes


def inputs_for(name, tests, wide, classes, ex):
    items = []
    have = False
    if name in wide:
        items.append("**")
        have = True
    # last match wins: the classes lowest priority first, each one that does
    # not read the path takes it back
    for pats, members in reversed(classes):
        if name in members:
            items += pats
            have = True
        elif have:
            items += ["!" + p for p in pats]
    # the script a step runs, a script test and the script it tests (the
    # `users` lookup of the other script tests is `computed`); these go last so
    # that no negation above takes them back
    extra = list(PROGRAM.get(name, []))
    if name.startswith("test-"):
        extra.append("scripts/" + name)
        tool = "scripts/" + name[len("test-"):]
        if os.path.isfile(os.path.join(ex, tool)):
            extra.append(tool)
    if name == "test-gate":
        extra.append("scripts/test-*")
    return items + extra


# What `users` greps for: the scripts and hooks a script test names. A grep
# that finds nothing (exit 1) is fine, one that fails (exit 2) fails the check.
COMPUTED = r'''set -e
f=@F@
found="$({
  grep -oE "(scripts|\.githooks)/[A-Za-z0-9_-]+(\.[A-Za-z0-9]+)?" "$f" || [ $? -le 1 ] || exit 1
  grep -oE "(scripts|\.githooks)/[A-Za-z0-9_-]+" "$f" || [ $? -le 1 ] || exit 1
})"
printf '%s\n' "$found" | sort -u | while read -r p; do
  if [ -f "$p" ]; then echo "$p"; fi
done'''

# A new scripts/test-* must not go unrun: every one needs its [check.test-*],
# which reads all paths unless the script holds the marker line, and every
# [check.test-*] needs its script.
GUARD = r'''set -e
bad=0
for f in scripts/test-*; do
  [ -f "$f" ] || continue
  n="${f#scripts/}"
  if [ ! -x "$f" ]; then
    echo "$f is not executable: chmod +x it" >&2
    bad=1
  fi
  sec="$(awk -v n="$n" '$0 == "[check." n "]" { on = 1; next } /^\[/ { on = 0 } on' vouch.toml)"
  if [ -z "$sec" ]; then
    echo "$f has no [check.$n] in vouch.toml: regenerate it (fixtures/example/gen.py)" >&2
    bad=1
    continue
  fi
  if grep -qxF '@MARKER@' "$f"; then want=own; else want=wide; fi
  if printf '%s\n' "$sec" | grep -qxF '  "**",'; then have=wide; else have=own; fi
  if [ "$want" != "$have" ]; then
    echo "$f reads $want paths but [check.$n] reads $have: regenerate vouch.toml (fixtures/example/gen.py)" >&2
    bad=1
  fi
done
for n in $(sed -n 's/^\[check\.\(test-[^]]*\)\]$/\1/p' vouch.toml); do
  if [ ! -f "scripts/$n" ]; then
    echo "vouch.toml has [check.$n] but scripts/$n does not exist: regenerate it (fixtures/example/gen.py)" >&2
    bad=1
  fi
done
exit "$bad"'''

WEB = "bash -c '. scripts/_env.sh && ensure_web_deps'"

# Nothing of an older run may pass for this one's: its findings and its
# screenshots go (the helper of web/e2e/support.ts creates the folders it writes to).
E2E_EXTENDED = r"""bash -c '
set -e
. scripts/_env.sh
kept="$(tree_dir)"
rm -f "$kept/e2e-findings.txt"
if [ -d "$kept/shots" ]; then find "$kept/shots" -mindepth 1 -delete; fi
ensure_web_deps
exec scripts/_e2e --extended
'"""

RUN = {
    "docs": "scripts/check-docs",
    "openapi": '''set -e
tmp="$(mktemp -d "${TMPDIR:-/tmp}/vouch-check.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
go run ./cmd/kf openapi --out "$tmp/openapi.json"
diff -u api/openapi.json "$tmp/openapi.json" || { echo "api/openapi.json is stale: run go run ./cmd/kf openapi --out api/openapi.json" >&2; exit 1; }''',
    "go-lint": '''set -e
go tool golangci-lint run --allow-parallel-runners ./...
go tool golangci-lint run --allow-parallel-runners --tests=false --default=none --enable=unused ./...''',
    "migrations": "scripts/check-migrations main",
    "tidy": "go mod tidy -diff",
    "arch": "go test -race ./internal/architecture/",
    "go-test": "go test -race ./...",
    "sized-tests": "scripts/check-performance --names",
    "client": "set -e\n" + WEB + '''
tmp="$(mktemp -d "${TMPDIR:-/tmp}/vouch-check.XXXXXX")"
trap 'rm -rf "$tmp" web/src/api/.generated.check.ts' EXIT
(cd web && KF_ORVAL_TARGET="src/api/.generated.check.ts" node_modules/.bin/orval --config orval.config.ts >/dev/null 2>&1)
(cd web && node_modules/.bin/biome check --write --stdin-file-path=src/api/generated.ts) <web/src/api/.generated.check.ts >"$tmp/client.ts"
diff -u web/src/api/generated.ts "$tmp/client.ts" || { echo "web/src/api/generated.ts is stale: run pnpm --dir web run generate" >&2; exit 1; }''',
    "suppressions": "scripts/check-suppressions",
    "biome": "set -e\n" + WEB + "\ncd web\nnode_modules/.bin/biome check .",
    "tsc": "set -e\n" + WEB + "\ncd web\nnode_modules/.bin/tsc --noEmit\nnode_modules/.bin/tsc --noEmit -p tsconfig.e2e.json",
    "vitest": "set -e\n" + WEB + "\ncd web\nnode_modules/.bin/vitest run",
    "knip": "set -e\n" + WEB + "\ncd web\nnode_modules/.bin/knip",
    "e2e": "set -e\n" + WEB + "\nscripts/_e2e",
    "e2e-extended": E2E_EXTENDED,
}

# The bash runner runs the web steps one after the other.
AFTER = {
    "biome": ["suppressions"],
    "suppressions": ["client"],
    "tsc": ["biome"],
    "vitest": ["tsc"],
    "knip": ["vitest"],
    "e2e": ["knip"],
}

# Every check that calls ensure_web_deps (pnpm install when the stamp is old)
# or runs in web/: no two of them at the same time, so that two installers
# never run at once. The other checks share nothing: the script tests work in
# their own temporary folders (scripts/_test-lib.sh), the Go caches are shared
# by design, and e2e and e2e-extended are exclusive.
WEB_TESTS = ["test-web-lint", "test-compare-screens", "test-coverage"]
WEB_CHAIN = ["client", "suppressions", "biome", "tsc", "vitest", "knip", "e2e"]

REQUIRE = '''for d in "${TMPDIR:-/tmp}" "$(go env GOCACHE)"; do
  [ -d "$d" ] || d="$(dirname "$d")"
  kib="$(df -Pk "$d" | awk 'NR==2{print $4}')"
  [ "$kib" -ge 10485760 ] || { echo "go-test needs 10 GiB free on the volume of $d" >&2; exit 1; }
done'''

HEADER = """# The example's checks (scripts/check of knowledge-fabric) as vouch checks.
#
# Generated by fixtures/example/gen.py from an example checkout; do not edit by
# hand. Rerun, from the root of this repository:
#
#   python3 fixtures/example/gen.py <example checkout> fixtures/example/vouch.toml
#
# after a change of the path table (steps_for) or of a scripts/test-* of the
# example. The `scripts-guard` check fails when a script test was added or lost
# its marker line without that.
#
# The path table of `steps_for` is turned into the `inputs` of each check:
# `**` stands for the default class (a path no other class names runs the wide
# steps); each class after it adds or removes its paths, lowest priority first,
# so that the last match wins as the first `case` branch did. The `users`
# lookup (the script tests that name a script) is `computed`. The checks stand
# in the order of the bash runner. `arch` is covered by `go-test` (the bash
# runner skips it when go-test runs) and reads what go-test reads.
# `e2e-extended` is manual and covers `e2e`; its exit 3 is "findings", as in the
# bash runner.
#
# Derived from steps_for and users in example/scripts/check.

[run]
jobs = "auto"

# scripts/check, scripts/_env.sh and every file in a folder of scripts/ run
# every step (the bash class "all"); scripts/ruleguard/ and a `scripts/_*/` folder
# of shell files have their own class.
[global]
inputs = [
  "scripts/check",
  "scripts/_env.sh",
  "scripts/*/**",
  "!scripts/ruleguard/**",
  "!%s",
]
""" % UNDERSCORE_DIRS


def write_config(ex, out):
    tests, own_only = script_tests(ex)
    wide, classes = build_classes(tests, own_only)
    order = ["docs", "scripts-guard"] + tests + REST + ["e2e-extended"]
    lines = [HEADER]
    for name in order:
        lines.append("[check.%s]" % name)
        if name == "scripts-guard":
            run = GUARD.replace("@MARKER@", MARKER)
            lines.append("run = '''\n%s\n'''" % run)
            lines.append("inputs = " + arr(["scripts/test-*", "vouch.toml"]))
            lines.append("")
            continue
        run = RUN.get(name, "scripts/%s -q" % name)
        if "\n" in run or "'" in run:
            lines.append("run = '''\n%s\n'''" % run)
        else:
            lines.append("run = %s" % q(run))
        lines.append("inputs = " + arr(inputs_for(name, tests, wide, classes, ex)))
        if name.startswith("test-"):
            lines.append("computed = '''\n%s\n'''" % COMPUTED.replace("@F@", "scripts/" + name))
        if name == "go-test":
            lines.append('covers = ["arch"]')
        if name == "e2e-extended":
            lines.append('covers = ["e2e"]')
        if name in AFTER:
            lines.append("after = [%s]" % ", ".join(q(c) for c in AFTER[name]))
        if name in WEB_TESTS or name in WEB_CHAIN:
            # `after` orders only and does not wait for a check that is not
            # selected, so each web check also excludes every other one
            others = [c for c in WEB_TESTS + WEB_CHAIN if c != name]
            lines.append("not_with = [%s]" % ", ".join(q(c) for c in others))
        if name == "e2e-extended":
            lines.append("manual = true")
            lines.append("findings_exit = 3")
        if name in ("e2e", "e2e-extended"):
            lines.append("exclusive = true")
        if name in ("go-test", "go-lint"):
            lines.append("weight = 2")
        if name == "go-test":
            lines.append("require = '''\n%s\n'''" % REQUIRE)
        lines.append("")
    with open(out, "w") as fh:
        fh.write("\n".join(lines))


# ---- the snapshot ----------------------------------------------------------
# Paths a change of the example may touch that its tracked files do not show:
# the edges of the path table (a folder more or less, a zero-length `*`).
SYNTHETIC = """
internal/mcpserver/tools.go
internal/mcpserver/tools_test.go
internal/mcpserver/sub/x.go
cmd/kf/other.go
cmd/main.go
cmd/kf/sub/deep.go
main.go
tools/gen.go
web/gen.go
docs/gen.go
scripts/gen.go
internal/a.go
internal/server/answers_test.go
internal/server/paging_test.go
internal/server/access_contract_test.go
internal/server/contract_test.go
internal/testdata/x.json
internal/server/testdata/x.json
internal/architecture/testdata/x.go
internal/foo/testdata/deep/y.txt
internal/a/b/testdata/z.json
internal/testdata/deep/w.json
internal/store/migrations/20270101000000_x.sql
internal/store/other.sql
fixtures/seed/a.zip
fixtures/seed/b.json
fixtures/seed/c.txt
fixtures/other.json
deploy/Dockerfile
deploy/README.md
deploy/compose.yml
deploy/Caddyfile
deploy/example/x.env
skills/a/SKILL.md
skills/x.txt
.claude/settings.json
.claude/hooks/a.sh
.claude/commands/x.md
.githooks/pre-push
.gitlab-ci.yml
.gitignore
.golangci.yml
Makefile
LICENSE
NOTICE.md
docs/a.md
docs/sub/b.md
docs/x.txt
web/README.md
web/package.json
web/pnpm-lock.yaml
web/src/new.ts
web/src/deep/new.tsx
web/src/x.css
web/src/x.json
web/src/x.svg
web/e2e/new.ts
web/e2e/x.json
web/index.html
web/public/x.png
scripts/ruleguard/rules.go
scripts/ruleguard/other.txt
scripts/_env.sh
scripts/check
scripts/_seed.sh
scripts/_e2e
scripts/_sized-go-test
scripts/_new.sh
scripts/_dir/x.sh
scripts/_dir/sub/y.sh
scripts/_dir/z.txt
scripts/new-tool
scripts/sub/x
scripts/test-new
scripts/test-gate
scripts/test-version
scripts/check-docs
scripts/check-suppressions
scripts/check-migrations
scripts/check-performance
scripts/check-file
scripts/compare-screens
scripts/report-branch
scripts/call-mcp
scripts/build-zip
scripts/release
scripts/bench
scripts/coverage
scripts/version
scripts/proto
scripts/README.md
internal/version/VERSION
other/x.txt
vouch.toml
""".split()


def write_names(ex, paths, out):
    """Which script tests name which script or hook of `paths`: the grep of
    `users` in scripts/check, run over the real test scripts. A test's own tool
    and, for test-gate, the hooks and the script tests are left out: the bash
    runner chooses the test for them by a rule of their own (`users` compares
    the name, steps_for names test-gate), which the fixed inputs of the config
    must carry without the help of `computed`."""
    tests = sorted(
        f for f in os.listdir(os.path.join(ex, "scripts")) if f.startswith("test-")
    )
    texts = {}
    for t in tests:
        with open(os.path.join(ex, "scripts", t), errors="replace") as fh:
            texts[t] = fh.read()
    with open(out, "w") as fh:
        fh.write(
            "# test<TAB>paths: the scripts and hooks of paths.tsv that the example's\n"
            "# scripts/test-* name (the grep of `users` in scripts/check).\n"
            "# Written by `gen.py --snapshot`; tests/example_config.rs builds its test scripts from it.\n"
        )
        for t in tests:
            named = [
                p
                for p in paths
                if p.startswith(("scripts/", ".githooks/"))
                and p != "scripts/" + t
                and p != "scripts/" + t[len("test-") :]
                and not (t == "test-gate" and p.startswith((".githooks/", "scripts/test-")))
                and re.search(
                    re.escape(p) + r"([^A-Za-z0-9_-]|$)", texts[t], re.MULTILINE
                )
            ]
            fh.write("%s\t%s\n" % (t, " ".join(named)))


def write_snapshot(ex, out, names_out):
    tracked = subprocess.run(
        ["git", "-C", ex, "ls-files"], capture_output=True, text=True, check=True
    ).stdout.split("\n")
    paths = sorted(set(p for p in tracked if p) | set(SYNTHETIC))
    rows = {}
    for i in range(0, len(paths), 40):
        chunk = paths[i : i + 40]
        r = subprocess.run(
            [os.path.join(ex, "scripts", "check"), "--steps-for"] + chunk,
            cwd=ex, capture_output=True, text=True, check=True,
        )
        for line in r.stdout.splitlines():
            p, _, steps = line.partition("\t")
            rows[p] = set(steps.split())
    with open(out, "w") as fh:
        fh.write(
            "# path<TAB>steps: what `scripts/check --steps-for <path>` of the example chooses,\n"
            "# plus `arch` when go-test is chosen (go-test covers it in vouch.toml).\n"
            "# Written by `gen.py --snapshot`; tests/example_config.rs holds vouch.toml to it.\n"
        )
        for p in paths:
            steps = rows[p]
            if "go-test" in steps:
                steps = steps | {"arch"}
            fh.write("%s\t%s\n" % (p, " ".join(sorted(steps))))
    write_names(ex, paths, names_out)


def main(argv):
    if len(argv) == 5 and argv[1] == "--snapshot":
        write_snapshot(argv[2], argv[3], argv[4])
    elif len(argv) == 3 and not argv[1].startswith("-"):
        write_config(argv[1], argv[2])
    else:
        sys.exit(__doc__)


main(sys.argv)
