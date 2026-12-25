"""Issue 2777: under `--side` the acceptance checker says whether each failure that no approval lifts
is that of a test that ran, failed and printed the system's words for a refused act, "Operation not
permitted", anywhere in its output. On macOS makibad reads that line: its own sandbox may be what
refused, and then the head is not judged. The checker's own verdict stays `ACCEPTANCE: fail`.

Cargo, Go, npm and the JS runner are stand-ins, whose answers the environment gives (FAKE_...)."""

import json
import os
import shutil
import subprocess
import sys

import pytest

from test_acceptance_check import ENV, SCRIPT, Repo, last

EACH = "acceptance-check: each failure met a refused operation"
OWN = "acceptance-check: a failure met no refused operation"
WORDS = "Operation not permitted"

# Fails at once; what it says is in say.txt, which no test commit holds.
SAYS = """import sys


def test_says():
    with open("say.txt") as f:
        sys.stdout.write(f.read())
    raise SystemExit("failed")
"""
OWN_REASON = "def test_own():\n    assert 1 == 2\n"
FAR_ABOVE = f"[Errno 1] {WORDS}\n" + "".join(f"line {n}\n" for n in range(40))


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def on_main(repo, files):
    """`files` on main, from which the branch then starts."""
    repo.g("checkout", "-q", "main")
    for rel, text in files.items():
        repo.write(rel, text)
        if text.startswith("#!"):
            (repo.path / rel).chmod(0o755)
        repo.g("add", "-f", rel)
    repo.g("commit", "-q", "-m", "project")
    repo.base = repo.rev("HEAD")
    repo.g("checkout", "-q", "-B", "feat/x", "main")


def branch(repo, files, trailers, say=FAR_ABOVE):
    """A test commit that adds `files`, and a head after it that adds say.txt."""
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", rel)
    repo.g("commit", "-q", "-m", "test: x\n\n" + "\n".join(trailers))
    repo.write("say.txt", say)
    repo.g("add", "say.txt")
    repo.g("commit", "-q", "-m", "not a fix")


def check(repo, *mode, head="HEAD", **env):
    r = subprocess.run(
        ["bash", str(SCRIPT), *mode, repo.base, repo.rev(head)],
        cwd=repo.path,
        env={**ENV, **env},
        check=False,
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout + r.stderr


def failed_for(rc, out, line):
    """The checker fails, and of its two lines says `line` alone, once and as a line of its own."""
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    lines = out.splitlines()
    assert "acceptance-check: not approvable" in lines, out
    assert [x for x in lines if x in (EACH, OWN)] == [line], out
    # A makibad older than these lines takes any output with the words for a refused act.
    assert WORDS.lower() not in line.lower()


# ---- pytest ----------------------------------------------------------------------------------------


def test_words_far_above_the_last_lines_are_found(repo):
    branch(repo, {"tests/test_a.py": SAYS}, ["Acceptance-Test: tests/test_a.py"])
    rc, out = check(repo, "--side", "head")
    failed_for(rc, out, EACH)
    assert WORDS not in out, out


def test_a_failure_without_the_words_is_its_own(repo):
    branch(repo, {"tests/test_a.py": SAYS}, ["Acceptance-Test: tests/test_a.py"], say="no port\n")
    failed_for(*check(repo, "--side", "head"), OWN)


@pytest.mark.parametrize("own", ["a", "c"])
def test_one_failure_without_the_words_is_enough(repo, own):
    """Before the refused test and after it: each file's output is looked at by itself."""
    files = {f"tests/test_{own}.py": OWN_REASON, "tests/test_b.py": SAYS}
    branch(repo, files, [f"Acceptance-Test: {f}" for f in sorted(files)])
    failed_for(*check(repo, "--side", "head"), OWN)


def test_a_wrong_declaration_is_not_excused_by_a_refused_test(repo):
    """The kept path is new: the parent of the test commit does not hold it."""
    branch(
        repo,
        {"tests/test_a.py": SAYS, "tests/test_k.py": "def test_k():\n    pass\n"},
        ["Acceptance-Test: tests/test_a.py", "Acceptance-Kept: tests/test_k.py"],
    )
    rc, out = check(repo, "--side", "head")
    assert "kept path tests/test_k.py is not an existing test" in out, out
    assert "tests/test_a.py fails at head" in out, out
    failed_for(rc, out, OWN)


def test_a_kept_test_refused_at_the_test_commit(repo):
    on_main(repo, {"tests/test_k.py": "def test_k():\n    pass\n"})
    refused = f'import sys\n\n\ndef test_k():\n    sys.exit("{WORDS}")\n'
    branch(
        repo,
        {"tests/test_a.py": OWN_REASON, "tests/test_k.py": refused},
        ["Acceptance-Test: tests/test_a.py", "Acceptance-Kept: tests/test_k.py"],
    )
    rc, out = check(repo, "--side", "test-commit", head="HEAD^")
    assert "tests/test_a.py fails at the test commit (expected)" in out, out
    failed_for(rc, out, EACH)


def test_the_main_mode_says_neither(repo):
    branch(repo, {"tests/test_a.py": SAYS}, ["Acceptance-Test: tests/test_a.py"])
    rc, out = check(repo)
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert EACH not in out and OWN not in out, out


# ---- stand-ins -------------------------------------------------------------------------------------

# `go build` makes the checker's lister: one that names TestA and TestB, and says what ran.
LISTER = """import json, sys
if sys.argv[1] == "tests":
    print("TestA\\nTestB")
else:
    ran = {}
    for line in sys.stdin:
        e = json.loads(line)
        if e["Action"] in ("pass", "fail"):
            ran[e["Test"]] = e["Action"]
    for n in sys.argv[2:]:
        print(n, ran.get(n, "notrun"))
"""
GO = """import os, sys
if sys.argv[1] == "build":
    out = sys.argv[sys.argv.index("-o") + 1]
    with open(out, "w") as f:
        f.write("#!" + sys.executable + "\\n" + os.environ["FAKE_LISTER"])
    os.chmod(out, 0o755)
else:
    sys.stdout.write(os.environ["FAKE_EVENTS"])
    sys.exit(1)
"""
# The runner of one file: its report lists the cases of FAKE_REPORT, and it prints FAKE_SAYS.
VITEST = """#!/usr/bin/env python3
import json, os, sys
out = [a[13:] for a in sys.argv if a.startswith("--outputFile=")][0]
name = os.path.abspath(sys.argv[-1])
cases = json.loads(os.environ["FAKE_REPORT"])
bad = any(c["status"] == "failed" for c in cases)
with open(out, "w") as f:
    json.dump({"testResults": [{"name": name, "status": "failed" if bad else "passed", "assertionResults": cases}]}, f)
sys.stdout.write(os.environ.get("FAKE_SAYS", "no newline at the end"))
sys.exit(1 if bad else 0)
"""
PACKAGE = '{"devDependencies": {"vitest": "1"}}\n'
# `cargo test` of one target prints FAKE_CARGO and succeeds.
CARGO = """import os, sys
if sys.argv[1] == "test":
    print(os.environ["FAKE_CARGO"])
"""
RESULT = "running 2 tests\n{says}\ntest result: ok. {counts}; 0 measured; 0 filtered out"
RS = "#[test]\nfn a() {}\n"


def on_path(tmp_path, **tools):
    """The environment in which these programs come first on PATH."""
    folder = tmp_path / "bin"
    folder.mkdir()
    if not shutil.which("node"):
        tools["node"] = ""  # the checker asks only whether it is there
    for name, text in tools.items():
        (folder / name).write_text(f"#!{sys.executable}\n{text}", encoding="utf-8")
        (folder / name).chmod(0o755)
    return {"PATH": f"{folder}{os.pathsep}{ENV.get('PATH', '')}"}


@pytest.mark.parametrize("said, line", [(f"listen: {WORDS.lower()}", EACH), ("no port", OWN)])
def test_a_go_file_that_stopped_before_its_second_test(repo, tmp_path, said, line):
    """TestA ended the run, so TestB never ran; the checker shows no output for that."""
    on_main(repo, {"go.mod": "module example.com/s\n\ngo 1.18\n"})
    branch(repo, {"pkg/a_test.go": "package pkg\n"}, ["Acceptance-Test: pkg/a_test.go"])
    events = [{"Action": "output", "Test": "TestA", "Output": said}, {"Action": "fail", "Test": "TestA"}]
    env = {**on_path(tmp_path, go=GO), "FAKE_LISTER": LISTER}
    env["FAKE_EVENTS"] = "".join(json.dumps(e) + "\n" for e in events)
    rc, out = check(repo, "--side", "head", **env)
    assert "TestB of pkg/a_test.go was not run by go test at head" in out, out
    failed_for(rc, out, line)


@pytest.mark.parametrize(
    "cases, said, line",
    [
        ([{"status": "failed", "failureMessages": [f"Error: listen EPERM: {WORDS.lower()} ::1"]}], "fails", EACH),
        ([{"status": "failed", "failureMessages": ["Error: not fixed"]}], "fails", OWN),
        ([], "runs no test", OWN),
    ],
)
def test_the_words_in_the_report_of_a_runner_alone(repo, tmp_path, cases, said, line):
    """The runner prints nothing of the error, and ends its output with no newline."""
    on_main(repo, {"package.json": PACKAGE, "node_modules/.bin/vitest": VITEST})
    branch(repo, {"src/a.test.js": "\n"}, ["Acceptance-Test: src/a.test.js"])
    rc, out = check(repo, "--side", "head", FAKE_REPORT=json.dumps(cases), **on_path(tmp_path))
    assert f"acceptance-check: src/a.test.js {said} at head" in out, out
    failed_for(rc, out, line)


def test_what_an_install_printed_is_not_the_tests(repo, tmp_path):
    on_main(repo, {"package.json": PACKAGE, "package-lock.json": "{}\n"})
    branch(repo, {"a.test.js": "\n"}, ["Acceptance-Test: a.test.js"])
    npm = (
        "import os\n"
        f"print('npm warn {WORDS.lower()}')\n"
        "os.makedirs('node_modules/.bin')\n"
        "with open('node_modules/.bin/vitest', 'w') as f:\n"
        "    f.write(os.environ['FAKE_VITEST'])\n"
        "os.chmod('node_modules/.bin/vitest', 0o755)\n"
    )
    env = {**on_path(tmp_path, npm=npm), "FAKE_VITEST": VITEST}
    env["FAKE_REPORT"] = json.dumps([{"status": "failed", "failureMessages": ["Error: not fixed"]}])
    rc, out = check(repo, "--side", "head", **env)
    assert "a.test.js fails at head" in out, out
    failed_for(rc, out, OWN)


@pytest.mark.parametrize("kept, edited", [("k.test.js", "// kept\n"), ("tests/k.rs", RS + "// kept\n")])
def test_a_test_that_ran_nothing_was_refused_nothing(repo, tmp_path, kept, edited):
    """Kept tests with the words in their output that failed nothing: one that the JS runner
    skipped, and a Cargo target whose every test is ignored."""
    on_main(repo, {"package.json": PACKAGE, "node_modules/.bin/vitest": VITEST, "k.test.js": "\n", "tests/k.rs": RS})
    branch(
        repo,
        {"tests/test_a.py": OWN_REASON, kept: edited},
        ["Acceptance-Test: tests/test_a.py", f"Acceptance-Kept: {kept}"],
    )
    env = {**on_path(tmp_path, cargo=CARGO), "FAKE_SAYS": f"{WORDS}\n"}
    env["FAKE_CARGO"] = RESULT.format(says=WORDS, counts="0 passed; 0 failed; 2 ignored")
    env["FAKE_REPORT"] = json.dumps([{"status": "skipped"}])
    rc, out = check(repo, "--side", "test-commit", head="HEAD^", **env)
    assert f"{kept} is declared Acceptance-Kept but" in out and f"  {WORDS}" in out, out
    failed_for(rc, out, OWN)


@pytest.mark.parametrize(
    "path, says, sorts, line",
    [
        ("tests/b.rs", FAR_ABOVE, True, EACH),
        ("tests/b.rs", "no port\n", True, OWN),
        ("tests/b.rs", FAR_ABOVE, False, OWN),
        ("tests/b\u3042.rs", FAR_ABOVE, True, OWN),
    ],
)
def test_an_approvable_failure_beside_a_refused_test(repo, tmp_path, path, says, sorts, line):
    """An ignored test may be approved, and then counts for neither line. One whose record cannot be
    made (a path that is not plain ASCII) or cannot be sorted is a failure of its own."""
    tools = {"cargo": CARGO}
    if not sorts:  # the one `sort -u` of this mode is that of the records
        real = shutil.which("sort")
        tools["sort"] = f"import os, sys\nsys.argv[1:] == ['-u'] and sys.exit(2)\nos.execv({real!r}, sys.argv)\n"
    branch(repo, {"tests/test_a.py": SAYS, path: RS}, ["Acceptance-Test: tests/test_a.py", f"Acceptance-Test: {path}"], says)
    counts = RESULT.format(says="", counts="1 passed; 0 failed; 1 ignored")
    rc, out = check(repo, "--side", "head", FAKE_CARGO=counts, **on_path(tmp_path, **tools))
    assert f"{path} ignores a test at head" in out, out
    failed_for(rc, out, line)
