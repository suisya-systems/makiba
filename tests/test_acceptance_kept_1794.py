"""Acceptance test for Issue 1794: an approved edit of an existing test that keeps it passing at
the test commit is declared `Acceptance-Kept: <path>`, not `Acceptance-Test`. The acceptance check
runs a kept test at the test commit and at head and wants it to pass at both; it never counts as
the proof of the change, which is still an `Acceptance-Test` target that fails at the test commit
and passes at head. A kept test is protected after the test commit like a declared one, and the
rule of what a test commit may change (`--test-commit`, run by makibad's push and the merge gate)
takes it as declared. Each case builds the scratch repository of tests/test_acceptance_check.py,
with an existing test tests/test_old.py on the base that passes there."""

import os
import subprocess

import pytest

from test_acceptance_check import ENV, RS_BODY, SCRIPT, Repo, last

# An existing test on the base: it passes whatever lib.py answers (1 before the fix, 2 after).
OLD = (
    "from lib import answer\n\n\n"
    "def test_old():\n"
    "    assert answer() >= 1\n\n\n"
    "# a\n# b\n# c\n# d\n# e\n\n\n"
    "def test_tail():\n"
    "    assert answer() > 0\n"
)


def old_with(extra: str) -> str:
    """OLD with one more assertion in test_old."""
    return OLD.replace("    assert answer() >= 1\n", f"    assert answer() >= 1\n    {extra}\n")


# The approved edit of the #1771 kind: it adds a check the old code passes too.
KEPT_EDIT = old_with("assert answer() < 10")


@pytest.fixture
def repo(tmp_path):
    r = Repo(tmp_path / "r")
    r.main_commit("tests/test_old.py", OLD)
    r.g("merge", "-q", "--ff-only", "main")
    return r


def make_test_commit(repo, files, proof=(), kept=()):
    """Write and stage `files`, then commit them with one trailer line per proof and kept path."""
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", "--", rel)
    trailers = "".join(f"Acceptance-Test: {p}\n" for p in proof)
    trailers += "".join(f"Acceptance-Kept: {p}\n" for p in kept)
    repo.g("commit", "-q", "-m", f"test: declare\n\n{trailers}Co-Authored-By: t <t@t>")


def proof_and_kept(repo, kept_text=KEPT_EDIT):
    """The usual test commit: a new proof test and the kept edit of tests/test_old.py."""
    repo.add_test("tests/test_new.py")
    repo.g("add", "tests/test_new.py")
    make_test_commit(repo, {"tests/test_old.py": kept_text}, ["tests/test_new.py"], ["tests/test_old.py"])


def not_approvable(out):
    return "acceptance-check: not approvable" in out.splitlines()


def test_a_kept_test_that_passes_before_and_after_is_approvable(repo):
    proof_and_kept(repo)
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    assert "acceptance-check: tests/test_new.py fails at the test commit (expected)" in out, out
    assert "acceptance-check: tests/test_old.py passes at head" in out, out


def test_a_proof_test_that_passes_at_the_test_commit_is_not(repo):
    """Today's rule, kept: the proof must fail before the fix, whatever is kept beside it."""
    repo.write("tests/test_new.py", "from lib import answer\n\n\ndef test_answer():\n    assert answer() >= 1\n")
    repo.g("add", "tests/test_new.py")
    make_test_commit(repo, {"tests/test_old.py": KEPT_EDIT}, ["tests/test_new.py"], ["tests/test_old.py"])
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "tests/test_new.py passes at the test commit" in out, out
    assert not_approvable(out), out


def test_a_kept_test_that_fails_at_head_is_not(repo):
    proof_and_kept(repo, old_with("assert answer() == 1"))
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert f"acceptance-check: tests/test_old.py fails at head {repo.rev('HEAD')}:" in out, out
    assert not_approvable(out), out


def test_a_kept_test_that_fails_at_the_test_commit_is_refused(repo):
    """A test that fails before the fix proves the change: it is declared Acceptance-Test."""
    proof_and_kept(repo, old_with("assert answer() == 2"))
    first = repo.rev("HEAD")
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert (
        f"acceptance-check: tests/test_old.py is declared Acceptance-Kept but fails at the test "
        f"commit {first}" in out
    ), out
    assert not_approvable(out), out


def test_only_kept_tests_and_no_proof_fails(repo):
    make_test_commit(repo, {"tests/test_old.py": KEPT_EDIT}, kept=["tests/test_old.py"])
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "declares only Acceptance-Kept" in out, out
    assert not_approvable(out), out


def test_a_helper_as_proof_beside_a_kept_test_fails(repo):
    """A kept target does not count as the test target the proof must hold."""
    make_test_commit(
        repo,
        {"tests/fixtures/data.txt": "x\n", "tests/test_old.py": KEPT_EDIT},
        ["tests/fixtures/data.txt"],
        ["tests/test_old.py"],
    )
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "no declared path is a test target" in out, out
    assert not_approvable(out), out


def test_a_kept_test_changed_after_the_test_commit_is_only_approvable(repo):
    """Not weakened: what the test commit held stays, unless the person approves the change."""
    proof_and_kept(repo)
    repo.fix()
    repo.write("tests/test_old.py", OLD)
    repo.g("commit", "-q", "-am", "weaken")
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: approvable changed tests/test_old.py" in out.splitlines(), out
    assert not not_approvable(out), out


def test_a_kept_path_the_base_does_not_hold_is_refused(repo):
    """Kept is for an existing test: a new test that passes before the fix proves nothing."""
    repo.add_test("tests/test_new.py")
    repo.g("add", "tests/test_new.py")
    make_test_commit(
        repo,
        {"tests/test_brand.py": OLD},
        ["tests/test_new.py"],
        ["tests/test_brand.py"],
    )
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "tests/test_brand.py" in out and "not an existing test" in out, out
    assert not_approvable(out), out


def test_a_kept_test_linked_outside_the_tree_at_head_is_not_run(repo, tmp_path):
    mark = tmp_path / "ran"
    f = tmp_path / "outside" / "test_out.py"
    f.parent.mkdir()
    f.write_text(
        f"import pathlib\npathlib.Path({str(mark)!r}).touch()\n\ndef test_out():\n    pass\n",
        encoding="utf-8",
    )
    proof_and_kept(repo)
    repo.fix()
    (repo.path / "tests" / "test_old.py").unlink()
    os.symlink(str(f), repo.path / "tests" / "test_old.py")
    repo.g("add", "tests/test_old.py")
    repo.g("commit", "-q", "-m", "link")
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert (
        f"acceptance-check: declared path tests/test_old.py leads outside the tree at head "
        f"{repo.rev('HEAD')}" in out.splitlines()
    ), out
    assert not_approvable(out), out
    assert not mark.exists(), out


def test_a_clean_base_merge_into_a_kept_test_is_no_change_of_the_branch(repo):
    """The exception every declared test has: main's own landed change, merged in cleanly."""
    proof_and_kept(repo)
    repo.fix()
    repo.main_commit("tests/test_old.py", OLD.replace("assert answer() > 0", "assert answer() > -1"))
    repo.g("merge", "-q", "--no-ff", "-m", "merge main", "main")
    rc, out = repo.check()
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    assert "acceptance-check: tests/test_old.py passes at head" in out, out


def commit_rule(repo):
    r = subprocess.run(
        ["bash", str(SCRIPT), "--test-commit", repo.rev("HEAD")],
        cwd=repo.path,
        env=ENV,
        check=False,
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout


def test_the_test_commit_rule_takes_a_kept_edit_as_declared(repo):
    """What makibad's push (Issue 1490) and the merge gate run."""
    proof_and_kept(repo)
    assert commit_rule(repo) == (0, "")


def test_the_test_commit_rule_still_refuses_an_undeclared_edit(repo):
    repo.add_test("tests/test_new.py")
    repo.g("add", "tests/test_new.py")
    make_test_commit(repo, {"tests/test_old.py": KEPT_EDIT}, ["tests/test_new.py"])
    assert commit_rule(repo) == (1, "tests/test_old.py\n")


def test_a_kept_cargo_test_that_passes_before_and_after_is_approvable(repo):
    old_rs = "#[test]\nfn answer_is_positive() {\n    assert!(makiba::answer() >= 1);\n}\n"
    repo.main_commit("tests/old.rs", old_rs)
    repo.g("merge", "-q", "--ff-only", "main")
    repo.write("tests/new.rs", RS_BODY)
    repo.g("add", "tests/new.rs")
    kept = old_rs.replace("    assert!(makiba::answer() >= 1);\n", "    assert!(makiba::answer() >= 1);\n    assert!(makiba::answer() < 10);\n")
    make_test_commit(repo, {"tests/old.rs": kept}, ["tests/new.rs"], ["tests/old.rs"])
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    assert "acceptance-check: tests/old.rs passes at head" in out, out
