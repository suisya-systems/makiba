"""Acceptance test for Issue 2272: under `scripts/acceptance-check.sh --side`, the run makibad makes
before it pushes, a declared test in a place the checker cannot classify (anything other than a
Cargo `tests/<name>.rs` or `tests/<name>/main.rs`, or a pytest `tests/**/test_*.py`; a file under
`tests/` outside `tests/common/` and `tests/fixtures/` that is not one of them) is unjudged and left
to CI: the last line is `ACCEPTANCE: unjudged`, exit 3, and the line before it names the paths. It
is never a refusal on its own. A judged failure, a rule 2 failure, a declaration of helpers alone,
and a kept path that is not an existing regular file are still refused. The main mode is unchanged.

Each case builds a scratch repository as tests/test_acceptance_check.py does, with a Go package
(`pkg/a.go`, `pkg/b.go`) added to its base."""

import subprocess

import pytest

from test_acceptance_check import ENV, Repo, last
from test_acceptance_side_2001 import PASSES_AT_BASE, main_mode, side

GO_TEST = 'package a\n\nimport "testing"\n\nfunc TestA(t *testing.T) {}\n'
LEFT = "acceptance-check: not a test place this checker knows, left to CI: "


def pytest_here():
    return (
        subprocess.run(
            ["python3", "-c", "import _pytest.config.findpaths"],
            env=ENV,
            check=False,
            capture_output=True,
        ).returncode
        == 0
    )


def on_base(repo, rel, text):
    """A commit of `rel` on main, which the branch then holds (a fast-forward)."""
    repo.main_commit(rel, text)
    repo.g("merge", "-q", "--ff-only", "main")


@pytest.fixture
def repo(tmp_path):
    r = Repo(tmp_path / "r")
    on_base(r, "go.mod", "module example.com/a\n")
    on_base(r, "pkg/a.go", "package a\n")
    on_base(r, "pkg/b.go", "package a\n")
    return r


def commit(repo, msg_trailers, *paths):
    for p in paths:
        repo.g("add", p)
    repo.g("commit", "-q", "-m", f"test: declare\n\n{msg_trailers}Co-Authored-By: t <t@t>")


def go_test_commit(repo, rel="pkg/a_test.go"):
    repo.write(rel, GO_TEST)
    commit(repo, f"Acceptance-Test: {rel}\n", rel)


def assert_unjudged(rc, out, *named):
    assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
    assert "acceptance-check: not approvable" not in out, out
    left = [l for l in out.splitlines() if l.startswith(LEFT)]
    assert len(left) == 1, out
    for p in named:
        assert p in left[0], out
    lines = [l for l in out.splitlines() if l.startswith("acceptance-check: ")]
    assert lines[-1] == left[0], out


def assert_refused(rc, out, *words):
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: not approvable" in out, out
    for w in words:
        assert w in out, out


def test_a_go_test_on_the_test_commit_side_is_unjudged(repo):
    go_test_commit(repo)
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "pkg/a_test.go")


def test_the_main_mode_still_refuses_a_go_test(repo):
    go_test_commit(repo)
    rc, out = main_mode(repo)
    assert_refused(rc, out, "declared path pkg/a_test.go is not a test target")


def test_a_rule_2_failure_beside_a_go_test_is_still_refused(repo):
    repo.write("pkg/a_test.go", GO_TEST)
    repo.write("pkg/a.go", "package a\n\nfunc A() {}\n")
    commit(repo, "Acceptance-Test: pkg/a_test.go\n", "pkg/a_test.go", "pkg/a.go")
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "pkg/a.go")


def test_a_declaration_of_helpers_alone_is_still_refused(repo):
    repo.write("tests/common/mod.rs", "pub fn helper() {}\n")
    commit(repo, "Acceptance-Test: tests/common/mod.rs\n", "tests/common/mod.rs")
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "no declared path is a test target")


def test_a_go_test_on_the_head_side_is_unjudged(repo):
    go_test_commit(repo)
    repo.write("pkg/a.go", "package a\n\nfunc A() {}\n")
    repo.g("commit", "-q", "-am", "fix")
    rc, out = side(repo, "head")
    assert_unjudged(rc, out, "pkg/a_test.go")


def test_a_judged_failure_beside_a_go_test_is_still_refused(repo):
    if not pytest_here():
        pytest.skip("pytest is not importable here")
    repo.write("pkg/a_test.go", GO_TEST)
    repo.write("tests/test_ok.py", PASSES_AT_BASE)
    commit(
        repo,
        "Acceptance-Test: pkg/a_test.go\nAcceptance-Test: tests/test_ok.py\n",
        "pkg/a_test.go",
        "tests/test_ok.py",
    )
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "tests/test_ok.py passes at the test commit")


def test_an_existing_go_test_kept_beside_a_go_test_is_unjudged(repo):
    on_base(repo, "pkg/old_test.go", GO_TEST)
    repo.write("pkg/a_test.go", GO_TEST)
    repo.write("pkg/old_test.go", GO_TEST + "\nfunc TestOld(t *testing.T) {}\n")
    commit(
        repo,
        "Acceptance-Test: pkg/a_test.go\nAcceptance-Kept: pkg/old_test.go\n",
        "pkg/a_test.go",
        "pkg/old_test.go",
    )
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "pkg/a_test.go", "pkg/old_test.go")


def test_a_new_go_file_kept_is_still_refused(repo):
    repo.write("pkg/a_test.go", GO_TEST)
    repo.write("pkg/new_test.go", GO_TEST)
    commit(
        repo,
        "Acceptance-Test: pkg/a_test.go\nAcceptance-Kept: pkg/new_test.go\n",
        "pkg/a_test.go",
        "pkg/new_test.go",
    )
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "kept path pkg/new_test.go is not an existing test")


def test_a_kept_link_is_still_refused(repo):
    repo.g("checkout", "-q", "main")
    (repo.path / "pkg" / "link_test.go").symlink_to("a.go")
    repo.g("add", "pkg/link_test.go")
    repo.g("commit", "-q", "-m", "main: link")
    repo.base = repo.rev("HEAD")
    repo.g("checkout", "-q", "feat/x")
    repo.g("merge", "-q", "--ff-only", "main")
    (repo.path / "pkg" / "link_test.go").unlink()
    (repo.path / "pkg" / "link_test.go").symlink_to("b.go")
    repo.write("pkg/a_test.go", GO_TEST)
    commit(
        repo,
        "Acceptance-Test: pkg/a_test.go\nAcceptance-Kept: pkg/link_test.go\n",
        "pkg/a_test.go",
        "pkg/link_test.go",
    )
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "kept path pkg/link_test.go is not a test target file at the test commit")


def test_a_go_test_under_tests_is_unjudged(repo):
    go_test_commit(repo, "tests/e2e_test.go")
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "tests/e2e_test.go")


def test_an_existing_go_test_under_tests_kept_is_unjudged(repo):
    on_base(repo, "tests/old_test.go", GO_TEST)
    repo.write("pkg/a_test.go", GO_TEST)
    repo.write("tests/old_test.go", GO_TEST + "\nfunc TestOld(t *testing.T) {}\n")
    commit(
        repo,
        "Acceptance-Test: pkg/a_test.go\nAcceptance-Kept: tests/old_test.go\n",
        "pkg/a_test.go",
        "tests/old_test.go",
    )
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "pkg/a_test.go", "tests/old_test.go")


def test_a_go_test_under_tests_beside_a_judged_target_is_unjudged_not_passed(repo):
    if not pytest_here():
        pytest.skip("pytest is not importable here")
    repo.add_test("tests/test_flag.py")
    repo.write("tests/e2e_test.go", GO_TEST)
    commit(
        repo,
        "Acceptance-Test: tests/test_flag.py\nAcceptance-Test: tests/e2e_test.go\n",
        "tests/test_flag.py",
        "tests/e2e_test.go",
    )
    rc, out = side(repo, "test-commit")
    assert "tests/test_flag.py fails at the test commit (expected)" in out, out
    assert_unjudged(rc, out, "tests/e2e_test.go")
