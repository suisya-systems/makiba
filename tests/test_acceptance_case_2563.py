"""The acceptance checker takes a name only as the tree spells it (Issue 2563).

On a volume that ignores case the file system finds `tests/test_a.py` as `tests/test_A.py`, while
git's trees, by which the rules say what changed, do not. So a declared path counts only as the
tree spells it, and a tree that such a volume cannot show as it is, is not judged there.

Where the temporary folder ignores case, each case runs on it as it is. Elsewhere a stand-in `git`
runs the real one and, after `worktree add`, gives the worktree the second names that such a volume
would find: it shows the checker's logic, not what macOS does. Every commit is made of objects
alone, since a checkout on such a volume cannot hold two names equal but for case."""

import json
import os
import shutil
import subprocess
import sys

import pytest

from test_acceptance_check import ENV, RS_BODY, SCRIPT, TEST_BODY, Repo, last

GIT = """#!%s -I
import json, os, shutil, subprocess, sys
args = sys.argv[1:]
rc = subprocess.run([%r, *args]).returncode
if rc == 0 and args[:2] == ["worktree", "add"]:
    root = args[-2]
    work, name = os.path.split(root)
    os.symlink(name, os.path.join(work, name.upper()))
    for want in json.loads(os.environ["SECOND_NAMES"]):
        if os.path.lexists(os.path.join(root, want)):
            continue
        at = root
        for part in want.split("/"):
            held = os.listdir(at) if os.path.isdir(at) else []
            same = sorted(n for n in held if n.lower() == part.lower())
            if not same:
                break
            at = os.path.join(at, part if part in same else same[0])
        else:
            to = os.path.join(root, want)
            os.makedirs(os.path.dirname(to), exist_ok=True)
            if os.path.isdir(at) and not os.path.islink(at):
                link = lambda a, b: os.link(a, b, follow_symlinks=False)
                shutil.copytree(at, to, symlinks=True, copy_function=link)
            else:
                os.link(at, to, follow_symlinks=False)
sys.exit(rc)
"""
SUBMODULE = object()
LIB = "def answer():\n    return %d\n"
LIB_RS = "pub fn answer() -> u32 {\n    %d\n}\n"
FIX = {"lib.py": LIB % 2, "src/lib.rs": LIB_RS % 2}


class Link(str):
    """The target of a symbolic link."""


class Volume:
    """A scratch repository whose commits are made of objects, and the checker's runs on it."""

    def __init__(self, tmp_path):
        self.repo = Repo(tmp_path / "r")
        self.base = self.repo.base
        self.index = str(tmp_path / "index")
        self.ignores_case = (tmp_path / "R").exists()
        self.bin = tmp_path / "bin"
        self.bin.mkdir()
        git = self.bin / "git"
        git.write_text(GIT % (sys.executable, shutil.which("git")), encoding="utf-8")
        git.chmod(0o755)

    def g(self, *args, text=None):
        return subprocess.run(
            ["git", "-c", "core.ignorecase=false", *args],
            cwd=self.repo.path,
            env={**ENV, "GIT_INDEX_FILE": self.index},
            input=text,
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()

    def commit(self, parent, files, msg="more"):
        """A child of `parent` with `files` written; None removes a path."""
        self.g("read-tree", parent)
        for path, held in files.items():
            if held is None:
                self.g("update-index", "--force-remove", "--", path)
                continue
            if held is SUBMODULE:
                mode, oid = "160000", "1" * 40  # a commit this repository does not hold
            else:
                mode = "120000" if isinstance(held, Link) else "100644"
                oid = self.g("hash-object", "-w", "--stdin", text=held)
            self.g("update-index", "--add", "--cacheinfo", f"{mode},{oid},{path}")
        return self.g("commit-tree", self.g("write-tree"), "-p", parent, "-m", msg)

    def declare(self, files, *paths, kept=(), base=None):
        """The test commit on `base`, declaring `paths`."""
        lines = [f"Acceptance-Test: {p}" for p in paths] + [f"Acceptance-Kept: {p}" for p in kept]
        return self.commit(base or self.base, files, "test: declare\n\n" + "\n".join(lines))

    def merge(self, ours, theirs):
        """git's own clean merge of the base into the branch."""
        tree = self.g("merge-tree", "--write-tree", ours, theirs)
        return self.g("commit-tree", tree, "-p", ours, "-p", theirs, "-m", "merge the base")

    def run(self, *args, second=None):
        """The checker on a volume that ignores case; `second`: the names it looks for there that
        the tree spells otherwise. With None it runs on the volume as it is."""
        env = dict(ENV)
        if second is not None and not self.ignores_case:
            env["PATH"] = f"{self.bin}{os.pathsep}{ENV['PATH']}"
            env["SECOND_NAMES"] = json.dumps(second)
        r = subprocess.run(
            ["bash", str(SCRIPT), *args],
            cwd=self.repo.path,
            env=env,
            capture_output=True,
            text=True,
        )
        return r.returncode, r.stdout + r.stderr


@pytest.fixture
def volume(tmp_path):
    return Volume(tmp_path)


def refused(answer, line):
    rc, out = answer
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert f"acceptance-check: {line}" in out.splitlines(), out
    assert "acceptance-check: not approvable" in out.splitlines(), out


def passes(answer):
    rc, out = answer
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    return out.splitlines()


# ---- a declared path ---------------------------------------------------------------------------

HELPER = {"tests/common/h.py": "x = 1\n"}
# What the base holds, what is declared, and the names the checker then looks for.
OTHERWISE = {
    "file": ({"tests/test_a.py": TEST_BODY}, "tests/test_A.py", []),
    "folder on the way": ({"tests/unit/test_a.py": TEST_BODY}, "tests/Unit/test_a.py", []),
    "folder": ({"tests/unit/test_a.py": TEST_BODY}, "tests/Unit", []),
    "cargo target": ({"tests/a.rs": RS_BODY}, "tests/A.rs", []),
    "target of a link": (
        {"tests/test_a.py": TEST_BODY, "tests/test_l.py": Link("test_A.py")},
        "tests/test_l.py",
        ["tests/test_A.py"],
    ),
}


@pytest.fixture(params=OTHERWISE)
def otherwise(request, volume):
    """The base holds the test; the test commit declares it otherwise and leaves it as it is."""
    held, declared, second = OTHERWISE[request.param]
    volume.base = volume.commit(volume.base, held)
    return volume, volume.declare(HELPER, declared), declared, [declared, *second]


def test_a_path_declared_otherwise_than_the_tree_spells_it_does_not_exist(otherwise):
    volume, first, declared, second = otherwise
    answer = volume.run(volume.base, volume.commit(first, FIX), second=second)
    refused(answer, f"declared path {declared} does not exist at the test commit")
    assert "at head" not in answer[1] and "(expected" not in answer[1], answer[1]


def test_scope_does_not_take_it_either(otherwise):
    volume, first, declared, second = otherwise
    rc, out = volume.run("--scope", volume.base, first, second=second)
    want = f"full: declared path {declared} does not exist at the test commit"
    assert (rc, out.splitlines()) == (0, [want]), out


def test_a_kept_path_declared_otherwise_does_not_exist(volume):
    volume.base = volume.commit(volume.base, {"tests/test_old.py": "def test_old():\n    pass\n"})
    new = {"tests/test_new.py": TEST_BODY}
    first = volume.declare(new, "tests/test_new.py", kept=["tests/test_Old.py"])
    answer = volume.run(volume.base, volume.commit(first, FIX), second=["tests/test_Old.py"])
    refused(answer, "kept declared path tests/test_Old.py does not exist at the test commit")


def test_a_cargo_folder_has_its_main_rs_only_as_the_tree_spells_it(volume):
    first = volume.declare({"tests/answer/Main.rs": RS_BODY}, "tests/answer")
    answer = volume.run(
        volume.base, volume.commit(first, FIX), second=["tests/answer/main.rs"]
    )
    refused(
        answer,
        "no declared path is a test target; declare at least one that fails at the test commit",
    )
    assert "tests/answer is a declared test helper" in answer[1], answer[1]


@pytest.mark.parametrize(
    "path, other, body",
    [
        ("tests/test_a.py", "tests/test_A.py", TEST_BODY),
        ("tests/a.rs", "tests/A.rs", RS_BODY),
        ("tests/a/main.rs", "tests/a/Main.rs", RS_BODY),
    ],
)
def test_a_declared_test_the_base_renamed_by_case_alone_is_refused_at_head(
    volume, path, other, body
):
    old = volume.commit(volume.base, {path: body})
    first = volume.declare(HELPER, path, base=old)
    volume.base = volume.commit(old, {path: None, other: body})
    head = volume.merge(volume.commit(first, FIX), volume.base)
    assert other in volume.g("ls-tree", "-r", "--name-only", head).splitlines()
    refused(
        volume.run(volume.base, head, second=[path]),
        f"declared path {path} is not spelled so in the tree at head {head}",
    )


# ---- a tree the volume cannot show -------------------------------------------------------------


def lists_name(name):
    return f"{name} is found there under the name of a build file or of test infrastructure"


GO = {"pkg/a_test.go": "package pkg\n"}
GO_MOD = "module m\n\ngo 1.18\n"
TREES = {
    "test infrastructure": ({"Conftest.py": ""}, lists_name("Conftest.py")),
    "its prefix": ({"web/Vitest.Config.ts": ""}, lists_name("web/Vitest.Config.ts")),
    "a module file": ({"Go.mod": GO_MOD}, lists_name("Go.mod")),
    "a manifest": ({"sub/cargo.toml": ""}, lists_name("sub/cargo.toml")),
    "two files": (
        {"tests/test_new.py": TEST_BODY, "tests/test_New.py": "def test_x():\n    pass\n"},
        "two of its paths are equal but for case: tests/test_new.py",
    ),
    "two folders": (
        {"docs/a.md": "", "Docs/b.md": ""},
        "two of its paths are equal but for case: docs",
    ),
}


def not_judged(volume, head, line):
    refused(volume.run(volume.base, head, second=[]), line)
    for side in ("test-commit", "head"):
        rc, out = volume.run("--side", side, volume.base, head, second=[])
        assert (rc, last(out)) == (3, "ACCEPTANCE: unjudged"), out
        assert f"acceptance-check: {line}" in out.splitlines(), out


def unshown(commit, why):
    return f"the tree of {commit} is not judged on this volume, which ignores case: {why}"


@pytest.mark.parametrize("held, why", TREES.values(), ids=TREES)
def test_a_tree_the_volume_cannot_show_is_not_judged_there(volume, held, why):
    volume.base = volume.commit(volume.base, held)
    test = {} if "tests/test_new.py" in held else {"tests/test_new.py": TEST_BODY}
    first = volume.declare({**HELPER, **test}, "tests/test_new.py")
    not_judged(volume, volume.commit(first, FIX), unshown(f"the test commit {first}", why))


def test_a_module_file_the_base_renamed_by_case_alone_is_not_judged_at_head(volume):
    old = volume.commit(volume.base, {"go.mod": GO_MOD})
    first = volume.declare(GO, "pkg/a_test.go", base=old)
    volume.base = volume.commit(old, {"go.mod": None, "Go.mod": GO_MOD})
    head = volume.merge(volume.commit(first, FIX), volume.base)
    not_judged(volume, head, unshown(f"head {head}", lists_name("Go.mod")))


# ---- what stays as it was ----------------------------------------------------------------------


def test_names_as_the_tree_spells_them_are_taken(volume):
    """By their own name, through a folder's link, by a link (its target with a `.` or a `..` in it
    too), as a folder, and a submodule's folder whose commit is not in the repository, by its name
    and by a link."""
    files = {
        "tests/unit/test_A.py": TEST_BODY,
        "tests/linked": Link("unit"),
        "tests/test_l.py": Link("./unit/test_A.py"),
        "tests/test_m.py": Link("../tests/linked/./test_A.py"),
        "tests/sub": SUBMODULE,
        "tests/to_sub": Link("sub"),
    }
    run = ["tests/linked/test_A.py", "tests/test_l.py", "tests/test_m.py"]
    helpers = ["tests/linked", "tests/sub", "tests/to_sub"]
    first = volume.declare(files, "tests/unit", *run, *helpers)
    out = passes(volume.run(volume.base, volume.commit(first, FIX), second=[]))
    for t in ("tests/unit/test_A.py", *run):
        assert f"acceptance-check: {t} passes at head" in out
    for h in helpers:
        assert f"acceptance-check: {h} is a declared test helper (protected, not run)" in out


@pytest.mark.parametrize("path", [".", "/tests/test_new.py"])
def test_a_path_that_is_no_test_target_keeps_its_line(volume, path):
    first = volume.declare({"tests/test_new.py": TEST_BODY}, "tests/test_new.py", path)
    rc, out = volume.run(volume.base, volume.commit(first, FIX), second=[])
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert f"declared path {path} is not a test target" in out, out


@pytest.mark.parametrize("held", [h for h, _ in TREES.values()], ids=TREES)
def test_such_a_tree_is_judged_where_case_counts(volume, held):
    if volume.ignores_case:
        pytest.skip("this volume ignores case")
    volume.base = volume.commit(volume.base, held)
    test = {} if "tests/test_new.py" in held else {"tests/test_new.py": TEST_BODY}
    first = volume.declare({**HELPER, **test}, "tests/test_new.py")
    passes(volume.run(volume.base, volume.commit(first, FIX)))
