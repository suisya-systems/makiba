"""What the macOS probe prints and leaves behind (Issue 2528), beside tests/test_macos_facts_probe_2528.py:
no text of another program reaches the output, no repository but its own is written, and a stop half
way leaves no folder and no process. Run on Linux against stand-ins."""
# source-scan: no, it runs one script and lists only a scratch home of its own
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "macos-facts.sh"
SECRET = "sk-secret-token person@example.com acct-1234"
STAND_INS = {
    "uname": 'case "$1" in -s) echo Darwin ;; *) echo x86_64 ;; esac',
    "sw_vers": "echo 15.0",
    "sysctl": "exit 1",
    "xcode-select": "exit 0",
    "xcrun": f"echo '{SECRET}' >&2; exit 1",
    "id": "echo some-person",
    "seatbelt": f"echo 'sandbox-exec: {SECRET}: Operation not permitted' >&2; exit 71",
}


@pytest.fixture
def probe(tmp_path):
    home = tmp_path / "some-person"
    home.mkdir()
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()

    def start(*args, programs=None, **env):
        for name, body in {**STAND_INS, **(programs or {})}.items():
            (bin_dir / name).write_text(f"#!/bin/bash\n{body}\n")
            (bin_dir / name).chmod(0o755)
        return subprocess.Popen(
            ["/bin/bash", str(PROBE), *args],
            env={
                "PATH": f"{bin_dir}:/usr/bin:/bin",
                "HOME": str(home),
                "TMPDIR": str(tmp_path),
                "PROBE_SANDBOX_EXEC": str(bin_dir / "seatbelt"),
                **env,
            },
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
            cwd=home,  # so that a file a program writes where it stands is seen too
        )

    start.home = home
    start.tmp = tmp_path
    return start


def silent(text):
    for word in SECRET.split() + ["some-person"]:
        assert word not in text, text


def test_no_words_of_another_program_are_printed(probe):
    talks = f"echo 'tool 7.8.9 {SECRET}'; echo '{SECRET}' >&2"
    names = ("claude", "gh", "curl", "tar", "codex", "node", "hc", "shasum", "ssh")
    run = probe(programs={name: talks for name in names} | {"brew": f"echo '/x/{SECRET}'"})
    out = run.communicate(timeout=100)[0]
    assert run.returncode == 0, out
    silent(out)
    assert "program claude: found" in out and "7.8.9" in out
    assert "Operation not permitted" in out  # the known words of an error are kept


@pytest.mark.parametrize("part", ["1", "2"])
def test_a_wrapper_of_a_system_command_gets_no_words_out(probe, part):
    talks = f"echo '{SECRET}'; echo '{SECRET}' >&2"
    programs = {name: talks for name in ("sw_vers", "sysctl", "date", "xcode-select", "xcrun")}
    programs["uname"] = f'case "$1" in -s) echo Darwin; echo "{SECRET}" >&2 ;; *) {talks} ;; esac'
    # Those the script calls before its filter starts and after it ends, on stderr.
    for name in ("mktemp", "ps", "awk", "id", "sleep", "rm"):
        programs[name] = f"echo '{SECRET}' >&2; PATH=/usr/bin:/bin exec {name} \"$@\""
    run = probe("--part", part, programs=programs)
    out = run.communicate(timeout=100)[0]
    assert run.returncode == 0 and "SUMMARY" in out, out
    silent(out)


def test_a_number_inside_other_words_is_no_version_of_the_system(probe):
    out = probe(programs={"sw_vers": "echo ACCOUNT_ID=1234.5678"}).communicate(timeout=100)[0]
    assert "macOS: not read (not read)" in out and "1234" not in out, out


@pytest.mark.parametrize(
    "brand",
    ["Apple M4 Max", "Apple M1 (Virtual)", "VirtualApple @ 2.50GHz", "Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz"],
)
def test_the_name_of_a_processor_is_kept(probe, brand):
    sysctl = f"""case "$2" in machdep.cpu.brand_string) echo '{brand}' ;; *) exit 1 ;; esac"""
    out = probe(programs={"sysctl": sysctl}).communicate(timeout=100)[0]
    assert f"[Intel, {brand}]" in out, out


@pytest.mark.parametrize("part", ["1", "2"])
def test_a_program_asked_for_its_version_keeps_its_files_out_of_the_home(probe, part):
    # As newer programs do at any call, --version and --help among them.
    writes = """for d in . "$HOME" "${XDG_STATE_HOME:-$HOME}" "${XDG_CONFIG_HOME:-$HOME}" "${GH_CONFIG_DIR:-$HOME}" "${TMPDIR:-$HOME}"; do
  mkdir -p "$d/kept"; done; echo 'tool 7.8.9'"""
    names = ("claude", "gh", "git", "curl", "tar", "codex", "hc", "shasum", "ssh") if part == "1" else ("codex",)
    kept = probe.tmp / "person"
    kept.mkdir()
    own = {k: str(kept) for k in ("XDG_STATE_HOME", "XDG_CONFIG_HOME", "GH_CONFIG_DIR", "TMPDIR")}
    guard = 'case "$*" in *--version*|*--help*) ;; *) exit 1 ;; esac\n' if part == "2" else ""
    run = probe("--part", part, programs={name: guard + writes for name in names}, **own)
    out = run.communicate(timeout=100)[0]
    assert run.returncode == 0, out
    assert list(probe.home.iterdir()) == [] and list(kept.iterdir()) == [], out
    if part == "1":
        assert "program gh: found, elsewhere, version: 7.8.9" in out, out


def test_the_process_read_is_the_program_itself(probe):
    # Its pid, not that of a shell that started it: the script ends that pid, and nothing is left.
    seen = probe.tmp / "seen"
    node = f"""case "$*" in *--version*) exit 0 ;; esac
trap 'echo "$1 $3 ended by pid" > "{seen}"; exit 0' TERM
while :; do sleep 0.1; done"""
    run = probe(programs={"node": node})
    out = run.communicate(timeout=100)[0]
    assert run.returncode == 0 and "process/node-elsewhere" in out, out
    assert seen.read_text() == "-e argmark-2528 ended by pid\n"


def test_a_result_folder_that_cannot_be_made_is_not_named(probe):
    (probe.tmp / "file").write_text("")
    run = probe(str(probe.tmp / "file" / "acct-1234"))
    out = run.communicate(timeout=60)[0]
    assert run.returncode == 2 and "precondition-failed" in out
    silent(out)
    assert list(probe.home.iterdir()) == []


def test_a_missing_boundary_program_is_not_named(probe):
    run = probe(PROBE_SANDBOX_EXEC="/none/acct-1234")
    out = run.communicate(timeout=60)[0]
    assert run.returncode == 2 and "precondition-failed" in out
    silent(out)


@pytest.mark.parametrize("dry", ["", "1"])
@pytest.mark.parametrize("home", ["/none/acct-1234", ""])
def test_a_home_that_is_not_there_is_not_named(probe, dry, home):
    run = probe(HOME=home, PROBE_DRY_RUN=dry)
    out = run.communicate(timeout=60)[0]
    assert run.returncode == 2 and "precondition-failed" in out, out
    silent(out)


@pytest.mark.parametrize("name", ["a$(touch ran)", "a`touch ran`", "a$PATH", 'a"b', "a'b", "a\\b", "a\nb"])
def test_a_home_whose_path_would_be_read_as_code_is_refused(probe, name):
    home = probe.tmp / name
    home.mkdir()
    run = probe(HOME=str(home))
    out = run.communicate(timeout=60)[0]
    assert run.returncode == 2 and "precondition-failed" in out, out
    assert name not in out and list(home.iterdir()) == []


def test_a_codex_folder_with_a_quote_makes_no_profile(probe):
    folder = probe.tmp / 'a"b'
    folder.mkdir()
    (folder / "auth.json").write_text(SECRET)
    ran = '{"type":"command_execution","aggregated_output":"marker-2528"}'
    codex = f"""case "$*" in *--help*) exit 0 ;; esac; echo '{ran}'"""
    run = probe("--part", "2", programs={"codex": codex}, CODEX_HOME=str(folder))
    out = run.communicate(timeout=60)[0]
    assert "part2/codex/outside: YES" in out and "part2/codex/inside: NOT-RUN" in out, out
    silent(out)


def test_the_hook_holds_no_path_and_runs_in_a_home_with_a_space(probe):
    assert "../../given/read.pl" in PROBE.read_text()
    home = probe.tmp / "with space"
    home.mkdir()
    run = probe(programs={"seatbelt": 'shift 2; exec "$@"'}, HOME=str(home))
    out = run.communicate(timeout=60)[0]
    # Each system has its answer: on Linux the probe's perl says it is not macOS; on macOS it reads
    # git for real and answers in three lines, as a CI run showed (not seen by this change).
    if sys.platform == "darwin":
        said = [
            "git-from-hook-outside/program-file: YES (the program expected)",
            "git-from-hook-outside/arguments: YES (the mark is there)",
        ]
    else:
        said = ["git-from-hook-outside: NOT-JUDGED (known words in its output: not macOS;)"]
    assert run.returncode == 0 and all(s in out for s in said), out


def test_a_dry_run_does_not_print_the_value_of_tmpdir(probe):
    folder = probe.tmp / "acct-1234"
    folder.mkdir()
    run = probe(PROBE_DRY_RUN="1", TMPDIR=str(folder))
    out = run.communicate(timeout=60)[0]
    assert run.returncode == 0 and ": dry run" in out, out
    silent(out)
    assert list(folder.iterdir()) == []


def test_the_commit_of_part_1_reaches_no_other_repository(probe):
    real = probe.tmp / "real"
    git = ["git", "-c", "init.defaultBranch=main"]
    subprocess.run([*git, "init", "-q", str(real)], check=True)
    hook = real / ".git" / "hooks" / "pre-commit"
    hook.parent.mkdir(exist_ok=True)
    hook.write_text(f"#!/bin/sh\ntouch '{probe.tmp}/ran'\n")
    hook.chmod(0o755)
    before = sorted(str(p.relative_to(real)) for p in real.rglob("*"))
    run = probe(
        programs={"seatbelt": 'shift 2; exec "$@"'},
        GIT_DIR=str(real / ".git"),
        GIT_WORK_TREE=str(real),
        GIT_INDEX_FILE=str(real / ".git" / "index"),
        GIT_CONFIG_COUNT="2",
        GIT_CONFIG_KEY_0="core.hooksPath",
        GIT_CONFIG_VALUE_0=str(hook.parent),
        GIT_CONFIG_KEY_1="commit.gpgSign",
        GIT_CONFIG_VALUE_1="true",
    )
    out = run.communicate(timeout=100)[0]
    assert run.returncode == 0 and "git-from-hook-outside" in out, out
    assert "the hook wrote nothing" not in out, out
    assert sorted(str(p.relative_to(real)) for p in real.rglob("*")) == before
    assert not (probe.tmp / "ran").exists()


@pytest.mark.parametrize("sig", [signal.SIGINT, signal.SIGTERM, signal.SIGHUP])
@pytest.mark.parametrize("group", [True, False])
def test_a_stop_half_way_leaves_nothing(probe, sig, group):
    # codex starts a process in a session of its own, which a signal to the group does not reach.
    pids = probe.tmp / "pids"
    slow = f"""case "$*" in *--help*) exit 0 ;; esac
setsid sleep 77 & echo $! > '{pids}.new'; mv '{pids}.new' '{pids}'; echo $$ >> '{pids}'; sleep 76"""
    run = probe("--part", "2", programs={"codex": slow})
    for _ in range(200):
        if pids.exists() and len(pids.read_text().split()) == 2:
            break
        time.sleep(0.05)
    assert list(probe.home.iterdir()), "the scratch folder is there while it runs"
    (os.killpg if group else os.kill)(run.pid, sig)
    out = run.communicate(timeout=20)[0]
    assert run.returncode == 130, out
    assert list(probe.home.iterdir()) == []
    for pid in map(int, pids.read_text().split()):
        stat = Path(f"/proc/{pid}/stat")
        assert not stat.exists() or stat.read_text().rsplit(")", 1)[1].split()[0] == "Z"
