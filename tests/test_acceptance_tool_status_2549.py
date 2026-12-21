"""A run is not judged from what a failed tool printed (Issue 2549).

Each tool here prints all it should and then exits 2. The branch is one the checker passes, so the
only thing against it is the tool's status. test_acceptance_bash32_2549.py holds the branches that
are refused."""

import shutil

import pytest

from test_acceptance_bash32_2549 import on_linux, run, stand_ins
from test_acceptance_check import RS_BODY, Repo, last

# It fails only where it reads Cargo's output, so nothing before that stops the run first.
FAILS = {
    "grep": 'case "$*" in "^test result: "*)',
    "sed": 'case "$*" in *"s/^running "*)',
}


def fails_after_printing(folder, tool):
    real = shutil.which(tool)
    return stand_ins(folder, {tool: f'{FAILS[tool]} {real} "$@"; exit 2 ;; esac'})


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


@on_linux
@pytest.mark.parametrize("tool", FAILS)
def test_a_cargo_pass_is_not_read_from_a_failed_tool(repo, tmp_path, tool):
    repo.declare_rs("tests/a.rs", RS_BODY)
    repo.fix()
    args = (repo.base, repo.rev("HEAD"))
    rc, out, err = run(repo, *args)
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out + err
    rc, out, err = run(repo, *args, env=fails_after_printing(tmp_path / "fails", tool))
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out + err
    assert "could not read what Cargo printed for tests/a.rs at the test commit" in out
    assert "could not read what Cargo printed for tests/a.rs at head" in out


@on_linux
@pytest.mark.parametrize("tool", FAILS)
def test_neither_side_is_read_from_a_failed_tool(repo, tmp_path, tool):
    """What makibad runs before a push: each side alone."""
    repo.declare_rs("tests/a.rs", RS_BODY)
    first = repo.rev("HEAD")
    repo.fix()
    env = fails_after_printing(tmp_path / "fails", tool)
    for side, head in (("test-commit", first), ("head", repo.rev("HEAD"))):
        args = ("--side", side, repo.base, head)
        rc, out, err = run(repo, *args)
        assert rc == 0, (side, out + err)
        rc, out, err = run(repo, *args, env=env)
        assert rc != 0 and "could not read" in out, (side, out + err)


@on_linux
def test_a_projects_pytest_config_does_not_hang_on_a_tool(repo, tmp_path):
    """The config file's folder is found by the shell: with a `dirname` that fails, the config would
    be taken for one outside the tree and the run would silently get an empty one."""
    repo.main_commit("pytest.ini", "[pytest]\npython_functions = check_*\n")
    repo.g("rebase", "-q", "main")
    repo.write("tests/test_a.py", "from lib import answer\n\n\ndef check_it():\n    assert answer() == 2\n")
    repo.g("add", "tests/test_a.py")
    repo.test_commit("tests/test_a.py")
    repo.fix()
    env = stand_ins(tmp_path / "fails", {"dirname": "exit 1"})
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"), env=env)
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out + err
