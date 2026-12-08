#!/usr/bin/env python3
"""Shadow comparison of the example's bash runner with vouch.

  python3 fixtures/example/shadow.py <clone> <vouch binary> [--limit N] [--fixture <vouch.toml>] [-v]

<clone> is a throwaway clone of the example (knowledge-fabric), clean and
outside the vouch repository: the script refuses the example/ of the vouch
checkout. It never changes <clone>: it works in a temporary clone of it that is
removed at exit. --fixture compares another config than
fixtures/example/vouch.toml (a mutated copy, to see the comparison fail).
Standard library only; no check of the example is run.

Per-path comparison. For each of the last N commits (default 100, merges left
out), on the commit's own tree, the steps each side chooses are compared for
each path, and one line is printed per path that differs:

  <diff>\t<path>\tonly bash: <steps>\tonly vouch: <steps>

The paths of a commit are the files it changes and every tracked file of its
tree. The synthetic diffs share one comparison on the last commit (label
`tree`) of the tracked files, the first column of paths.tsv (so this script
covers at least what the snapshot test does) and the synthetic paths; each
synthetic diff then adds a union line. A line `<diff> (union of the changed
files)` compares the union of the changed paths as an extra view; it hides
omissions, so it never replaces the per-path lines.
- bash: `scripts/check --steps-for <path>...` of the commit (one line per
  path), plus `arch` when `go-test` is chosen (go-test covers it in vouch.toml).
- vouch: `vouch which --json <path>...` (one entry per path); a path of
  `[global] inputs` stands for every non-manual check; plus each check whose
  `computed` command, run in the tree, names the path. `scripts-guard` (no
  counterpart in bash) and the manual `e2e-extended` are left out.

Branch scenarios, one per kind of change (committed, uncommitted edit,
deletion, untracked file), each on its own branch off the last commit with the
fixture committed on its base (so it is no change) and a file whose
non-computed steps (those of checks without `computed`) differ from those of an
empty change; the script prints them for bash and vouch. Compared: the steps of bash `scripts/check --plan` (the
base is recorded as passed in the clone's own log, so the plan holds the steps
of the changes) and the checks of `vouch plan --branch`.

Classes of a difference:
- only bash: a wrong pass (vouch would run less). Exit 1.
- only vouch, per path: unexplained. Exit 1.
- only vouch, branch scenario: explained when every such check has `computed`
  inputs; `plan --branch` counts those as touched by any change (spec: plan),
  where the per-path comparison above evaluates them.
- a commit or the synthetic set that cannot be compared (no scripts/check at
  it) is counted as skipped. Exit 1.

Bash runs on each commit's own scripts/check; vouch always on the fixture of
the example's latest path table, so a commit before a change of the table can
differ because of that alone: the script reports it as it is.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURE = os.path.join(HERE, "vouch.toml")
GIT = ["git", "-c", "user.name=shadow", "-c", "user.email=shadow@example.com", "-c", "commit.gpgsign=false"]

SYNTHETIC = {
    "go + web": ["internal/server/server.go", "web/src/new.ts"],
    "go + docs + script": ["cmd/kf/main.go", "docs/a.md", "scripts/check-docs"],
    "web + test script + hook": ["web/src/x.css", "scripts/test-gate", ".githooks/pre-push"],
    "migration + openapi + seed": [
        "internal/store/migrations/20270101000000_x.sql",
        "api/openapi.json",
        "fixtures/seed/a.zip",
    ],
    "deploy + skills + licence": ["deploy/Dockerfile", "skills/a/SKILL.md", "LICENSE"],
    "config files": ["go.mod", "web/package.json", "Makefile"],
    "runner": ["scripts/check", "README.md"],
    "helper script + ruleguard": ["scripts/_new.sh", "scripts/ruleguard/rules.go"],
    "mcp + testdata + ci": [
        "internal/mcpserver/tools.go",
        "internal/foo/testdata/deep/y.txt",
        ".gitlab-ci.yml",
    ],
    "version + claude": ["internal/version/VERSION", ".claude/hooks/a.sh", ".claude/commands/x.md"],
}


def run(args, cwd, **kw):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True, **kw)


def git(work, *args):
    r = run(GIT + list(args), work)
    if r.returncode != 0:
        sys.exit("git %s: %s" % (" ".join(args), r.stderr))
    return r.stdout


def chunks(items, n):
    for i in range(0, len(items), n):
        yield items[i : i + n]


def normal(steps):
    steps = set(steps)
    steps.discard("e2e-extended")
    steps.discard("scripts-guard")
    if "go-test" in steps:
        steps.add("arch")
    return steps


def bash_steps(work, paths):
    """path -> steps of `--steps-for`, or None if the commit has no runner."""
    exe = os.path.join(work, "scripts", "check")
    if not os.path.exists(exe):
        return None
    out = {}
    for c in chunks(paths, 40):
        r = run([exe, "--steps-for"] + c, work)
        if r.returncode != 0:
            return None
        for line in r.stdout.splitlines():
            p, _, steps = line.partition("\t")
            out[p] = normal(steps.split())
    return out


def which_chunk(vouch, work, paths, res):
    r = run([vouch, "which", "--json"] + paths + ["--dir", work], work)
    v = json.loads(r.stdout)
    if "omitted" in v or len(v["paths"]) != len(paths):
        if len(paths) == 1:
            sys.exit("which cut a single path short: " + r.stdout)
        h = len(paths) // 2
        which_chunk(vouch, work, paths[:h], res)
        which_chunk(vouch, work, paths[h:], res)
        return
    res.extend(v["paths"])


def config_checks(work):
    """name -> {"manual": True, "computed": <command>} of the fixture, read
    with a small parser of the shapes gen.py writes (the standard library has
    no TOML reader before Python 3.11)."""
    checks = {}
    cur = None
    with open(os.path.join(work, "vouch.toml")) as fh:
        text = fh.read()
    for m in re.finditer(
        r"^\[check\.([^\]]+)\]$|^manual = true$|^computed = '''\n(.*?)\n'''$",
        text,
        re.M | re.S,
    ):
        if m.group(1):
            cur = checks.setdefault(m.group(1), {})
        elif m.group(2) is not None:
            cur["computed"] = m.group(2)
        else:
            cur["manual"] = True
    return checks


def computed_names(work, checks):
    res = {}
    for name, c in checks.items():
        if "computed" in c:
            r = run(["sh", "-c", c["computed"]], work)
            if r.returncode != 0:
                sys.exit("computed of %s failed: %s" % (name, r.stderr))
            res[name] = set(r.stdout.split())
    return res


def vouch_steps(vouch, work, paths, checks, computed):
    """path -> steps."""
    every = {n for n, c in checks.items() if n != "scripts-guard" and not c.get("manual")}
    entries = []
    for c in chunks(paths, 8):
        which_chunk(vouch, work, c, entries)
    out = {}
    for e in entries:
        if e["global"] is not None:
            s = set(every)
        else:
            s = {r["check"] for r in e["run"]}
        for name, named in computed.items():
            if e["path"] in named:
                s.add(name)
        out[e["path"]] = normal(s)
    return out


def tracked(work):
    return [p for p in git(work, "ls-files").split("\n") if p]


class Tally:
    def __init__(self):
        self.diffs = self.skipped = self.lines = self.wrong = self.unexplained = 0

    def report(self, label, subject, only_b, only_v, explained=False):
        if not only_b and not only_v:
            return
        self.lines += 1
        if only_b:
            self.wrong += 1
        elif not explained:
            self.unexplained += 1
        print(
            "%s\t%s\tonly bash: %s\tonly vouch: %s%s"
            % (label, subject, " ".join(sorted(only_b)), " ".join(sorted(only_v)), "\t(explained)" if explained and only_v and not only_b else "")
        )


def snapshot_paths():
    """The first column of paths.tsv: the paths the snapshot test holds the
    config to, so that this script covers at least those."""
    out = []
    with open(os.path.join(HERE, "paths.tsv")) as fh:
        for line in fh:
            if line.strip() and not line.startswith("#"):
                out.append(line.split("\t")[0])
    return out


def steps_maps(vouch, work, paths):
    """(bash, vouch) path -> steps, or None if bash cannot run on the tree."""
    checks = config_checks(work)
    b = bash_steps(work, paths)
    if b is None:
        return None
    return b, vouch_steps(vouch, work, paths, checks, computed_names(work, checks))


def report_union(tally, label, changed, b, v):
    ub = set().union(*(b[p] for p in changed))
    uv = set().union(*(v[p] for p in changed))
    tally.report(label + " (union of the changed files)", " ".join(changed[:6]), ub - uv, uv - ub)


def compare_commit(vouch, work, label, changed, tally):
    all_paths = sorted(set(tracked(work)) | set(changed))
    m = steps_maps(vouch, work, all_paths)
    if m is None:
        return False
    b, v = m
    for p in all_paths:
        tally.report(label, p, b[p] - v[p], v[p] - b[p])
    report_union(tally, label, changed, b, v)
    return True


def compare_synthetic(vouch, work, tally):
    """The tracked files, the paths of the snapshot and the synthetic paths,
    once; then each synthetic diff as a union line."""
    paths = set(tracked(work)) | set(snapshot_paths())
    for files in SYNTHETIC.values():
        paths |= set(files)
    paths = sorted(paths)
    m = steps_maps(vouch, work, paths)
    if m is None:
        return False
    b, v = m
    for p in paths:
        tally.report("tree", p, b[p] - v[p], v[p] - b[p])
    for label, files in SYNTHETIC.items():
        report_union(tally, label, files, b, v)
    return True


def pick(paths, pattern, avoid=()):
    for p in sorted(paths):
        if re.search(pattern, p) and p not in avoid:
            return p
    sys.exit("shadow: no tracked file matches " + pattern)


def append_line(work, path):
    text = "# shadow\n" if path.startswith("scripts/") else "\n// shadow\n" if re.search(r"\.(go|tsx?)$", path) else "\nshadow\n"
    with open(os.path.join(work, path), "a") as fh:
        fh.write(text)


def branch_scenarios(vouch, work, start, tally):
    """One branch off the last commit per kind of change, each with a file
    whose non-computed steps differ from those of an empty change."""
    checks = config_checks(work)
    git(work, "checkout", "-q", "--detach", start)
    git(work, "checkout", "-q", "-B", "main")
    shutil.copy(FIXTURE if FIXTURE_OVERRIDE is None else FIXTURE_OVERRIDE, os.path.join(work, "vouch.toml"))
    with open(os.path.join(work, ".git", "info", "exclude"), "a") as fh:
        fh.write(".kf/\n")
    git(work, "add", "vouch.toml")
    git(work, "commit", "-q", "-m", "fixture")
    tree = git(work, "rev-parse", "HEAD^{tree}").strip()
    os.makedirs(os.path.join(work, ".kf"), exist_ok=True)
    with open(os.path.join(work, ".kf", "kf-checks.log"), "w") as fh:
        fh.write("2026-01-01T00:00:00Z\t%s\tmain\tpass\t0\tnone all\tdocs:pass:0\n" % tree)

    files = tracked(work)
    go_src = pick(files, r"^internal/[^/]+/[^/]+\.go$", [f for f in files if f.endswith("_test.go")])
    web = pick(files, r"^web/src/.*\.tsx?$")
    sql = pick(files, r"^internal/store/migrations/.*\.sql$")
    new = "web/src/shadow-new.tsx"

    def committed():
        append_line(work, go_src)
        git(work, "add", "-A")
        git(work, "commit", "-q", "-m", "change")
        return go_src

    def uncommitted():
        append_line(work, web)
        return web

    def deleted():
        os.remove(os.path.join(work, sql))
        return sql

    def untracked():
        with open(os.path.join(work, new), "w") as fh:
            fh.write("export {}\n")
        return new

    def non_computed(steps):
        return {n for n in steps if "computed" not in checks.get(n, {})}

    for kind, apply in (("committed", committed), ("uncommitted", uncommitted), ("deleted", deleted), ("untracked", untracked)):
        git(work, "checkout", "-q", "main")
        git(work, "checkout", "-q", "-B", "feat-" + kind)
        path = apply()
        r = run([os.path.join(work, "scripts", "check"), "--plan"], work)
        m = re.search(r"^check: tree .* runs (.*?)(?:; skips.*)?$", r.stdout, re.M)
        if r.returncode != 0 or not m or "passed: the steps its changes need" not in r.stdout:
            sys.exit("shadow: bash --plan unusable (%d): %s%s" % (r.returncode, r.stdout, r.stderr))
        b = normal([] if m.group(1) == "nothing" else m.group(1).split())
        r = run([vouch, "plan", "--branch", "--base", "main", "--json", "--dir", work], work)
        v = json.loads(r.stdout)
        if "error" in v:
            sys.exit("shadow: vouch plan failed: " + r.stdout)
        v = normal({c["check"] for c in v["checks"] if c["action"] != "manual"})
        if not non_computed(b):
            sys.exit("shadow: the %s scenario has no non-computed bash step" % kind)
        print("# branch %s (%s): non-computed steps, bash: %s; vouch: %s" % (kind, path, " ".join(sorted(non_computed(b))), " ".join(sorted(non_computed(v)))))
        only_b, only_v = b - v, v - b
        explained = all("computed" in checks.get(n, {}) or n == "arch" for n in only_v)
        tally.diffs += 1
        tally.report("branch " + kind, path, only_b, only_v, explained)
        git(work, "reset", "-q", "--hard")
        git(work, "clean", "-fdq")


FIXTURE_OVERRIDE = None


def main(argv):
    global FIXTURE_OVERRIDE
    args = argv[1:]
    verbose = "-v" in args
    args = [a for a in args if a != "-v"]
    limit = 100
    if "--limit" in args:
        i = args.index("--limit")
        limit = int(args[i + 1])
        del args[i : i + 2]
    if "--fixture" in args:
        i = args.index("--fixture")
        FIXTURE_OVERRIDE = os.path.abspath(args[i + 1])
        del args[i : i + 2]
    if len(args) != 2 or args[0].startswith("-"):
        sys.exit(__doc__)
    clone, vouch = os.path.realpath(args[0]), os.path.abspath(args[1])
    if not os.path.isdir(os.path.join(clone, ".git")):
        sys.exit("not a clone: " + clone)
    common = run(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], HERE).stdout.strip()
    repo = os.path.realpath(os.path.dirname(common))
    if clone == repo or clone.startswith(repo + os.sep):
        sys.exit("shadow: %s lies inside the vouch repository; use a clone elsewhere" % clone)
    if run(["git", "status", "--porcelain"], clone).stdout.strip():
        sys.exit("shadow: %s has uncommitted changes" % clone)

    work = tempfile.mkdtemp(prefix="vouch-shadow.")
    tally = Tally()
    try:
        r = run(["git", "clone", "-q", "--no-hardlinks", clone, work], work)
        if r.returncode != 0:
            sys.exit(r.stderr)
        start = git(work, "rev-parse", "HEAD").strip()
        shutil.copy(FIXTURE if FIXTURE_OVERRIDE is None else FIXTURE_OVERRIDE, os.path.join(work, "vouch.toml"))
        commits = git(work, "rev-list", "--no-merges", "-n", str(limit), start).split()
        diffs = []
        for c in commits:
            files = git(work, "diff-tree", "-r", "--no-renames", "--root", "--name-only", "--no-commit-id", c).split("\n")
            files = [f for f in files if f]
            if files:
                diffs.append((c, c[:9], files, True))
        for commit, label, files, real in diffs:
            git(work, "checkout", "-q", "--detach", commit)
            tally.diffs += 1
            if not compare_commit(vouch, work, label, files, tally):
                print("%s\tno scripts/check at this commit: not compared" % label)
                tally.diffs -= 1
                tally.skipped += 1
        git(work, "checkout", "-q", "--detach", start)
        tally.diffs += 1
        if not compare_synthetic(vouch, work, tally):
            print("synthetic diffs\tno scripts/check at the last commit: not compared")
            tally.diffs -= 1
            tally.skipped += 1
        branch_scenarios(vouch, work, start, tally)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(
        "%d diffs compared (%d real commits skipped), %d difference lines (%d only-bash wrong passes, %d unexplained only-vouch)"
        % (tally.diffs, tally.skipped, tally.lines, tally.wrong, tally.unexplained)
    )
    sys.exit(1 if tally.wrong or tally.unexplained or tally.skipped else 0)


main(sys.argv)
