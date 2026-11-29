"""Acceptance test for Issue 739 (the checker side; the owner's answer: the second example only).

When the base changed, after the test commit's parent, a test file that is not a test target (a
test helper as the merge gate reads it, src/daemon/gate.rs `helper_changes`: under tests/, not a
target, not test infrastructure, not changed by the test commit), scripts/acceptance-check.sh
builds the test commit once more with those files taken from the base and runs the declared tests
there, judged as rule 3 judges the test commit. Before the last line it prints, at column 0:

- `acceptance-check: base helpers shown failing <base> <path>...` (paths sorted) when every
  declared test still fails there;
- `acceptance-check: base helpers not shown <base>` otherwise.

With no such file it prints neither. The record changes no verdict: the last line stays what it
was. The merge gate reads the record (tests/gate_base_helper_shown.rs).

Each case builds a scratch repository (a base on main, a test commit declaring tests/test_new.py
on feat/x, a fix, then a landing on main) and runs the checker on it, as
tests/test_acceptance_helper_change.py does."""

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
# The declared test reads its helper: with the base's helper (which accepts anything) it passes at
# the test commit, with the test commit's own helper it fails there.
TEST_BODY = "from lib import answer\nfrom common.check import ok\n\n\ndef test_answer():\n    assert ok(answer())\n"
CHECK = "def ok(x):\n    return x == 2\n"
CHECK_LAX = "def ok(x):\n    return True\n"
CHECK_SAME = "def ok(x):\n    # the same check, said otherwise\n    return x == 2\n"
RECORD = "acceptance-check: base helpers "


class Repo:
    """A scratch repository: base on main (lib.py answers 1, the helper tests/common/check.py, a
    data file tests/data.json, test infrastructure tests/conftest.py), then a branch feat/x with
    the test commit and the fix."""

    def __init__(self, path: Path):
        self.path = path
        path.mkdir()
        self.g("init", "-q", "-b", "main")
        self.write("lib.py", "def answer():\n    return 1\n")
        self.write(".github/workflows/ci.yml", "name: CI\n")
        self.write("tests/conftest.py", "# infrastructure\n")
        self.write("tests/common/check.py", CHECK)
        self.write("tests/common/util.py", "def util():\n    return 1\n")
        self.write("tests/data.json", "{}\n")
        self.g("add", "-A")
        self.g("commit", "-q", "-m", "base")
        self.base = self.rev("HEAD")
        self.g("checkout", "-q", "-b", "feat/x")
        self.write("tests/test_new.py", TEST_BODY)
        self.g("add", "--", "tests/test_new.py")
        self.g(
            "commit",
            "-q",
            "-m",
            "test: declare\n\nAcceptance-Test: tests/test_new.py\nCo-Authored-By: t <t@t>",
        )
        self.write("lib.py", "def answer():\n    return 2\n")
        self.g("add", "--", "lib.py")
        self.g("commit", "-q", "-m", "fix")

    def g(self, *args: str) -> str:
        r = subprocess.run(
            ["git", "-c", "commit.gpgsign=false", *args],
            cwd=self.path,
            env=ENV,
            check=False,
            capture_output=True,
            text=True,
        )
        assert r.returncode == 0, f"git {args}: {r.stdout}{r.stderr}"
        return r.stdout

    def rev(self, ref: str) -> str:
        return self.g("rev-parse", ref).strip()

    def write(self, rel: str, text: str) -> None:
        f = self.path / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(text, encoding="utf-8")

    def land_on_main(self, files: dict[str, str | None]) -> None:
        """A landing on main with `files` (None removes one); the branch stays where it was."""
        self.g("checkout", "-q", "main")
        for rel, text in files.items():
            if text is None:
                self.g("rm", "-q", "--", rel)
            else:
                self.write(rel, text)
                self.g("add", "--", rel)
        self.g("commit", "-q", "-m", "a landing")
        self.base = self.rev("HEAD")
        self.g("checkout", "-q", "feat/x")

    def check(self) -> tuple[int, str]:
        r = subprocess.run(
            ["bash", str(SCRIPT), self.base, self.rev("HEAD")],
            cwd=self.path,
            env=ENV,
            check=False,
            capture_output=True,
            text=True,
        )
        return r.returncode, r.stdout + r.stderr


def records(out: str) -> list[str]:
    return [line for line in out.splitlines() if line.startswith(RECORD)]


def test_a_base_helper_the_declared_test_still_fails_with_is_shown(tmp_path):
    r = Repo(tmp_path / "r")
    r.land_on_main({"tests/common/check.py": CHECK_SAME})
    rc, out = r.check()
    assert rc == 0, out
    assert records(out) == [f"{RECORD}shown failing {r.base} tests/common/check.py"], out
    assert out.rstrip().splitlines()[-1] == "ACCEPTANCE: pass", out


def test_a_base_helper_the_declared_test_passes_with_is_not_shown(tmp_path):
    r = Repo(tmp_path / "r")
    r.land_on_main({"tests/common/check.py": CHECK_LAX})
    rc, out = r.check()
    assert rc == 0, out
    assert records(out) == [f"{RECORD}not shown {r.base}"], out
    assert out.rstrip().splitlines()[-1] == "ACCEPTANCE: pass", out


def test_a_test_file_outside_the_helper_places_counts_and_paths_are_sorted(tmp_path):
    # The case of #667: a data file at the top of tests/, which the gate names as a base helper.
    r = Repo(tmp_path / "r")
    r.land_on_main({"tests/data.json": '{"a": 1}\n', "tests/common/util.py": None})
    rc, out = r.check()
    assert rc == 0, out
    assert records(out) == [
        f"{RECORD}shown failing {r.base} tests/common/util.py tests/data.json"
    ], out


def test_test_infrastructure_and_code_the_base_changed_are_not_named(tmp_path):
    r = Repo(tmp_path / "r")
    r.land_on_main({"tests/conftest.py": "# infrastructure, changed\n", "lib.py": "def answer():\n    return 1  # base\n"})
    rc, out = r.check()
    assert rc == 0, out
    assert records(out) == [], out


def test_no_helper_the_base_changed_prints_no_record(tmp_path):
    r = Repo(tmp_path / "r")
    rc, out = r.check()
    assert rc == 0, out
    assert records(out) == [], out
