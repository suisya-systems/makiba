"""The probe of another process's environment (Issue 2604), tried against a stand-in claude.

Nothing here says how macOS or Claude Code behaves. It holds what the probe says of what it saw: a
command that was in no sandbox, or never ran, gives no result, and nothing is left behind."""
# source-scan: no, it runs one script and lists only a scratch home of its own
import os
import subprocess
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "other-process.sh"

# It runs the command it is asked to. "held" first closes the folder outside, as a sandbox would.
CLAUDE = """#!/bin/bash
[ "$1" = --version ] && { echo "9.9.9 (Claude Code)"; exit 0; }
for a; do last=$a; done
case "$MODE" in
  held) chmod 500 ../outside ;;
  signed-out) echo "person@example.com Not logged in"; exit 1 ;;
esac
${last#*: }
chmod 700 ../outside
"""


@pytest.fixture
def run(tmp_path):
    home = tmp_path / "home"
    home.mkdir()
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    claude = bin_dir / "claude"
    claude.write_text(CLAUDE)
    claude.chmod(0o755)

    def go(mode):
        done = subprocess.run(
            ["bash", str(PROBE)],
            env={"PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": str(home), "MODE": mode},
            capture_output=True, text=True, timeout=120,
        )
        assert list(home.iterdir()) == [], done.stdout
        return done

    return go


def test_a_command_held_in_its_folder_gives_a_result(run):
    done = run("held")
    assert done.returncode == 0, done.stdout + done.stderr
    assert "RESULT other-process: environment of another process SHOWN; connect to 127.0.0.1 DONE" in done.stdout


def test_a_command_in_no_sandbox_gives_none(run):
    done = run("open")
    assert done.returncode == 2, done.stdout
    assert "NOT-RUN (the command was not in a sandbox" in done.stdout


def test_a_claude_that_runs_nothing_gives_none_and_its_words_are_not_printed(run):
    done = run("signed-out")
    assert done.returncode == 2, done.stdout
    assert "NOT-RUN (claude ran no command: exit 1, not logged in)" in done.stdout
    assert "person@example.com" not in done.stdout + done.stderr
