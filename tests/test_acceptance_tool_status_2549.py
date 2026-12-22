"""A run is not judged from what a failed tool printed (Issue 2549).

Each tool here prints all it should and then exits 2. The branch is one the checker passes, so the
only thing against it is the tool's status. test_acceptance_bash32_2549.py holds the branches that
are refused. The last test fails every call of every tool in turn, so a new call whose status
nobody reads is found without being listed."""

import os
import re
import shutil
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace

import pytest

import test_acceptance_approval_carry as carry
import test_acceptance_languages_2308 as languages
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


# ---- every call in turn ------------------------------------------------------------------------

TOOLS = (
    "git sed grep find sort head tail awk tr wc cut readlink dirname basename cmp cat mkdir mktemp "
    "sha256sum ssh-keygen"
).split()
# What may fail with no harm to the judgment: the worktrees are taken away after it, and go's events
# are copied for a person to read once they are judged.
HARMLESS = re.compile(r"git worktree remove |cat \S*/go-events ")


def counted(folder, tools, fail=0):
    """Stand-ins that note each call of `tools`; the call numbered `fail` exits 2 after its work,
    whatever it would have answered. What a tool runs in turn (git's own git) is not counted."""
    log = folder.parent / f"{folder.name}.log"
    body = (
        'if [ -z "${{IN_A_TOOL:-}}" ]; then export IN_A_TOOL=1\n'
        'echo "$*" | {tr} "\\n" " " >>"{log}.{tool}"; echo >>"{log}.{tool}"\n'
        'n=$({wc} -l <"{log}.{tool}")\n'
        '{real} "$@"; rc=$?\n'
        '[ "$n" -ne {fail} ] || exit 2\n'
        "exit $rc; fi"
    )
    fill = {"tr": shutil.which("tr"), "wc": shutil.which("wc"), "log": log, "fail": fail}
    have = [t for t in tools if shutil.which(t)]
    env = stand_ins(folder, {t: body.format(tool=t, real=shutil.which(t), **fill) for t in have})

    def calls(tool):
        f = folder.parent / f"{log.name}.{tool}"
        return f.read_text(encoding="utf-8").splitlines() if f.exists() else []

    return env, calls


def passing(tmp_path):
    """A declared folder, a kept test, a changed helper and a merge of the base."""
    r = Repo(tmp_path / "r")
    r.main_commit("tests/test_k.py", "def test_k():\n    pass\n")
    r.g("checkout", "-q", "-B", "feat/x", "main")
    r.write("tests/test_k.py", "def test_k():\n    assert True\n")
    r.add_test("tests/unit/test_a.py")
    r.g("add", "tests")
    r.g("commit", "-q", "-m", "test: x\n\nAcceptance-Test: tests/unit\nAcceptance-Kept: tests/test_k.py")
    r.fix()
    r.write("tests/common/h.py", "x = 1\n")
    r.g("add", "tests")
    r.g("commit", "-q", "-m", "helper")
    r.main_commit("docs/x.md", "x\n")
    r.g("merge", "-q", "--no-ff", "--no-edit", "main")
    return r, (r.base, r.rev("HEAD")), {}


def scope(tmp_path):
    r = Repo(tmp_path / "r")
    r.declare("tests/test_new.py")
    return r, ("--scope", r.base, r.rev("HEAD")), {}


def approved(tmp_path):
    """A head the owner signed, and a merge of the base after it."""
    (tmp_path / "keys").mkdir()
    key = carry.make_key(tmp_path / "keys", "a")
    r = carry.Repo(tmp_path / "r", carry.signers_line(key))
    text = carry.approval_text(carry.CHANGED, carry.edited(r))
    d = carry.approvals_dir(tmp_path, key, text)
    r.landing(1)
    r.merge_main()
    said = {k: carry.ENV[k] for k in ("GITHUB_REPOSITORY", "GITHUB_REF")}
    return r, ("--approvals", str(d), r.base, r.rev("HEAD")), said


def cargo(tmp_path):
    """A declared and a kept Cargo test."""
    r = Repo(tmp_path / "r")
    r.main_commit("tests/k.rs", "#[test]\nfn k() {}\n")
    r.g("checkout", "-q", "-B", "feat/x", "main")
    r.write("tests/k.rs", "#[test]\nfn k() { assert_eq!(1, 1); }\n")
    r.write("tests/a.rs", RS_BODY)
    r.g("add", "tests")
    r.g("commit", "-q", "-m", "test: x\n\nAcceptance-Test: tests/a.rs\nAcceptance-Kept: tests/k.rs")
    r.fix()
    return r, (r.base, r.rev("HEAD")), {}


def cargo_test_commit(tmp_path):
    r, (base, _), said = cargo(tmp_path)
    return r, ("--side", "test-commit", base, r.rev("HEAD^")), said


def go(tmp_path):
    r, _ = languages.go_project(tmp_path)
    languages.fix(r, "pkg/sum.go", languages.SUM_GO_RIGHT)
    return r, (r.base, r.rev("HEAD")), languages.Tools(tmp_path).env


def vitest(tmp_path):
    r, _ = languages.node_project(tmp_path, "vitest", "src/sum.test.js", "./sum.js")
    languages.fix(r, "src/sum.js", languages.SUM_JS_RIGHT)
    return r, (r.base, r.rev("HEAD")), languages.Tools(tmp_path).env


def with_tools(folder, env, said):
    """`said` over `env`, with the stand-ins of `folder` still first on PATH."""
    path = f"{folder}{os.pathsep}{said['PATH']}" if "PATH" in said else env["PATH"]
    return {**env, **said, "PATH": path}


@on_linux
@pytest.mark.parametrize("branch", [passing, scope, approved, cargo, cargo_test_commit, go, vitest])
def test_no_call_of_a_tool_may_fail_unread(tmp_path, branch):
    """Each run has a repository of its own. git keeps the list of a repository's worktrees in one
    folder, so of two runs in one repository `git worktree add` fails now and then, and the refusal
    that follows says nothing of the call this test broke."""
    r, args, said = branch(tmp_path)

    def run_in_a_copy(name, tools, fail=0):
        folder = tmp_path / name
        env, calls = counted(folder, tools, fail)
        shutil.copytree(r.path, tmp_path / f"{name}.r", symlinks=True)
        there = SimpleNamespace(path=tmp_path / f"{name}.r")
        rc, out, err = run(there, *args, env=with_tools(folder, env, said))
        return rc, out + err, calls

    rc, out, whole = run_in_a_copy("all", TOOLS)
    assert rc == 0, out
    jobs = [(t, n) for t in TOOLS for n in range(1, len(whole(t)) + 1)]
    assert len(jobs) > 15, jobs

    def masked(call):  # without the paths, which each run has of its own; the commits are the same
        return re.sub(r"\S*/\S*", "<path>", call)

    def unread(job):
        tool, n = job
        rc, out, calls = run_in_a_copy(f"{tool}-{n}", [tool], fail=n)
        made = [masked(c) for c in calls(tool)[:n]]
        if made != [masked(c) for c in whole(tool)[:n]]:
            return f"{tool} call {n} was not reached as in the run where none fails: {out}"
        call = f"{tool} {calls(tool)[n - 1]}"
        return None if rc != 0 or HARMLESS.match(call) else call

    with ThreadPoolExecutor(4) as pool:
        assert [u for u in pool.map(unread, jobs) if u] == []
