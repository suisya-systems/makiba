"""Issue 2272, diff review round 1: under `scripts/acceptance-check.sh --side`, a declared folder
whose every file is a test helper by place (under `tests/common/` or `tests/fixtures/`) is a
declaration of helpers, not a place the checker cannot classify: a declaration of such folders
alone is still refused ("no declared path is a test target", not approvable), as a declaration of
helper files alone is. A folder under `tests/` holding a test of another language (a Go
`tests/go/e2e_test.go`) is still left to CI.

Each case builds a scratch repository as tests/test_acceptance_check.py does."""

import pytest

from test_acceptance_check import Repo, last
from test_acceptance_side_2001 import side

GO_TEST = 'package a\n\nimport "testing"\n\nfunc TestA(t *testing.T) {}\n'


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def declare(repo, declared, files):
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", rel)
    repo.test_commit(declared)


def assert_refused(rc, out):
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "no declared path is a test target" in out, out
    assert "acceptance-check: not approvable" in out, out
    assert "left to CI" not in out, out


@pytest.mark.parametrize("folder", ["tests/common", "tests/fixtures", "tests/common/"])
def test_a_helper_folder_declared_alone_is_still_refused(repo, folder):
    base = folder.rstrip("/")
    declare(repo, folder, {f"{base}/data.txt": "x\n", f"{base}/more/mod.rs": "pub fn h() {}\n"})
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out)


def test_the_tests_folder_holding_only_helpers_by_place_is_still_refused(tmp_path):
    r = Repo(tmp_path / "bare")
    r.g("rm", "-q", "tests/conftest.py")
    r.g("commit", "-q", "-m", "no conftest")
    r.base = r.rev("HEAD")
    declare(r, "tests", {"tests/common/mod.rs": "pub fn h() {}\n", "tests/fixtures/data.txt": "x\n"})
    rc, out = side(r, "test-commit")
    assert_refused(rc, out)


def test_a_folder_under_tests_holding_a_go_test_is_left_to_ci(repo):
    declare(repo, "tests/go", {"tests/go/e2e_test.go": GO_TEST})
    rc, out = side(repo, "test-commit")
    assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
    assert "acceptance-check: not a test place this checker knows, left to CI: tests/go" in out, out
    assert "acceptance-check: not approvable" not in out, out
