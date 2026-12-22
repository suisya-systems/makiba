"""The macOS probe's prompt reaches Claude Code as a prompt (Issue 2595), against stand-ins on Linux.

The stand-in `claude` takes every word after `--tools` as one of its values until a word that
starts with `-`, as Claude Code 2.1.354 was seen to do on a Mac."""
# source-scan: no, it runs one script with a scratch home of its own
import subprocess
from pathlib import Path

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "macos-facts.sh"
PROMPT = "Reply with the one word pineapple."

STAND_INS = {
    "uname": 'case "$1" in -s) echo Darwin ;; *) echo x86_64 ;; esac',
    "sw_vers": "echo 15.0",
    "sysctl": "exit 1",
    "xcode-select": "exit 1",
    "id": "echo some-person",
    # The boundary's stand-in lets everything through: -f <profile> <command...>.
    "seatbelt": 'shift 2; exec "$@"',
    "claude": """case "$*" in *--version*) echo "9.9.9"; exit 0 ;; esac
tools= ended= prompt=
for word in "$@"; do
  if [ -n "$ended" ]; then prompt=$word; continue; fi
  case "$word" in
    --) ended=1 tools= ;;
    --tools) tools=1 ;;
    -*) tools= ;;
    *) [ -z "$tools" ] || [ -z "$word" ] || { echo "$word was read as a value of --tools" >&2; exit 1; } ;;
  esac
done
printf '%s\\n' "$prompt" >> "$PROMPTS"
echo '{"is_error":false,"result":"pineapple"}'""",
}


def test_every_claude_run_gets_the_prompt_as_a_prompt(tmp_path):
    home = tmp_path / "home"
    home.mkdir()
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    for name, body in STAND_INS.items():
        (bin_dir / name).write_text(f"#!/bin/bash\n{body}\n")
        (bin_dir / name).chmod(0o755)
    prompts = tmp_path / "prompts"
    done = subprocess.run(
        ["/bin/bash", str(PROBE), "--part", "2"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "HOME": str(home),
            "TMPDIR": str(tmp_path),
            "PROBE_SANDBOX_EXEC": str(bin_dir / "seatbelt"),
            "PROMPTS": str(prompts),
        },
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert done.returncode == 0, done.stdout + done.stderr
    assert "RESULT part2/claude/outside: YES" in done.stdout, done.stdout
    assert "RESULT part2/claude/named/keychain-open: YES" in done.stdout, done.stdout
    # The control outside, the run with the keychain closed and the first with it open.
    assert prompts.read_text().splitlines() == [PROMPT] * 3
