"""Acceptance test for `scripts/acceptance-check.sh --after-test-commit BASE HEAD` (Issue 1443,
slice A of Issue 1436): it prints rule 4's failures for HEAD's own commits after their test
commit, as the main mode judges them, one sorted line per path, "not-approvable <path>" or
"approvable <path>"; a test helper is not printed. Exit 0 none (also when nothing is declared), 1
some, 2 on a usage or git error. Each case builds a scratch repository as
tests/test_acceptance_check.py does (a base with lib.py, src/lib.rs, a workflow and
tests/conftest.py, then the branch feat/x)."""

import os
import shutil
import subprocess

import pytest

from test_acceptance_check import ENV, SCRIPT, Repo, last


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def after(repo, *args):
    if not args:
        args = (repo.base, repo.rev("HEAD"))
    r = subprocess.run(
        ["bash", str(SCRIPT), "--after-test-commit", *args],
        cwd=repo.path,
        env=ENV,
        check=False,
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout, r.stderr


def commit(repo, files, msg="fix"):
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", "--", rel)
    repo.g("commit", "-q", "-m", msg)


def test_a_github_file_after_the_test_commit_is_not_approvable(repo):
    """The #1433 case: a new file under .github/ in the fix commit."""
    repo.declare("tests/test_new.py")
    commit(repo, {".github/trust-paths": "src/\n", "lib.py": "def answer():\n    return 2\n"})
    rc, out, err = after(repo)
    assert (rc, out) == (1, "not-approvable .github/trust-paths\n"), (out, err)


def test_a_code_fix_alone_prints_nothing(repo):
    repo.declare("tests/test_new.py")
    repo.fix()
    rc, out, err = after(repo)
    assert (rc, out) == (0, ""), (out, err)


def test_a_changed_declared_test_is_approvable(repo):
    repo.declare("tests/test_new.py")
    repo.fix()
    commit(repo, {"tests/test_new.py": "from lib import answer\n\n\ndef test_answer():\n    assert answer() > 1\n"})
    rc, out, err = after(repo)
    assert (rc, out) == (1, "approvable tests/test_new.py\n"), (out, err)


def test_the_checker_itself_is_approvable(repo):
    repo.declare("tests/test_new.py")
    commit(repo, {"scripts/acceptance-check.sh": "# changed\n"})
    rc, out, err = after(repo)
    assert (rc, out) == (1, "approvable scripts/acceptance-check.sh\n"), (out, err)


def test_a_helper_the_test_commit_left_alone_is_not_printed(repo):
    repo.declare("tests/test_new.py")
    commit(repo, {"tests/common/h.rs": "pub fn h() {}\n"})
    rc, out, err = after(repo)
    assert (rc, out) == (0, ""), (out, err)


def test_infrastructure_and_other_test_files_are_not_approvable(repo):
    repo.declare("tests/test_new.py")
    commit(repo, {"pytest.ini": "[pytest]\n", "tests/conftest.py": "# changed\n", "tests/data.txt": "x\n"})
    rc, out, err = after(repo)
    assert rc == 1, (out, err)
    assert out.splitlines() == [
        "not-approvable pytest.ini",
        "not-approvable tests/conftest.py",
        "not-approvable tests/data.txt",
    ], (out, err)


def test_a_clean_base_merge_brings_nothing(repo):
    repo.declare("tests/test_new.py")
    repo.fix()
    repo.main_commit(".github/workflows/ci.yml", "name: CI2\n")
    repo.main_commit(".github/other", "x\n")
    repo.g("merge", "-q", "--no-ff", "-m", "merge main", "main")
    rc, out, err = after(repo)
    assert (rc, out) == (0, ""), (out, err)


def test_the_test_commit_alone_or_nothing_declared_prints_nothing(repo):
    repo.declare("tests/test_new.py")
    rc, out, err = after(repo)
    assert (rc, out) == (0, ""), (out, err)
    other = Repo(repo.path.parent / "other")
    commit(other, {".github/x": "x\n"}, "no declaration")
    commit(other, {".github/y": "y\n"})
    rc, out, err = after(other)
    assert (rc, out) == (0, ""), (out, err)


@pytest.mark.parametrize(
    "args",
    [(), ("only-one",), ("a", "b", "c")],
)
def test_bad_usage_exits_2(repo, args):
    r = subprocess.run(
        ["bash", str(SCRIPT), "--after-test-commit", *args],
        cwd=repo.path,
        env=ENV,
        check=False,
        capture_output=True,
        text=True,
    )
    assert r.returncode == 2 and r.stdout == "", (r.stdout, r.stderr)


def test_an_unknown_head_exits_2(repo):
    rc, out, err = after(repo, repo.base, "no-such-ref")
    assert rc == 2 and out == "", (out, err)


def failing_git(tmp_path, words):
    """A folder holding a `git` that fails (128) when its arguments hold `words` and runs the
    real git otherwise."""
    real = shutil.which("git")
    folder = tmp_path / "failing-git"
    folder.mkdir(parents=True)
    stub = folder / "git"
    stub.write_text(f'#!/bin/bash\ncase "$*" in *"{words}"*) exit 128 ;; esac\nexec "{real}" "$@"\n')
    stub.chmod(0o755)
    return folder


@pytest.mark.parametrize(
    "words",
    [
        # declared(): its git log is piped into sed (diff review round 1 of Issue 1443)
        "log -1 --format=%(trailers:key=Acceptance-Test",
        # own_changes(): the parents of a commit after the test commit (same round)
        "rev-list --parents -n 1",
    ],
)
def test_a_failed_git_is_an_error_not_nothing(repo, tmp_path, words):
    repo.declare("tests/test_new.py")
    commit(repo, {".github/trust-paths": "src/\n"})
    env = {**ENV, "PATH": f"{failing_git(tmp_path, words)}{os.pathsep}{ENV['PATH']}"}
    r = subprocess.run(
        ["bash", str(SCRIPT), "--after-test-commit", repo.base, repo.rev("HEAD")],
        cwd=repo.path,
        env=env,
        check=False,
        capture_output=True,
        text=True,
    )
    assert r.returncode == 2 and r.stdout == "", (r.returncode, r.stdout, r.stderr)
    # The same stand-in, failing on words no call holds, lets the mode answer.
    env["PATH"] = f"{failing_git(tmp_path / 'x', 'no call holds these words')}{os.pathsep}{ENV['PATH']}"
    r = subprocess.run(
        ["bash", str(SCRIPT), "--after-test-commit", repo.base, repo.rev("HEAD")],
        cwd=repo.path,
        env=env,
        check=False,
        capture_output=True,
        text=True,
    )
    assert (r.returncode, r.stdout) == (1, "not-approvable .github/trust-paths\n"), r.stderr


def test_names_holding_a_newline_are_judged_whole(repo):
    """Design review round 1: the records between the shared rule and its readers keep every
    byte of a name. A protected name with a newline is listed whole and not approvable; a
    helper with one is not listed, and the main mode names it whole."""
    repo.declare("tests/test_new.py")
    repo.fix()
    commit(repo, {".github/a\nb": "x\n", "tests/common/c\nd": "y\n"})
    rc, out, err = after(repo)
    assert (rc, out) == (1, "not-approvable .github/a\nb\n"), (out, err)
    rc, out = repo.check()
    assert last(out) == "ACCEPTANCE: fail", out
    assert "acceptance-check: .github/a\nb changed after the test commit" in out, out
    assert "acceptance-check: test helper tests/common/c\nd changed after the test commit" in out, out
    assert "acceptance-check: not approvable" in out, out


def test_an_approvable_name_that_is_not_plain_is_not_approvable(repo):
    """The main mode records an approvable failure only for a plain name (every byte 0x21..0x7e);
    any other name makes the failure set not approvable, and this mode says so."""
    repo.write("tests/common/x y.py", "# helper\n")
    repo.declare("tests/test_new.py")
    # The test commit also changed the helper "tests/common/x y.py" (added with it).
    repo.g("add", "--", "tests/common/x y.py")
    repo.g("commit", "-q", "--amend", "--no-edit")
    repo.fix()
    commit(repo, {"tests/common/x y.py": "# changed\n"})
    rc, out, err = after(repo)
    assert (rc, out) == (1, "not-approvable tests/common/x y.py\n"), (out, err)
    rc, out = repo.check()
    assert "acceptance-check: not approvable" in out, out
    assert "acceptance-check: approvable changed" not in out, out


def test_the_main_mode_and_this_mode_agree(repo):
    """Each path the main mode fails after the test commit is listed here with the same kind:
    `approvable changed <path>` there is `approvable <path>` here; the not-approvable ones are
    the rest."""
    repo.declare("tests/test_new.py")
    repo.fix()
    commit(
        repo,
        {
            ".github/x": "x\n",
            "tests/test_new.py": "from lib import answer\n\n\ndef test_answer():\n    assert answer() > 1\n",
            "tox.ini": "[tox]\n",
        },
    )
    rc, out, err = after(repo)
    assert rc == 1, (out, err)
    mine = out.splitlines()
    assert mine == [
        "approvable tests/test_new.py",
        "not-approvable .github/x",
        "not-approvable tox.ini",
    ], (out, err)
    _, main = repo.check()
    approvable = sorted(
        line.removeprefix("acceptance-check: approvable changed ")
        for line in main.splitlines()
        if line.startswith("acceptance-check: approvable changed ")
    )
    assert approvable == [m.removeprefix("approvable ") for m in mine if m.startswith("approvable ")], main
    for m in mine:
        path = m.split(" ", 1)[1]
        assert f"acceptance-check: {path} changed after the test commit" in main, main
    assert "acceptance-check: not approvable" in main, main
