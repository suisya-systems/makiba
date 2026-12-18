"""Acceptance test for Issue 2272: under `scripts/acceptance-check.sh --side`, the run makibad makes
before it pushes, a declared test in a place the checker cannot run (since Issue 2308: anything
other than a Cargo `tests/<name>.rs` or `tests/<name>/main.rs`, a pytest `tests/**/test_*.py`, a Go
`*_test.go` in a module or a Vitest or Jest test in a package; a Ruby `spec/a_spec.rb`, a Python
`tests/e2e_test.py` pytest is not given) is unjudged and left to CI: the last line is
`ACCEPTANCE: unjudged`, exit 3, and the line before it names the paths. It is never a refusal on
its own. A judged failure, a rule 2 failure, a declaration of helpers alone, and a kept path that is
not an existing regular file are still refused. The main mode is unchanged.

Each case builds a scratch repository as tests/test_acceptance_check.py does, with a Ruby library
(`lib/a.rb`, `lib/b.rb`) added to its base. Issue 2308 moved these cases from Go, which the checker
now runs, to tests it still cannot run; every case and verdict is as it was."""

import subprocess

import pytest

from test_acceptance_check import ENV, Repo, last
from test_acceptance_side_2001 import PASSES_AT_BASE, main_mode, side

RB_TEST = 'describe "a" do\n  it "works" do\n  end\nend\n'
PY_TEST = "def test_e2e():\n    pass\n"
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
    on_base(r, "Gemfile", 'source "https://rubygems.org"\n')
    on_base(r, "lib/a.rb", "module A\nend\n")
    on_base(r, "lib/b.rb", "module B\nend\n")
    return r


def commit(repo, msg_trailers, *paths):
    for p in paths:
        repo.g("add", p)
    repo.g("commit", "-q", "-m", f"test: declare\n\n{msg_trailers}Co-Authored-By: t <t@t>")


def spec_test_commit(repo, rel="spec/a_spec.rb", text=RB_TEST):
    repo.write(rel, text)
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


def test_a_ruby_spec_on_the_test_commit_side_is_unjudged(repo):
    spec_test_commit(repo)
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "spec/a_spec.rb")


def test_the_main_mode_still_refuses_a_ruby_spec(repo):
    spec_test_commit(repo)
    rc, out = main_mode(repo)
    assert_refused(rc, out, "declared path spec/a_spec.rb is not a test target")


def test_a_rule_2_failure_beside_a_ruby_spec_is_still_refused(repo):
    repo.write("spec/a_spec.rb", RB_TEST)
    repo.write("lib/a.rb", "module A\n  def self.a; end\nend\n")
    commit(repo, "Acceptance-Test: spec/a_spec.rb\n", "spec/a_spec.rb", "lib/a.rb")
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "lib/a.rb")


def test_a_declaration_of_helpers_alone_is_still_refused(repo):
    repo.write("tests/common/mod.rs", "pub fn helper() {}\n")
    commit(repo, "Acceptance-Test: tests/common/mod.rs\n", "tests/common/mod.rs")
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "no declared path is a test target")


def test_a_ruby_spec_on_the_head_side_is_unjudged(repo):
    spec_test_commit(repo)
    repo.write("lib/a.rb", "module A\n  def self.a; end\nend\n")
    repo.g("commit", "-q", "-am", "fix")
    rc, out = side(repo, "head")
    assert_unjudged(rc, out, "spec/a_spec.rb")


def test_a_judged_failure_beside_a_ruby_spec_is_still_refused(repo):
    if not pytest_here():
        pytest.skip("pytest is not importable here")
    repo.write("spec/a_spec.rb", RB_TEST)
    repo.write("tests/test_ok.py", PASSES_AT_BASE)
    commit(
        repo,
        "Acceptance-Test: spec/a_spec.rb\nAcceptance-Test: tests/test_ok.py\n",
        "spec/a_spec.rb",
        "tests/test_ok.py",
    )
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "tests/test_ok.py passes at the test commit")


def test_an_existing_ruby_spec_kept_beside_a_ruby_spec_is_unjudged(repo):
    on_base(repo, "spec/old_spec.rb", RB_TEST)
    repo.write("spec/a_spec.rb", RB_TEST)
    repo.write("spec/old_spec.rb", RB_TEST + '\ndescribe "old" do\nend\n')
    commit(
        repo,
        "Acceptance-Test: spec/a_spec.rb\nAcceptance-Kept: spec/old_spec.rb\n",
        "spec/a_spec.rb",
        "spec/old_spec.rb",
    )
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "spec/a_spec.rb", "spec/old_spec.rb")


def test_a_new_ruby_file_kept_is_still_refused(repo):
    repo.write("spec/a_spec.rb", RB_TEST)
    repo.write("spec/new_spec.rb", RB_TEST)
    commit(
        repo,
        "Acceptance-Test: spec/a_spec.rb\nAcceptance-Kept: spec/new_spec.rb\n",
        "spec/a_spec.rb",
        "spec/new_spec.rb",
    )
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "kept path spec/new_spec.rb is not an existing test")


def test_a_kept_link_is_still_refused(repo):
    repo.g("checkout", "-q", "main")
    (repo.path / "spec").mkdir()
    (repo.path / "spec" / "link_spec.rb").symlink_to("../lib/a.rb")
    repo.g("add", "spec/link_spec.rb")
    repo.g("commit", "-q", "-m", "main: link")
    repo.base = repo.rev("HEAD")
    repo.g("checkout", "-q", "feat/x")
    repo.g("merge", "-q", "--ff-only", "main")
    (repo.path / "spec" / "link_spec.rb").unlink()
    (repo.path / "spec" / "link_spec.rb").symlink_to("../lib/b.rb")
    repo.write("spec/a_spec.rb", RB_TEST)
    commit(
        repo,
        "Acceptance-Test: spec/a_spec.rb\nAcceptance-Kept: spec/link_spec.rb\n",
        "spec/a_spec.rb",
        "spec/link_spec.rb",
    )
    rc, out = side(repo, "test-commit")
    assert_refused(rc, out, "kept path spec/link_spec.rb is not a test target file at the test commit")


def test_a_python_test_pytest_is_not_given_under_tests_is_unjudged(repo):
    spec_test_commit(repo, "tests/e2e_test.py", PY_TEST)
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "tests/e2e_test.py")


def test_an_existing_python_test_pytest_is_not_given_under_tests_kept_is_unjudged(repo):
    on_base(repo, "tests/old_test.py", PY_TEST)
    repo.write("spec/a_spec.rb", RB_TEST)
    repo.write("tests/old_test.py", PY_TEST + "\n\ndef test_old():\n    pass\n")
    commit(
        repo,
        "Acceptance-Test: spec/a_spec.rb\nAcceptance-Kept: tests/old_test.py\n",
        "spec/a_spec.rb",
        "tests/old_test.py",
    )
    rc, out = side(repo, "test-commit")
    assert_unjudged(rc, out, "spec/a_spec.rb", "tests/old_test.py")


def test_a_python_test_pytest_is_not_given_beside_a_judged_target_is_unjudged_not_passed(repo):
    if not pytest_here():
        pytest.skip("pytest is not importable here")
    repo.add_test("tests/test_flag.py")
    repo.write("tests/e2e_test.py", PY_TEST)
    commit(
        repo,
        "Acceptance-Test: tests/test_flag.py\nAcceptance-Test: tests/e2e_test.py\n",
        "tests/test_flag.py",
        "tests/e2e_test.py",
    )
    rc, out = side(repo, "test-commit")
    assert "tests/test_flag.py fails at the test commit (expected)" in out, out
    assert_unjudged(rc, out, "tests/e2e_test.py")
