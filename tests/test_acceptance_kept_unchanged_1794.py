"""Issue 1794, diff review round 1: a path declared `Acceptance-Kept` that the test commit itself
left unchanged is still protected after the test commit (rule 4), in the main mode and in
`--after-test-commit`, so a kept test cannot be weakened later without the person's approval."""

import subprocess

import pytest

from test_acceptance_check import ENV, SCRIPT, Repo, last
from test_acceptance_kept_1794 import OLD


@pytest.fixture
def repo(tmp_path):
    r = Repo(tmp_path / "r")
    r.main_commit("tests/test_old.py", OLD)
    r.g("merge", "-q", "--ff-only", "main")
    r.add_test("tests/test_new.py")
    r.g("add", "tests/test_new.py")
    # The kept path is declared, but the test commit does not change it.
    r.g(
        "commit",
        "-q",
        "-m",
        "test: declare\n\nAcceptance-Test: tests/test_new.py\nAcceptance-Kept: tests/test_old.py\n"
        "Co-Authored-By: t <t@t>",
    )
    r.fix()
    r.write("tests/test_old.py", "def test_old():\n    pass\n")
    r.g("commit", "-q", "-am", "weaken")
    return r


def test_the_main_mode_names_the_weakened_kept_test(repo):
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: approvable changed tests/test_old.py" in out.splitlines(), out


def test_after_test_commit_names_the_weakened_kept_test(repo):
    r = subprocess.run(
        ["bash", str(SCRIPT), "--after-test-commit", repo.base, repo.rev("HEAD")],
        cwd=repo.path,
        env=ENV,
        check=False,
        capture_output=True,
        text=True,
    )
    assert (r.returncode, r.stdout) == (1, "approvable tests/test_old.py\n"), r.stderr
