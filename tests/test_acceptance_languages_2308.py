"""Acceptance test for Issue 2308 (slice a): scripts/acceptance-check.sh runs a declared Go test and a
declared Vitest or Jest test, with the runner chosen from the project's own files (go.mod,
package.json), judges each on its runner's structured result for the declared file alone, and says
plainly when it cannot run a declared test rather than passing it.

Each case builds a scratch repository as tests/test_acceptance_check.py does, with a stand-in Go or
Node project beside its base. No network. The worker sandbox and makibad's local run have no Go and
no npm registry, so the cases put stand-in tools first on PATH: a `go` that answers the checker's
calls (`go build -o <lister>`, `go test -json`) and writes a stand-in lister, and an `npm` whose
`ci` writes stand-in `vitest` and `jest` that run each test file with the real `node` and write a
JSON report. One case runs the real Go toolchain; it is skipped only where `go` is not on PATH
outside GitHub Actions."""

import json
import os
import shutil
import stat
import subprocess
import sys
from pathlib import Path

import pytest

from test_acceptance_check import ENV, SCRIPT, Repo, last

# ---- stand-ins -------------------------------------------------------------------------------

# The stand-in lister: `tests <file>` prints the file's test names, `events <names>` reads go test
# -json events on stdin and prints "build failed" or one "<name> <pass|fail|skip|notrun>" line per
# name, the contract of the checker's own Go lister.
LISTER = r'''
import json, re, sys
mode = sys.argv[1]
if mode == "tests":
    text = open(sys.argv[2], encoding="utf-8").read()
    for m in re.finditer(r"^func\s+(Test\w*)\s*\(", text, re.M):
        n = m.group(1)
        if len(n) == 4 or not n[4].islower():
            print(n)
    sys.exit(0)
names = sys.argv[2:]
ran, final, broken = set(), {}, False
for line in sys.stdin:
    try:
        e = json.loads(line)
    except ValueError:
        continue
    a, t = e.get("Action"), e.get("Test") or ""
    if a == "build-fail" or e.get("FailedBuild"):
        broken = True
    if not t and a == "output" and ("[build failed]" in e.get("Output", "") or "[setup failed]" in e.get("Output", "")):
        broken = True
    if t and "/" not in t:
        if a == "run":
            ran.add(t)
        elif a in ("pass", "fail", "skip"):
            final[t] = a
if broken:
    print("build failed")
    sys.exit(0)
for n in names:
    print(n, final.get(n, "fail") if n in ran else "notrun")
'''

# The stand-in go. It logs each call ("<args> | cwd=<dir> | GOWORK=<value>") to $STANDIN_LOG.
# `go build -o OUT ...` writes the stand-in lister at OUT. `go test -json ... -run ^(A|B)$ ./pkg`
# reads ./pkg/sum.go: while it holds "a - b" the named tests fail, after the fix they pass.
# GO_MODE varies the answer: sibling (only TestOther runs), notrun (no test runs: a build
# constraint), skip (TestSkip is skipped, the rest pass), buildfail (the build fails while
# sum.go is wrong).
GO = r'''
import json, os, re, sys
args = sys.argv[1:]
with open(os.environ["STANDIN_LOG"], "a") as f:
    f.write(" ".join(args) + " | cwd=" + os.getcwd() + " | GOWORK=" + os.environ.get("GOWORK", "unset") + "\n")
if args[0] == "build":
    out = args[args.index("-o") + 1]
    with open(out, "w") as f:
        f.write("#!" + sys.executable + "\n" + os.environ["STANDIN_LISTER"])
    os.chmod(out, 0o755)
    sys.exit(0)
if args[0] != "test":
    sys.exit("unexpected go call: " + " ".join(args))
names = re.match(r"\^\((.*)\)\$$", args[args.index("-run") + 1]).group(1).split("|")
pkg = args[-1]
src = open(os.path.join(pkg, "sum.go"), encoding="utf-8").read()
good = "a - b" not in src
mode = os.environ.get("GO_MODE", "")
P = "example.com/s/pkg"
def ev(**k):
    print(json.dumps(dict(Package=P, **k)))
if mode == "buildfail" and not good:
    print(json.dumps({"ImportPath": P + " [" + P + ".test]", "Action": "build-fail"}))
    ev(Action="output", Output="FAIL\t" + P + " [build failed]\n")
    ev(Action="fail")
    sys.exit(1)
if mode == "notrun":
    ev(Action="output", Output="testing: warning: no tests to run\n")
    ev(Action="pass")
    sys.exit(0)
if mode == "sibling":
    names = ["TestOther"]
bad = False
for n in names:
    ev(Action="run", Test=n)
    if mode == "skip" and n == "TestSkip":
        ev(Action="skip", Test=n)
    elif good or mode == "sibling" or (mode == "skip"):
        ev(Action="pass", Test=n)
    else:
        ev(Action="fail", Test=n)
        bad = True
ev(Action="fail" if bad else "pass")
sys.exit(1 if bad else 0)
'''

# The stand-in runner, written as both node_modules/.bin/vitest and .../jest. It logs its call to
# $STANDIN_LOG, runs the test file with the real node from the package folder and writes the
# runner's JSON report (testResults[] with name, status, assertionResults[]). JS_MODE varies it:
# sibling (the report names only another file), skip (one more assertion, skipped).
RUNNER = r'''
import json, os, subprocess, sys
args = sys.argv[1:]
name = os.path.basename(sys.argv[0])
with open(os.environ["STANDIN_LOG"], "a") as f:
    f.write(name + " " + " ".join(a if not a.startswith("--outputFile=") else "--outputFile=<f>" for a in args) + " | cwd=" + os.getcwd() + "\n")
out = [a.split("=", 1)[1] for a in args if a.startswith("--outputFile=")][0]
test = args[-1]
r = subprocess.run(["node", test], capture_output=True, text=True)
sys.stdout.write(r.stdout + r.stderr)
ok = r.returncode == 0
mode = os.environ.get("JS_MODE", "")
assertions = [{"title": "sum", "status": "passed" if ok else "failed"}]
if mode == "skip":
    assertions.append({"title": "later", "status": "skipped" if name == "vitest" else "pending"})
path = os.path.abspath(test)
if mode == "sibling":
    path = path + ".other.test.js"
    assertions = [{"title": "other", "status": "passed"}]
    ok = True
report = {"testResults": [{"name": path, "status": "passed" if ok else "failed", "message": "", "assertionResults": assertions}]}
with open(out, "w") as f:
    json.dump(report, f)
sys.exit(0 if ok else 1)
'''

# The stand-in npm: `npm ci` writes the stand-in runners into node_modules/.bin.
NPM = r'''
import os, sys
with open(os.environ["STANDIN_LOG"], "a") as f:
    f.write("npm " + " ".join(sys.argv[1:]) + " | cwd=" + os.getcwd() + "\n")
if sys.argv[1:] != ["ci"]:
    sys.exit("unexpected npm call")
os.makedirs("node_modules/.bin", exist_ok=True)
for n in ("vitest", "jest"):
    p = os.path.join("node_modules/.bin", n)
    with open(p, "w") as f:
        f.write("#!" + sys.executable + "\n" + os.environ["STANDIN_RUNNER"])
    os.chmod(p, 0o755)
'''

# The tools the checker and git need, linked into a folder that holds no `go`, for the cases that
# take go off PATH.
TOOLS = (
    "bash sh git python3 node env cat sed awk grep sort uniq tr wc cut head tail mktemp mkdir rm "
    "rmdir dirname basename readlink realpath find xargs cp mv chmod ln ls pwd cmp paste sha256sum "
    "shasum date sleep tee true false printf test expr ssh-keygen"
).split()


def script(path: Path, body: str) -> None:
    path.write_text("#!" + sys.executable + "\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class Tools:
    """A stand-in tool folder and the environment to run the checker with it."""

    def __init__(self, tmp: Path, go: bool = True):
        self.dir = tmp / "standin-bin"
        self.dir.mkdir()
        self.log = tmp / "standin.log"
        self.log.write_text("")
        if go:
            script(self.dir / "go", GO)
        script(self.dir / "npm", NPM)
        path = str(self.dir) + os.pathsep + ENV["PATH"]
        if not go:
            # Only the tools linked here and the stand-ins: no `go` anywhere on PATH.
            for t in TOOLS:
                found = shutil.which(t, path=ENV["PATH"])
                if found and not (self.dir / t).exists():
                    (self.dir / t).symlink_to(found)
            path = str(self.dir)
            assert shutil.which("go", path=path) is None
        self.env = {
            **ENV,
            "PATH": path,
            "STANDIN_LOG": str(self.log),
            "STANDIN_LISTER": LISTER,
            "STANDIN_RUNNER": RUNNER,
        }

    def calls(self) -> list[str]:
        return [l for l in self.log.read_text().splitlines() if l]


def run(repo, tools, *args, head=None, **env):
    r = subprocess.run(
        ["bash", str(SCRIPT), *args, repo.base, head or repo.rev("HEAD")],
        cwd=repo.path,
        env={**tools.env, **env},
        check=False,
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout + r.stderr


def on_base(repo, files: dict) -> None:
    """Commit files on main and bring the branch to it (a fast-forward)."""
    repo.g("checkout", "-q", "main")
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", rel)
    repo.g("commit", "-q", "-m", "main: project")
    repo.base = repo.rev("HEAD")
    repo.g("checkout", "-q", "feat/x")
    repo.g("merge", "-q", "--ff-only", "main")


def declare(repo, files: dict, *declared: str) -> str:
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", rel)
    repo.test_commit(*declared)
    return repo.rev("HEAD")


def fix(repo, rel: str, text: str) -> str:
    repo.write(rel, text)
    repo.g("add", rel)
    repo.g("commit", "-q", "-m", "fix")
    return repo.rev("HEAD")


def passed(rc, out):
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out


def refused(rc, out, *words):
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: not approvable" in out, out
    for w in words:
        assert w in out, out


# ---- Go, stand-in toolchain ------------------------------------------------------------------

GO_MOD = "module example.com/s\n\ngo 1.18\n"
SUM_GO_WRONG = "package pkg\n\nfunc Sum(a, b int) int { return a - b }\n"
SUM_GO_RIGHT = "package pkg\n\nfunc Sum(a, b int) int { return a + b }\n"
SUM_TEST_GO = (
    'package pkg\n\nimport "testing"\n\n'
    "func TestSum(t *testing.T) {\n\tif Sum(2, 2) != 4 {\n\t\tt.Fatal(\"sum\")\n\t}\n}\n"
)
SKIP_TEST_GO = SUM_TEST_GO + '\nfunc TestSkip(t *testing.T) {\n\tt.Skip("later")\n}\n'


def go_project(tmp_path, test=SUM_TEST_GO):
    repo = Repo(tmp_path / "r")
    on_base(repo, {"go.mod": GO_MOD, "pkg/sum.go": SUM_GO_WRONG})
    tc = declare(repo, {"pkg/sum_test.go": test}, "pkg/sum_test.go")
    return repo, tc


def test_a_go_test_fails_first_and_passes_with_the_fix(tmp_path):
    repo, _ = go_project(tmp_path)
    fix(repo, "pkg/sum.go", SUM_GO_RIGHT)
    tools = Tools(tmp_path)
    rc, out = run(repo, tools)
    passed(rc, out)
    assert "acceptance-check: pkg/sum_test.go fails at the test commit (expected)" in out, out
    assert "acceptance-check: pkg/sum_test.go passes at head" in out, out
    calls = tools.calls()
    tests = [c for c in calls if c.startswith("test ")]
    assert len(tests) == 2, calls
    for c in tests:
        args, cwd, _ = c.split(" | ")
        assert args == "test -json -count=1 -run ^(TestSum)$ ./pkg", c
        # From the module folder of each worktree, which is its root here (the checker's worktrees
        # are <work>/t and <work>/h).
        assert Path(cwd.removeprefix("cwd=")).name in ("t", "h"), c
    assert calls and all(c.endswith(" | GOWORK=off") for c in calls), calls


def test_a_go_test_without_the_fix_fails_at_head(tmp_path):
    repo, tc = go_project(tmp_path)
    rc, out = run(repo, Tools(tmp_path), head=tc)
    refused(rc, out, "pkg/sum_test.go fails at head")


def test_a_go_test_that_never_ran_is_not_the_failure_the_test_commit_needs(tmp_path):
    repo, _ = go_project(tmp_path)
    fix(repo, "pkg/sum.go", SUM_GO_RIGHT)
    rc, out = run(repo, Tools(tmp_path), GO_MODE="notrun")
    refused(rc, out, "pkg/sum_test.go was not run by go test at the test commit")
    assert "pkg/sum_test.go fails at the test commit (expected)" not in out, out


def test_a_sibling_that_ran_instead_of_the_declared_go_test_is_not_a_pass(tmp_path):
    repo, _ = go_project(tmp_path)
    fix(repo, "pkg/sum.go", SUM_GO_RIGHT)
    rc, out = run(repo, Tools(tmp_path), GO_MODE="sibling")
    refused(rc, out, "pkg/sum_test.go was not run by go test at head")
    assert "pkg/sum_test.go passes at head" not in out, out


def test_a_skipped_go_test_at_the_test_commit_is_refused(tmp_path):
    repo, _ = go_project(tmp_path, SKIP_TEST_GO)
    fix(repo, "pkg/sum.go", SUM_GO_RIGHT)
    rc, out = run(repo, Tools(tmp_path), GO_MODE="skip")
    refused(rc, out, "pkg/sum_test.go skips a test at the test commit")


def test_a_go_build_failure_at_the_test_commit_counts_as_failing(tmp_path):
    repo, _ = go_project(tmp_path)
    fix(repo, "pkg/sum.go", SUM_GO_RIGHT)
    rc, out = run(repo, Tools(tmp_path), GO_MODE="buildfail")
    passed(rc, out)
    assert "acceptance-check: pkg/sum_test.go fails at the test commit (expected)" in out, out


# ---- Node, stand-in runners ------------------------------------------------------------------

SUM_JS_WRONG = "export const sum = (a, b) => a - b;\n"
SUM_JS_RIGHT = "export const sum = (a, b) => a + b;\n"
LOCK = '{"name": "s", "lockfileVersion": 3, "packages": {}}\n'


def node_project(tmp_path, runner, test_rel, import_from):
    repo = Repo(tmp_path / "r")
    pkg = {"name": "s", "type": "module", "devDependencies": {runner: "^1.0.0"}}
    on_base(
        repo,
        {
            "package.json": json.dumps(pkg) + "\n",
            "package-lock.json": LOCK,
            "src/sum.js": SUM_JS_WRONG,
        },
    )
    test = (
        'import assert from "node:assert";\n'
        f'import {{ sum }} from "{import_from}";\n'
        "assert.strictEqual(sum(2, 2), 4);\n"
    )
    tc = declare(repo, {test_rel: test}, test_rel)
    return repo, tc


def test_a_vitest_test_fails_first_and_passes_with_the_fix(tmp_path):
    repo, _ = node_project(tmp_path, "vitest", "src/sum.test.js", "./sum.js")
    fix(repo, "src/sum.js", SUM_JS_RIGHT)
    tools = Tools(tmp_path)
    rc, out = run(repo, tools)
    passed(rc, out)
    assert "acceptance-check: src/sum.test.js fails at the test commit (expected)" in out, out
    assert "acceptance-check: src/sum.test.js passes at head" in out, out
    calls = tools.calls()
    assert sum(1 for c in calls if c.startswith("npm ci | ")) == 2, calls
    runs = [c.split(" | ")[0] for c in calls if c.startswith("vitest ")]
    assert runs == ["vitest run --reporter=json --outputFile=<f> src/sum.test.js"] * 2, calls


def test_a_vitest_report_naming_only_another_file_is_not_a_pass(tmp_path):
    repo, _ = node_project(tmp_path, "vitest", "src/sum.test.js", "./sum.js")
    fix(repo, "src/sum.js", SUM_JS_RIGHT)
    rc, out = run(repo, Tools(tmp_path), JS_MODE="sibling")
    refused(rc, out, "src/sum.test.js was not run by vitest at head")
    assert "src/sum.test.js passes at head" not in out, out


def test_a_jest_test_under_tests_fails_first_and_passes_with_the_fix(tmp_path):
    repo, _ = node_project(tmp_path, "jest", "tests/sum.test.js", "../src/sum.js")
    fix(repo, "src/sum.js", SUM_JS_RIGHT)
    tools = Tools(tmp_path)
    rc, out = run(repo, tools)
    passed(rc, out)
    assert "acceptance-check: tests/sum.test.js fails at the test commit (expected)" in out, out
    assert "acceptance-check: tests/sum.test.js passes at head" in out, out
    assert "declared test helper" not in out, out
    runs = [c.split(" | ")[0] for c in tools.calls() if c.startswith("jest ")]
    assert runs == ["jest --ci --json --outputFile=<f> --runTestsByPath tests/sum.test.js"] * 2, runs


def test_a_skipped_jest_test_at_head_is_refused(tmp_path):
    repo, _ = node_project(tmp_path, "jest", "tests/sum.test.js", "../src/sum.js")
    fix(repo, "src/sum.js", SUM_JS_RIGHT)
    rc, out = run(repo, Tools(tmp_path), JS_MODE="skip")
    refused(rc, out, "tests/sum.test.js skips a test at head")


# ---- says plainly what it cannot run -----------------------------------------------------------

TEST_OK = "from lib import answer\n\n\ndef test_answer():\n    assert answer() == 2\n"


def test_a_typescript_test_with_no_package_is_refused_not_passed(tmp_path):
    repo = Repo(tmp_path / "r")
    declare(
        repo,
        {"tests/test_ok.py": TEST_OK, "tests/a.test.ts": "test('a', () => {});\n"},
        "tests/test_ok.py",
        "tests/a.test.ts",
    )
    repo.fix()
    rc, out = run(repo, Tools(tmp_path))
    refused(
        rc,
        out,
        "declared path tests/a.test.ts is not a test target this checker can run: "
        "no package.json holds it in the tree",
    )
    assert "tests/test_ok.py passes at head" in out, out


def test_a_go_test_with_no_go_on_path_is_refused(tmp_path):
    repo, _ = go_project(tmp_path)
    fix(repo, "pkg/sum.go", SUM_GO_RIGHT)
    rc, out = run(repo, Tools(tmp_path, go=False))
    refused(rc, out, "go is not on PATH")


def test_a_package_naming_neither_runner_is_refused(tmp_path):
    repo = Repo(tmp_path / "r")
    on_base(repo, {"package.json": '{"name": "s"}\n', "src/sum.js": SUM_JS_WRONG})
    declare(repo, {"src/sum.test.js": "console.log(1);\n"}, "src/sum.test.js")
    fix(repo, "src/sum.js", SUM_JS_RIGHT)
    rc, out = run(repo, Tools(tmp_path))
    refused(
        rc,
        out,
        "declared path src/sum.test.js is not a test target this checker can run: "
        "package.json names neither vitest nor jest",
    )


def test_a_go_test_with_no_go_on_path_is_unjudged_on_the_test_commit_side(tmp_path):
    repo, _ = go_project(tmp_path)
    rc, out = run(repo, Tools(tmp_path, go=False), "--side", "test-commit")
    assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
    assert "go is not on PATH" in out, out
    assert "acceptance-check: not approvable" not in out, out


# ---- Go, the real toolchain ----------------------------------------------------------------------

REAL_SUM = "package pkg\n\nfunc Sum(a, b int) int { return a %s b }\n\nfunc Two() int { return %d }\n"
REAL_SUM_TEST = (
    'package pkg\n\nimport "testing"\n\n'
    "func TestSum(t *testing.T) {\n\tif Sum(2, 2) != 4 {\n\t\tt.Fatal(\"sum\")\n\t}\n}\n\n"
    "func TestTwo (t *testing.T) {\n\tif Two() != 2 {\n\t\tt.Fatal(\"two\")\n\t}\n}\n"
)
REAL_ALIAS_TEST = (
    'package pkg\n\nimport tt "testing"\n\n'
    "func TestAlias(t *tt.T) {\n\tif Sum(1, 1) != 2 {\n\t\tt.Fatal(\"alias\")\n\t}\n}\n"
)
REAL_DOT_TEST = (
    'package pkg\n\nimport . "testing"\n\n'
    "func TestDot(t *T) {\n\tif Sum(3, 3) != 6 {\n\t\tt.Fatal(\"dot\")\n\t}\n}\n"
)
REAL_NEVER_TEST = (
    "//go:build never\n\npackage pkg\n\nimport \"testing\"\n\n"
    "func TestNever(t *testing.T) {\n\tt.Fatal(\"never\")\n}\n"
)


def real_go():
    if shutil.which("go", path=ENV["PATH"]) is None:
        if os.environ.get("GITHUB_ACTIONS"):
            pytest.fail("GitHub Actions' runner has Go; this case needs it")
        pytest.skip("no Go toolchain on PATH")


def real_go_repo(tmp_path):
    repo = Repo(tmp_path / "r")
    on_base(
        repo,
        {
            # Read by no go call of the checker: a go.mod above every folder it builds in that
            # names a toolchain that does not exist, and a workspace naming a missing module.
            "go.mod": "module example.com/root\n\ngo 9.99\n",
            "go.work": "go 1.18\n\nuse ./missing\n",
            "mod/go.mod": "module example.com/m\n\ngo 1.18\n",
            "mod/pkg/sum.go": REAL_SUM % ("-", 1),
        },
    )
    return repo


def test_real_go_judges_every_declared_test_function(tmp_path):
    real_go()
    env = {"GOTOOLCHAIN": "local"}
    repo = real_go_repo(tmp_path)
    tc = declare(
        repo,
        {
            "mod/pkg/sum_test.go": REAL_SUM_TEST,
            "mod/pkg/alias_test.go": REAL_ALIAS_TEST,
            "mod/pkg/dot_test.go": REAL_DOT_TEST,
        },
        "mod/pkg/sum_test.go",
        "mod/pkg/alias_test.go",
        "mod/pkg/dot_test.go",
    )
    tools = Tools(tmp_path, go=True)
    tools.env["PATH"] = ENV["PATH"]  # the real go, no stand-in
    half = fix(repo, "mod/pkg/sum.go", REAL_SUM % ("+", 1))
    whole = fix(repo, "mod/pkg/sum.go", REAL_SUM % ("+", 2))

    rc, out = run(repo, tools, head=whole, **env)
    passed(rc, out)
    for p in ("mod/pkg/sum_test.go", "mod/pkg/alias_test.go", "mod/pkg/dot_test.go"):
        assert f"acceptance-check: {p} fails at the test commit (expected)" in out, out
        assert f"acceptance-check: {p} passes at head" in out, out

    rc, out = run(repo, tools, head=tc, **env)
    refused(rc, out, "mod/pkg/sum_test.go fails at head")

    # TestTwo, spelled with a space before its parenthesis, still fails at this head.
    rc, out = run(repo, tools, head=half, **env)
    refused(rc, out, "mod/pkg/sum_test.go fails at head")
    assert "acceptance-check: mod/pkg/alias_test.go passes at head" in out, out


def test_real_go_a_test_file_a_build_constraint_leaves_out_was_not_run(tmp_path):
    real_go()
    env = {"GOTOOLCHAIN": "local"}
    repo = real_go_repo(tmp_path)
    declare(repo, {"mod/pkg/never_test.go": REAL_NEVER_TEST}, "mod/pkg/never_test.go")
    fix(repo, "mod/pkg/sum.go", REAL_SUM % ("+", 2))
    tools = Tools(tmp_path, go=True)
    tools.env["PATH"] = ENV["PATH"]
    rc, out = run(repo, tools, **env)
    refused(rc, out, "mod/pkg/never_test.go was not run by go test at the test commit")
    assert "never_test.go fails at the test commit (expected)" not in out, out
