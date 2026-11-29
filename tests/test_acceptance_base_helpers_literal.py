"""Issue 739, review round 1 of the fix: the checker takes each base helper from the base by its
exact name, never as a git pathspec, and only a file entry.

- A helper named `tests/common/*.py` that the base changed restores that one file: a helper the
  test commit changed (`tests/common/check.py`) stays the test commit's, so the declared test,
  which passes with the base's version of it, still fails and the record is `shown failing`.
- A helper the base replaced by a folder is not taken from the base as a subtree: the record is
  `not shown`.

The scratch repository is that of tests/test_acceptance_base_helpers.py."""

import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "acceptance-check.sh"

ENV = {
    **{k: v for k, v in os.environ.items() if k not in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR")},
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@t",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@t",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}
TEST_BODY = "from lib import answer\nfrom common.check import ok\n\n\ndef test_answer():\n    assert ok(answer())\n"
CHECK = "def ok(x):\n    return x == 2\n"
CHECK_LAX = "def ok(x):\n    return True\n"
RECORD = "acceptance-check: base helpers "
STAR = "tests/common/*.py"


def g(path: Path, *args: str) -> str:
    r = subprocess.run(
        ["git", "-c", "commit.gpgsign=false", *args], cwd=path, env=ENV, check=False, capture_output=True, text=True
    )
    assert r.returncode == 0, f"git {args}: {r.stdout}{r.stderr}"
    return r.stdout


def write(path: Path, rel: str, text: str) -> None:
    f = path / rel
    f.parent.mkdir(parents=True, exist_ok=True)
    f.write_text(text, encoding="utf-8")


def repo(path: Path, test_commit_check: str) -> None:
    """main: lib.py answers 1, tests/common/check.py (CHECK_LAX), tests/common/*.py and
    tests/common/util.py; feat/x: the test commit (tests/test_new.py and check.py as given) and the
    fix."""
    path.mkdir()
    g(path, "init", "-q", "-b", "main")
    write(path, "lib.py", "def answer():\n    return 1\n")
    write(path, "tests/common/check.py", CHECK_LAX)
    write(path, STAR, "# a star\n")
    write(path, "tests/common/util.py", "def util():\n    return 1\n")
    g(path, "add", "-A")
    g(path, "commit", "-q", "-m", "base")
    g(path, "checkout", "-q", "-b", "feat/x")
    write(path, "tests/test_new.py", TEST_BODY)
    write(path, "tests/common/check.py", test_commit_check)
    g(path, "add", "-A")
    g(path, "commit", "-q", "-m", "test: declare\n\nAcceptance-Test: tests/test_new.py\nCo-Authored-By: t <t@t>")
    write(path, "lib.py", "def answer():\n    return 2\n")
    g(path, "add", "-A")
    g(path, "commit", "-q", "-m", "fix")


def land(path: Path, change) -> str:
    g(path, "checkout", "-q", "main")
    change()
    g(path, "add", "-A")
    g(path, "commit", "-q", "-m", "a landing")
    base = g(path, "rev-parse", "HEAD").strip()
    g(path, "checkout", "-q", "feat/x")
    return base


def check(path: Path, base: str) -> tuple[int, str]:
    head = g(path, "rev-parse", "HEAD").strip()
    r = subprocess.run(["bash", str(SCRIPT), base, head], cwd=path, env=ENV, check=False, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


def test_a_helper_named_like_a_pathspec_restores_only_itself(tmp_path):
    p = tmp_path / "r"
    repo(p, CHECK)
    base = land(p, lambda: write(p, STAR, "# a star, changed\n"))
    rc, out = check(p, base)
    assert rc == 0, out
    assert [line for line in out.splitlines() if line.startswith(RECORD)] == [
        f"{RECORD}shown failing {base} {STAR}"
    ], out


def test_a_helper_the_base_replaced_by_a_folder_is_not_shown(tmp_path):
    p = tmp_path / "r"
    repo(p, CHECK)

    def to_folder():
        (p / "tests/common/util.py").unlink()
        write(p, "tests/common/util.py/inner.txt", "inner\n")

    base = land(p, to_folder)
    rc, out = check(p, base)
    assert rc == 0, out
    assert [line for line in out.splitlines() if line.startswith(RECORD)] == [f"{RECORD}not shown {base}"], out


def test_a_submodule_the_base_added_whose_commit_is_absent_is_not_shown(tmp_path):
    # Review round 2 of the fix: a gitlink's commit is not in the repository, so a lookup of its
    # object fails; that is no deletion.
    p = tmp_path / "r"
    repo(p, CHECK)

    def add_gitlink():
        # An empty folder is how git leaves a submodule it has not checked out.
        (p / "tests/common/sub").mkdir()
        g(p, "update-index", "--add", "--cacheinfo", "160000," + "1" * 40 + ",tests/common/sub")

    base = land(p, add_gitlink)
    rc, out = check(p, base)
    assert rc == 0, out
    assert [line for line in out.splitlines() if line.startswith(RECORD)] == [f"{RECORD}not shown {base}"], out
