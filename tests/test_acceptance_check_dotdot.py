"""Acceptance test for Issue 995: scripts/acceptance-check.sh refuses a declared path that has a
`..` segment or that leads outside the tree through a symbolic link, in the main mode and in
`--scope`, before it reads anything at that path. Each case builds a scratch repository as
tests/test_acceptance_check.py does."""

import os

import pytest

from test_acceptance_check import Repo, last
from test_acceptance_scope import scope_head


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def outside_test(tmp_path):
    """A test file outside every worktree, which passes at every commit."""
    f = tmp_path / "outside" / "test_out.py"
    f.parent.mkdir()
    f.write_text("def test_out():\n    pass\n", encoding="utf-8")
    return f


def declare_with_dotdot(repo):
    # tests/../tests/test_new.py names the declared test itself: it stays inside the tree.
    repo.add_test("tests/test_new.py")
    repo.g("add", "tests/test_new.py")
    repo.test_commit("tests/test_new.py", "tests/../tests/test_new.py")


def declare_with_link(repo, target, link="tests/test_link.py", *declared):
    repo.add_test("tests/test_new.py")
    os.symlink(target, repo.path / link)
    repo.g("add", "tests/test_new.py", link)
    repo.test_commit("tests/test_new.py", *(declared or (link,)))


def assert_refused(repo, path, words):
    rc, out = repo.check()
    assert rc == 1 and last(out) == "ACCEPTANCE: fail", out
    assert f"acceptance-check: declared path {path} {words}" in out.splitlines(), out


def assert_scope_full(repo, path, words):
    rc, out, err = scope_head(repo)
    assert rc == 0, (out, err)
    assert out.splitlines() == [f"full: declared path {path} {words}"], (out, err)


def test_dotdot_segment_is_refused(repo):
    declare_with_dotdot(repo)
    repo.fix()
    assert_refused(repo, "tests/../tests/test_new.py", "has a .. segment")


def test_dotdot_segment_is_refused_by_scope(repo):
    declare_with_dotdot(repo)
    assert_scope_full(repo, "tests/../tests/test_new.py", "has a .. segment")


def test_link_to_a_file_outside_is_refused(repo, tmp_path):
    declare_with_link(repo, str(outside_test(tmp_path)))
    repo.fix()
    assert_refused(repo, "tests/test_link.py", "leads outside the tree")


def test_link_to_a_file_outside_is_refused_by_scope(repo, tmp_path):
    declare_with_link(repo, str(outside_test(tmp_path)))
    assert_scope_full(repo, "tests/test_link.py", "leads outside the tree")


def test_link_to_a_folder_outside_is_refused_by_scope(repo, tmp_path):
    outside_test(tmp_path)
    # The link itself is declared after the path through it, so that the test commit may add it.
    declare_with_link(repo, str(tmp_path / "outside"), "tests/out", "tests/out/test_out.py", "tests/out")
    assert_scope_full(repo, "tests/out/test_out.py", "leads outside the tree")


def test_link_inside_the_tree_is_kept(repo):
    """A link that stays in the tree is judged as before: a test target."""
    repo.add_test("tests/test_new.py")
    os.symlink("test_new.py", repo.path / "tests" / "test_link.py")
    repo.g("add", "tests/test_new.py", "tests/test_link.py")
    repo.test_commit("tests/test_new.py", "tests/test_link.py")
    rc, out, err = scope_head(repo)
    assert rc == 0, (out, err)
    assert out.splitlines() == [
        f"test-commit {repo.rev('HEAD')}",
        "py tests/test_new.py",
        "py tests/test_link.py",
    ], (out, err)


def declare_folder_with_outside_main(repo, tmp_path):
    """A Cargo folder target tests/answer/ whose main.rs links to a file outside."""
    f = tmp_path / "outside_main.rs"
    f.write_text("#[test]\nfn answer() {}\n", encoding="utf-8")
    (repo.path / "tests" / "answer").mkdir(parents=True)
    os.symlink(str(f), repo.path / "tests" / "answer" / "main.rs")
    repo.g("add", "tests/answer/main.rs")
    repo.test_commit("tests/answer")


def test_folder_target_whose_main_rs_leads_outside_is_refused(repo, tmp_path):
    declare_folder_with_outside_main(repo, tmp_path)
    repo.fix()
    assert_refused(repo, "tests/answer/main.rs", "leads outside the tree")


def test_folder_target_whose_main_rs_leads_outside_is_refused_by_scope(repo, tmp_path):
    declare_folder_with_outside_main(repo, tmp_path)
    assert_scope_full(repo, "tests/answer/main.rs", "leads outside the tree")


def test_declared_test_made_a_link_outside_after_the_test_commit_is_never_run(repo, tmp_path):
    """The test commit declares a real test; a later commit replaces it with a link to a test
    outside that leaves a mark when it is collected. The check fails, not approvably, and runs
    nothing."""
    mark = tmp_path / "ran"
    f = tmp_path / "outside" / "test_out.py"
    f.parent.mkdir()
    f.write_text(
        f"import pathlib\npathlib.Path({str(mark)!r}).touch()\n\ndef test_out():\n    pass\n",
        encoding="utf-8",
    )
    repo.declare("tests/test_new.py")
    (repo.path / "tests" / "test_new.py").unlink()
    os.symlink(str(f), repo.path / "tests" / "test_new.py")
    repo.g("add", "tests/test_new.py")
    repo.g("commit", "-q", "-m", "link")
    rc, out = repo.check()
    assert rc == 1 and last(out) == "ACCEPTANCE: fail", out
    lines = out.splitlines()
    assert (
        f"acceptance-check: declared path tests/test_new.py leads outside the tree at head "
        f"{repo.rev('HEAD')}" in lines
    ), out
    assert "acceptance-check: not approvable" in lines, out
    assert not mark.exists(), out


def outside_marking_test(tmp_path):
    """A test outside every worktree that leaves a mark file when it is collected."""
    mark = tmp_path / "ran"
    f = tmp_path / "outside" / "test_out.py"
    f.parent.mkdir()
    f.write_text(
        f"import pathlib\npathlib.Path({str(mark)!r}).touch()\n\ndef test_out():\n    pass\n",
        encoding="utf-8",
    )
    return f, mark


def test_declared_test_made_a_folder_of_links_after_the_test_commit_is_never_run(repo, tmp_path):
    """A later commit replaces the declared test file with a folder holding a link to a test
    outside, which pytest's folder collection would follow. The check fails, not approvably, and
    runs nothing."""
    f, mark = outside_marking_test(tmp_path)
    repo.declare("tests/test_new.py")
    repo.g("rm", "-q", "tests/test_new.py")
    (repo.path / "tests" / "test_new.py").mkdir()
    os.symlink(str(f), repo.path / "tests" / "test_new.py" / "test_out.py")
    repo.g("add", "tests/test_new.py/test_out.py")
    repo.g("commit", "-q", "-m", "folder")
    rc, out = repo.check()
    assert rc == 1 and last(out) == "ACCEPTANCE: fail", out
    lines = out.splitlines()
    assert (
        f"acceptance-check: declared path tests/test_new.py is not a file at head "
        f"{repo.rev('HEAD')}" in lines
    ), out
    assert "acceptance-check: not approvable" in lines, out
    assert not mark.exists(), out


def test_base_helper_that_turns_a_declared_folder_into_a_link_outside_runs_nothing(repo, tmp_path):
    """The base, after the test commit's parent, turns the folder of a declared test into a link
    to a folder outside (a test helper by the checker's rule). The base-helpers step must run
    nothing outside: it records the helpers as not shown."""
    f, mark = outside_marking_test(tmp_path)
    (tmp_path / "outside" / "test_a.py").write_text(f.read_text(encoding="utf-8"), encoding="utf-8")
    repo.add_test("tests/sub/test_a.py")
    repo.g("add", "tests/sub/test_a.py")
    repo.test_commit("tests/sub/test_a.py")
    repo.fix()
    repo.g("checkout", "-q", "main")
    os.symlink(str(tmp_path / "outside"), repo.path / "tests" / "sub")
    repo.g("add", "tests/sub")
    repo.g("commit", "-q", "-m", "main: tests/sub")
    repo.base = repo.rev("HEAD")
    repo.g("checkout", "-q", "-f", "feat/x")
    rc, out = repo.check()
    assert f"acceptance-check: base helpers not shown {repo.base}" in out.splitlines(), out
    assert not mark.exists(), out
