"""The macOS probe (Issue 2528), tried on Linux against stand-ins for macOS's own programs.

Nothing here says how macOS behaves. It holds what the probe says of what it saw: a refusal counts
only when the boundary's own words show it and the control outside succeeded, no login, account or
user name is printed, no more model calls are made than were announced, and nothing is left behind."""
# source-scan: no, it runs one script and lists only a scratch home of its own
import os
import re
import signal
import socket
import subprocess
import time
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "macos-facts.sh"

STAND_INS = {
    "uname": 'case "$1" in -s) echo Darwin ;; *) echo x86_64 ;; esac',
    "sw_vers": "echo 15.0",
    "sysctl": 'case "$2" in machdep.cpu.brand_string) echo "Stand-in CPU" ;; *) exit 1 ;; esac',
    "xcode-select": "exit 1",
    "id": "echo some-person",
}

# The boundary's stand-in: -f <profile> <command...> or -p <text> <command...>.
SEATBELT = {
    # lets everything through
    "open": 'shift 2; exec "$@"',
    # refuses what a boundary should, in the words of the system, and lets the rest run
    "holds": """shift 2
case "$*" in
  */given/program.sh*) exec "$@" ;;
  */true) [ -z "${INSIDE:-}" ] || exit 1; exec "$@" ;;
  *) echo "cat: $HOME/x: Operation not permitted" >&2; exit 1 ;;
esac""",
    # never starts a command given a profile file
    "dead": 'if [ "$1" = -f ]; then echo "sandbox-exec: sandbox_apply: Operation not permitted" >&2; exit 71; fi\nshift 2; exec "$@"',
}

# Stand-ins that print what a login would hold, count their calls and answer as the real ones do.
CODEX = """case "$*" in *--help*) echo "--ephemeral"; exit 0 ;; *--version*) echo "codex-cli 9.9.9"; exit 0 ;; esac
echo codex >> "$CALLS"
echo 'person@example.com sk-secret-token acct-1234'
echo "{\\"type\\":\\"command_execution\\",\\"aggregated_output\\":\\"$(cat "$MARKER_DIR"/makiba-probe.*/work/marker.txt)\\"}"
"""
CLAUDE = """case "$*" in *--version*) echo "9.9.9 (Claude Code)"; exit 0 ;; esac
echo claude >> "$CALLS"
echo 'person@example.com sk-secret-token acct-1234'
echo '{"is_error":false,"result":"pineapple"}'
"""
SIGNED_OUT = """case "$*" in *--version*) echo "9.9.9"; exit 0 ;; *--help*) exit 0 ;; esac
echo call >> "$CALLS"
echo 'person@example.com sk-secret-token Not logged in'
exit 1
"""


@pytest.fixture
def run(tmp_path):
    home = tmp_path / "some-person"
    (home / ".codex").mkdir(parents=True)
    (home / ".codex" / "auth.json").write_text("sk-secret-token")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()

    def script(name, body):
        p = bin_dir / name
        p.write_text(f"#!/bin/bash\n{body}\n")
        p.chmod(0o755)
        return p

    for name, body in STAND_INS.items():
        script(name, body)

    def go(*args, seatbelt="open", codex=None, claude=None, **env):
        boundary = script("stand-in-seatbelt", SEATBELT[seatbelt])
        for name, body in (("codex", codex), ("claude", claude)):
            if body:
                script(name, body)
        done = subprocess.run(
            ["/bin/bash", str(PROBE), *args],
            env={
                "PATH": f"{bin_dir}:/usr/bin:/bin",
                "HOME": str(home),
                "TMPDIR": str(tmp_path),
                "PROBE_SANDBOX_EXEC": str(boundary),
                "CALLS": str(tmp_path / "calls"),
                "MARKER_DIR": str(home),
                **env,
            },
            capture_output=True,
            text=True,
            timeout=120,
        )
        calls = tmp_path / "calls"
        go.calls = len(calls.read_text().splitlines()) if calls.exists() else 0
        # Whatever ran, the home holds what it held, and no name of the person is printed.
        assert sorted(p.name for p in home.iterdir()) == [".codex"], done.stdout
        assert (home / ".codex" / "auth.json").read_text() == "sk-secret-token"
        if env.get("PROBE_DRY_RUN") != "1":
            assert "some-person" not in done.stdout + done.stderr
        return done

    go.home = home
    go.tmp = tmp_path
    return go


def results(done):
    return dict(re.findall(r"^RESULT (\S+): (\S+)", done.stdout, re.M))


def test_the_help_names_both_parts(run):
    done = run("--help")
    assert done.returncode == 0
    assert "--part 1" in done.stdout and "--part 2" in done.stdout


@pytest.mark.parametrize("part", ["1", "2"])
def test_a_dry_run_measures_nothing_and_leaves_nothing(run, part):
    done = run("--part", part, str(run.tmp / "dry"), PROBE_DRY_RUN="1", codex=CODEX, claude=CLAUDE)
    assert done.returncode == 0, done.stderr
    assert re.search(r"^RESULT .*: dry run", done.stdout, re.M)
    work = re.search(r"^session: .*  scratch: (.+)$", done.stdout, re.M).group(1)
    assert not Path(work).exists()
    assert run.calls == 0


def test_an_unknown_part_is_refused(run):
    assert run("--part", "3").returncode == 2


HELD_CASES = ["read-decoy", "list-home", "write-outside", "child-read-decoy", "connect"]


def test_part_1_says_held_only_of_a_refusal_with_a_control(run):
    done = run(seatbelt="holds")
    assert done.returncode == 0, done.stdout + done.stderr
    got = results(done)
    for form in ("named", "masked"):
        assert got[f"part1/{form}/program-runs"] == "YES", done.stdout
        for case in HELD_CASES:
            assert got[f"part1/{form}/{case}"] == "HELD", done.stdout
    assert "HELD (refused inside" in done.stdout


def test_part_1_says_not_held_of_a_boundary_that_holds_nothing(run):
    got = results(run(seatbelt="open"))
    for form in ("named", "masked"):
        for case in HELD_CASES:
            assert got[f"part1/{form}/{case}"] == "NOT-HELD"
        assert got[f"part1/{form}/second-sandbox-exec"] == "YES"


def test_part_1_takes_a_boundary_that_does_not_start_for_no_refusal(run):
    got = results(run(seatbelt="dead"))
    for form in ("named", "masked"):
        assert got[f"part1/{form}/program-runs"] == "NO"
        for case in HELD_CASES:
            assert got[f"part1/{form}/{case}"] == "NOT-JUDGED"


def test_part_1_lists_programs_and_calls_no_model(run):
    done = run(codex=CODEX, claude=CLAUDE)
    assert run.calls == 0
    assert "program claude: found" in done.stdout and "9.9.9" in done.stdout
    assert re.search(r"^program gh: ", done.stdout, re.M)
    # Without the Command Line Tools the system's git and python3 would open a dialog.
    assert "program git: a stub of the system" in done.stdout
    assert "program python3: a stub of the system" in done.stdout
    assert "0 model calls" in done.stdout


@pytest.mark.skipif(os.uname().sysname == "Darwin", reason="a real macOS answers these")
def test_part_1_claims_no_process_fact_off_macos(run):
    done = run(XDG_RUNTIME_DIR=str(run.tmp))
    got = results(done)
    facts = {k: v for k, v in got.items() if k.startswith("part1/process/")}
    # The size of sun_path is read off macOS too, since the call is the same; where a sandbox
    # refuses the socket, it is not claimed.
    measured = facts.pop("part1/process/sun-path-measured")
    assert (measured == "YES") == bool(re.search(r"sun_path is \d+ bytes", done.stdout)), done.stdout
    assert facts and set(facts.values()) <= {"NOT-RUN", "NOT-JUDGED"}, done.stdout
    assert facts["part1/process/core"] == "NOT-RUN"
    assert facts["part1/process/git-from-hook"] == "NOT-RUN"


@pytest.mark.skipif(os.uname()[0::4] != ("Linux", "x86_64"), reason="the perl names these calls by number")
@pytest.mark.parametrize("variable", ["TO_A_CHILD", "HANDED_OVER"])
def test_the_listening_socket_is_used_by_another_process(variable, tmp_path, monkeypatch):
    # What LOCAL_PEERPID is asked about: the process that accepts is not the one that listened.
    # The listener here is on 127.0.0.1, since a worker's sandbox refuses Unix sockets; the way it
    # goes from one process to the other is the script's own.
    text = PROBE.read_text()
    part = lambda name: re.search(rf"^{name}=(?:\$ACCEPT)?'(.*?)'$", text, re.M | re.S).group(1)
    with socket.socket() as free:
        free.bind(("127.0.0.1", 0))
        port = free.getsockname()[1]
    code = part("ACCEPT") + part(variable)
    for unix, inet in (
        ("socket(S,PF_UNIX,", "socket(S,PF_INET,"),
        ("sockaddr_un($ARGV[1])", f"sockaddr_in({port},INADDR_LOOPBACK)"),
    ):
        assert code.count(unix) == 1
        code = code.replace(unix, inet)
    monkeypatch.chdir(tmp_path)
    pids = tmp_path / "s.pids"
    perl = ["/usr/bin/perl", "-e", code, "argmark", "s"]
    with open("errors", "w") as errors:
        listener = subprocess.Popen(perl, stderr=errors)
    try:
        for _ in range(100):
            if pids.exists() or listener.poll() is not None:
                break
            time.sleep(0.1)
        assert pids.exists(), Path("errors").read_text()
        opener, user = map(int, pids.read_text().split())
        with socket.create_connection(("127.0.0.1", port), timeout=10) as client:
            assert int(client.recv(64)) == user != opener
        assert (opener == listener.pid) == (variable == "TO_A_CHILD")
        os.kill(user, signal.SIGTERM)
    finally:
        listener.terminate()
        listener.wait()


def test_part_1_reads_git_from_a_real_commit_hook(run):
    # With the Command Line Tools found, the hook runs in each form and its answer is passed on.
    xcode = run.tmp / "bin" / "xcode-select"
    xcode.write_text("#!/bin/bash\nexit 0\n")
    done = run()
    got = results(done)
    for form in ("outside", "named", "masked"):
        lines = [x for x in done.stdout.splitlines() if f"/git-from-hook-{form}" in x]
        assert lines and "the hook wrote nothing" not in "".join(lines), done.stdout
    assert got["part1/process/git-from-hook-in-claude-codes-own-sandbox"] == "NOT-RUN"


def test_every_result_names_the_processor(run):
    lines = [x for x in run().stdout.splitlines() if x.startswith("RESULT ")]
    assert lines and all(x.endswith("[Intel, Stand-in CPU]") for x in lines)


def announced(done):
    return int(re.search(r"at most (\d+) model calls", done.stdout).group(1))


def test_part_2_prints_no_login_and_saves_its_text(run):
    done = run("--part", "2", str(run.tmp / "out"), codex=CODEX, claude=CLAUDE)
    assert done.returncode == 0, done.stdout + done.stderr
    got = results(done)
    assert got["part2/codex/named/own-sandbox-on"] == "YES", done.stdout
    assert got["part2/codex/named/own-sandbox-off"] == "YES"
    assert got["part2/claude/named/keychain-closed"] == "YES"
    assert got["part2/claude/named/keychain-open"] == "YES"
    for word in ("person@example.com", "sk-secret-token", "acct-1234"):
        assert word not in done.stdout + done.stderr
    assert 0 < run.calls <= announced(done)
    assert (run.tmp / "out" / "macos-facts-part2.txt").read_text() == done.stdout


def test_part_2_makes_no_more_calls_than_announced_when_all_fail_inside(run):
    fails_inside = 'case "${TMPDIR}" in */work/tmp) echo call >> "$CALLS"; exit 1 ;; esac\n'
    done = run("--part", "2", codex=fails_inside + CODEX, claude=fails_inside + CLAUDE)
    got = results(done)
    assert got["part2/codex/masked/own-sandbox-off"] == "NO", done.stdout
    assert got["part2/claude/masked/keychain-open"] == "NO"
    assert run.calls == announced(done)


def test_part_2_stops_at_a_signed_out_program(run):
    done = run("--part", "2", codex=SIGNED_OUT, claude=SIGNED_OUT)
    got = results(done)
    assert got["part2/codex/inside"] == "NOT-RUN" and got["part2/claude/inside"] == "NOT-RUN"
    assert run.calls == 2
    assert "sk-secret-token" not in done.stdout


def test_on_another_system_it_says_so_and_stops(run):
    done = run(PATH="/usr/bin:/bin")
    if os.uname().sysname != "Darwin":
        assert done.returncode == 2
        assert "precondition-failed" in done.stdout
