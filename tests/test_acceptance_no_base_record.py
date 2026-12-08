"""Acceptance test for Issue 1708: scripts/acceptance-check.sh builds the test commit and head,
nothing else. The merge gate no longer reads the base-helpers record (Issue 1510), so where the base
changed a test helper after the test commit's parent, the checker prints no base-helpers line and
runs the declared test twice: at the test commit and at head.

Each case builds a scratch repository (a base on main, a test commit declaring tests/test_new.py on
feat/x, a fix, then a landing on main that changes tests/common/check.py) and runs the checker."""

import os
import subprocess
from pathlib import Path

import pytest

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
CHECK = "def ok(x):\n    return x == 2\n"


def g(repo: Path, *args: str) -> str:
    r = subprocess.run(
        ["git", "-c", "commit.gpgsign=false", *args],
        cwd=repo,
        env=ENV,
        check=False,
        capture_output=True,
        text=True,
    )
    assert r.returncode == 0, f"git {args}: {r.stdout}{r.stderr}"
    return r.stdout.strip()


def commit(repo: Path, files: dict[str, str], message: str) -> str:
    for rel, text in files.items():
        f = repo / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(text, encoding="utf-8")
        g(repo, "add", "--", rel)
    g(repo, "commit", "-q", "-m", message)
    return g(repo, "rev-parse", "HEAD")


@pytest.mark.parametrize(
    "landed",
    [
        # The declared test still fails with it at the test commit.
        "def ok(x):\n    # the same check, said otherwise\n    return x == 2\n",
        # The declared test passes with it at the test commit.
        "def ok(x):\n    return True\n",
    ],
    ids=["still-fails", "passes"],
)
def test_a_base_helper_change_gets_no_record_and_no_third_run(tmp_path, landed):
    repo = tmp_path / "r"
    repo.mkdir()
    runs = tmp_path / "runs"
    # The declared test leaves one line in `runs` each time it is run.
    body = (
        "from lib import answer\nfrom common.check import ok\n\n\ndef test_answer():\n"
        f"    with open({str(runs)!r}, 'a') as f:\n        f.write('run\\n')\n"
        "    assert ok(answer())\n"
    )
    g(repo, "init", "-q", "-b", "main")
    commit(repo, {"lib.py": "def answer():\n    return 1\n", "tests/common/check.py": CHECK}, "base")
    g(repo, "checkout", "-q", "-b", "feat/x")
    commit(repo, {"tests/test_new.py": body}, "test: declare\n\nAcceptance-Test: tests/test_new.py")
    head = commit(repo, {"lib.py": "def answer():\n    return 2\n"}, "fix")
    g(repo, "checkout", "-q", "main")
    base = commit(repo, {"tests/common/check.py": landed}, "a landing")
    g(repo, "checkout", "-q", "feat/x")

    r = subprocess.run(
        ["bash", str(SCRIPT), base, head],
        cwd=repo,
        env=ENV,
        check=False,
        capture_output=True,
        text=True,
    )
    out = r.stdout + r.stderr
    assert r.returncode == 0, out
    assert out.rstrip().splitlines()[-1] == "ACCEPTANCE: pass", out
    assert [line for line in out.splitlines() if "base helpers" in line] == [], out
    assert runs.read_text(encoding="utf-8").splitlines() == ["run", "run"], out
