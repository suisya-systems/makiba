"""Acceptance test for `scripts/acceptance-check.sh --side test-commit|head BASE HEAD` (Issue 2001):
the main mode's judgement with only one side of rule 3 run, which makibad runs before it pushes a
head of a branch with a test commit. A failure of the environment rather than of a test (a Cargo
run that stopped before any test ran, a pytest internal or usage error) ends with
`ACCEPTANCE: unjudged`, exit 3, unless a judged failure was found too; the main mode is unchanged.

Each case builds a scratch repository as tests/test_acceptance_check.py does. The Cargo cases put
a stand-in `cargo` first on PATH, whose answer FAKE_CARGO chooses: `env` (it stops before any test
runs, as an offline fetch does), `zero` (it runs no test and succeeds), `fail` (one test fails)."""

import os
import stat
import subprocess

import pytest

from test_acceptance_check import ENV, SCRIPT, Repo, last

PASSES_AT_BASE = "from lib import answer\n\n\ndef test_answer():\n    assert answer() == 1\n"
RS_TEST = "#[test]\nfn answer() {\n    assert_eq!(makiba::answer(), 2);\n}\n"

FAKE_CARGO = """#!/bin/sh
case "$FAKE_CARGO" in
  env)
    echo "error: failed to download from \\`https://index.crates.io/\\`"
    exit 101 ;;
esac
[ "$1" = fetch ] && exit 0
case "$FAKE_CARGO" in
  zero)
    printf 'running 0 tests\\n\\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\\n'
    exit 0 ;;
  fail)
    printf 'running 1 test\\ntest answer ... FAILED\\n\\ntest result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\\n'
    exit 101 ;;
esac
echo "unexpected FAKE_CARGO=$FAKE_CARGO" >&2
exit 2
"""


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def side(repo, which, head=None, **env):
    r = subprocess.run(
        ["bash", str(SCRIPT), "--side", which, repo.base, head or repo.rev("HEAD")],
        cwd=repo.path,
        env={**ENV, **env},
        check=False,
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout + r.stderr


def main_mode(repo, **env):
    r = subprocess.run(
        ["bash", str(SCRIPT), repo.base, repo.rev("HEAD")],
        cwd=repo.path,
        env={**ENV, **env},
        check=False,
        capture_output=True,
        text=True,
    )
    return r.returncode, r.stdout + r.stderr


def fake_cargo(tmp_path, mode):
    """PATH and FAKE_CARGO for a stand-in cargo answering `mode`."""
    bin_dir = tmp_path / "fake-bin"
    bin_dir.mkdir(exist_ok=True)
    cargo = bin_dir / "cargo"
    cargo.write_text(FAKE_CARGO, encoding="utf-8")
    cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR)
    return {"PATH": f"{bin_dir}{os.pathsep}{ENV.get('PATH', '')}", "FAKE_CARGO": mode}


def declare_rs(repo, rel="tests/answer.rs"):
    repo.declare_rs(rel, RS_TEST)


# --- the test-commit side -------------------------------------------------------------------------


def test_a_declared_test_that_passes_at_the_test_commit_is_refused(repo):
    repo.write("tests/test_already.py", PASSES_AT_BASE)
    repo.g("add", "tests/test_already.py")
    repo.test_commit("tests/test_already.py")
    rc, out = side(repo, "test-commit")
    assert rc == 1, out
    assert "acceptance-check: tests/test_already.py passes at the test commit" in out, out
    assert "acceptance-check: not approvable" in out, out
    assert last(out) == "ACCEPTANCE: fail", out


def test_a_declared_test_that_fails_at_the_test_commit_passes_without_a_fix(repo):
    repo.declare("tests/test_new.py")
    rc, out = side(repo, "test-commit")
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    assert "fails at the test commit (expected)" in out, out
    assert "at head" not in out, out


def test_the_test_commit_side_judges_only_the_test_commit_of_a_later_head(repo):
    """At a head past the test commit, nothing is run at head: a fix that does not make the
    declared test pass is not this side's question."""
    repo.declare("tests/test_new.py")
    repo.write("lib.py", "def answer():\n    return 3\n")
    repo.g("commit", "-q", "-am", "not a fix")
    rc, out = side(repo, "test-commit")
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out


# --- the head side --------------------------------------------------------------------------------


def test_a_declared_test_that_fails_at_head_is_refused(repo):
    repo.declare("tests/test_new.py")
    repo.write("lib.py", "def answer():\n    return 3\n")
    repo.g("commit", "-q", "-am", "not a fix")
    rc, out = side(repo, "head")
    assert rc == 1, out
    assert "acceptance-check: tests/test_new.py fails at head" in out, out
    assert "acceptance-check: not approvable" in out, out
    assert last(out) == "ACCEPTANCE: fail", out


def test_a_declared_test_that_passes_at_head_passes(repo):
    repo.declare("tests/test_new.py")
    repo.fix()
    rc, out = side(repo, "head")
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    assert "tests/test_new.py passes at head" in out, out
    assert "at the test commit (expected)" not in out, out


def test_the_head_side_does_not_run_the_test_commit(repo):
    """A declared test that (wrongly) passes at the test commit is not the head side's question:
    the test commit was judged before it was pushed and can no longer change."""
    repo.write("tests/test_already.py", PASSES_AT_BASE)
    repo.g("add", "tests/test_already.py")
    repo.test_commit("tests/test_already.py")
    repo.write("README", "x\n")
    repo.g("add", "README")
    repo.g("commit", "-q", "-m", "docs")
    rc, out = side(repo, "head")
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out


def test_the_head_side_still_holds_rule_4(repo):
    repo.declare("tests/test_new.py")
    repo.write(".github/trust-paths", "src/\n")
    repo.write("lib.py", "def answer():\n    return 2\n")
    repo.g("add", "-A")
    repo.g("commit", "-q", "-m", "fix and workflow")
    rc, out = side(repo, "head")
    assert rc == 1, out
    assert ".github/trust-paths changed after the test commit" in out, out
    assert "acceptance-check: not approvable" in out, out


# --- the environment ------------------------------------------------------------------------------


def test_cargo_stopped_before_any_test_at_head_is_unjudged(repo, tmp_path):
    declare_rs(repo)
    repo.fix()
    rc, out = side(repo, "head", **fake_cargo(tmp_path, "env"))
    assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
    assert "acceptance-check: could not run tests/answer.rs at head" in out, out
    assert "not approvable" not in out, out


def test_cargo_stopped_before_any_test_at_the_test_commit_is_unjudged(repo, tmp_path):
    declare_rs(repo)
    rc, out = side(repo, "test-commit", **fake_cargo(tmp_path, "env"))
    assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
    assert "acceptance-check: could not run tests/answer.rs at the test commit" in out, out


def test_cargo_stopped_before_a_kept_test_at_the_test_commit_is_unjudged(repo, tmp_path):
    repo.main_commit("tests/answer.rs", RS_TEST)
    repo.g("reset", "-q", "--hard", "main")
    repo.write("tests/answer.rs", RS_TEST + "// kept edit\n")
    repo.add_test("tests/test_new.py")
    repo.g("add", "tests/answer.rs", "tests/test_new.py")
    repo.g(
        "commit",
        "-q",
        "-m",
        "test: declare\n\nAcceptance-Test: tests/test_new.py\nAcceptance-Kept: tests/answer.rs\n"
        "Co-Authored-By: t <t@t>",
    )
    rc, out = side(repo, "test-commit", **fake_cargo(tmp_path, "env"))
    assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
    assert "tests/test_new.py fails at the test commit (expected)" in out, out
    assert "acceptance-check: could not run tests/answer.rs (kept) at the test commit" in out, out
    assert "declared Acceptance-Kept but fails" not in out, out


def test_a_successful_run_of_no_test_at_head_is_judged(repo, tmp_path):
    declare_rs(repo)
    repo.fix()
    rc, out = side(repo, "head", **fake_cargo(tmp_path, "zero"))
    assert rc == 1, out
    assert "acceptance-check: tests/answer.rs runs no test at head" in out, out
    assert last(out) == "ACCEPTANCE: fail", out


def test_a_run_whose_test_fails_at_head_is_judged(repo, tmp_path):
    declare_rs(repo)
    repo.fix()
    rc, out = side(repo, "head", **fake_cargo(tmp_path, "fail"))
    assert rc == 1, out
    assert "acceptance-check: tests/answer.rs fails at head" in out, out
    assert last(out) == "ACCEPTANCE: fail", out


def test_a_judged_failure_beside_an_unjudged_target_fails(repo, tmp_path):
    repo.write("tests/answer.rs", RS_TEST)
    repo.write("tests/test_already.py", PASSES_AT_BASE)
    repo.g("add", "tests/answer.rs", "tests/test_already.py")
    repo.test_commit("tests/answer.rs", "tests/test_already.py")
    rc, out = side(repo, "test-commit", **fake_cargo(tmp_path, "env"))
    assert rc == 1, out
    assert "could not run tests/answer.rs at the test commit" in out, out
    assert "tests/test_already.py passes at the test commit" in out, out
    assert last(out) == "ACCEPTANCE: fail", out


def test_the_main_mode_keeps_an_environment_failure_a_failure(repo, tmp_path):
    declare_rs(repo)
    repo.fix()
    rc, out = main_mode(repo, **fake_cargo(tmp_path, "env"))
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: not approvable" in out, out
    assert "unjudged" not in out, out


def test_side_takes_only_its_two_values(repo):
    repo.declare("tests/test_new.py")
    rc, out = side(repo, "both")
    assert rc == 2, out
    assert "usage: acceptance-check.sh --side test-commit|head" in out, out
