"""Issue 2862: tools/source_scans.py starts no build by surprise.

- `--help` and `-h` say that it builds, and start nothing.
- Any other argument is refused, and starts nothing.
- With no argument it runs as before: the control that shows the stand-in cargo is reached.
- The worker's rules say that it builds and needs the `suite` grant where asked.

The command runs as a process, on a copy in a scratch repository, with a stand-in cargo that
records its calls: nothing is built.
"""
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]


@pytest.fixture
def command(tmp_path):
    """Run the copied command with `args`; returns (the finished process, the cargo calls)."""
    repo, stand_in, log = tmp_path / "repo", tmp_path / "bin", tmp_path / "cargo-calls"
    (repo / "tools").mkdir(parents=True)
    stand_in.mkdir()
    shutil.copy(ROOT / "tools" / "source_scans.py", repo / "tools" / "source_scans.py")
    cargo = stand_in / "cargo"
    cargo.write_text('#!/bin/sh\necho "$*" >> "$CARGO_CALLS"\n', encoding="utf-8")
    cargo.chmod(0o755)
    env = dict(
        os.environ,
        PATH=f"{stand_in}{os.pathsep}{os.environ['PATH']}",
        CARGO_CALLS=str(log),
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        PYTHONDONTWRITEBYTECODE="1",
    )
    for argv in (["init", "-q"], ["add", "-A"]):
        subprocess.run(["git", "-C", str(repo), *argv], check=True, capture_output=True, env=env)

    def run(*args):
        done = subprocess.run(
            [sys.executable, str(repo / "tools" / "source_scans.py"), *args],
            cwd=repo, env=env, capture_output=True, text=True, timeout=120,
        )
        calls = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
        return done, calls

    return run


@pytest.mark.parametrize("word", ["--help", "-h"])
def test_help_says_that_it_builds_and_starts_nothing(command, word):
    done, calls = command(word)
    assert calls == []
    assert done.returncode == 0, done.stderr
    assert "builds" in done.stdout and "cargo nextest" in done.stdout, done.stdout


@pytest.mark.parametrize("args, named", [
    (["--nope"], "--nope"),
    (["tests"], "tests"),
    (["--he"], "--he"),
    (["tests", "--help"], "tests"),
])
def test_another_argument_is_refused_before_anything_starts(command, args, named):
    done, calls = command(*args)
    assert calls == []
    assert done.returncode == 2, done.stdout
    assert named in done.stderr, done.stderr


def test_with_no_argument_it_runs_the_checks(command):
    done, calls = command()
    assert any(call.startswith("nextest run ") for call in calls), calls
    # The scratch tree lacks the files the tables name, so the checks fail.
    assert done.returncode == 1, done.stdout


def test_the_worker_rules_say_that_it_builds():
    rules = (ROOT / "roles/worker/rules.md").read_text(encoding="utf-8")
    section = rules.split("\n## Test first\n")[1].split("\n## ")[0]
    first_step = next(line for line in section.splitlines() if line.startswith("1. "))
    for words in ["it builds", "`suite` grant"]:
        assert words in first_step, words
