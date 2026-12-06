"""Issue 995, diff review round 1: scripts/acceptance-check.sh follows a symbolic link whose
target ends in a newline by its exact bytes. A command substitution drops trailing newlines, so a
link to `common/hop\n` was checked as `common/hop` (absent, inside the tree) while pytest followed
`common/hop\n`, a link to a test outside. Each case builds a scratch repository as
tests/test_acceptance_check.py does."""

import os

import pytest

from test_acceptance_check import Repo, last
from test_acceptance_scope import scope_head


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def declare_link_through_newline(repo, tmp_path):
    """tests/test_a.py -> "common/hop\\n" -> a test outside that leaves a mark when collected."""
    mark = tmp_path / "ran"
    f = tmp_path / "outside" / "test_out.py"
    f.parent.mkdir()
    f.write_text(
        f"import pathlib\npathlib.Path({str(mark)!r}).touch()\n\ndef test_out():\n    pass\n",
        encoding="utf-8",
    )
    (repo.path / "tests" / "common").mkdir(parents=True, exist_ok=True)
    os.symlink(str(f), repo.path / "tests" / "common" / "hop\n")
    os.symlink("common/hop\n", repo.path / "tests" / "test_a.py")
    repo.g("add", "tests/test_a.py", "tests/common/hop\n")
    repo.test_commit("tests/test_a.py")
    return mark


def test_link_through_a_target_ending_in_newline_is_refused_by_scope(repo, tmp_path):
    declare_link_through_newline(repo, tmp_path)
    rc, out, err = scope_head(repo)
    assert rc == 0, (out, err)
    assert out.splitlines() == ["full: declared path tests/test_a.py leads outside the tree"], (
        out,
        err,
    )


def test_link_through_a_target_ending_in_newline_is_refused_and_not_run(repo, tmp_path):
    mark = declare_link_through_newline(repo, tmp_path)
    repo.fix()
    rc, out = repo.check()
    assert rc == 1 and last(out) == "ACCEPTANCE: fail", out
    assert "acceptance-check: declared path tests/test_a.py leads outside the tree" in (
        out.splitlines()
    ), out
    assert not mark.exists(), out
