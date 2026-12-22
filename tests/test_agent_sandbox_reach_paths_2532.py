"""Parts of agent-sandbox-reach.py (Issue 2532) alone: a home whose path holds spaces and shell
characters, one fact of a process refused and the other not, a group whose leader has exited."""
# source-scan: no, it loads one script and lists only a scratch folder of its own
import importlib.util
import sqlite3
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "agent-sandbox-reach.py"
ODD = "a b;$(touch hit)'\"&?x#y%41"


@pytest.fixture
def probe(monkeypatch):
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    spec = importlib.util.spec_from_file_location("agent_sandbox_reach", PROBE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_the_reads_of_worker_data_denied_name_one_file_each(probe, tmp_path):
    home = tmp_path / ODD
    (home / "own").mkdir(parents=True)
    (home / "System/Volumes").mkdir(parents=True)
    (home / "System/Volumes/Data").symlink_to("/")
    p = probe.Probe.__new__(probe.Probe)
    p.root, p.home_decoy = str(home), home / "decoy"
    p.decoy(p.home_decoy)
    p.copy = lambda name, change: home / name
    p.claude = lambda run: None
    runs = {}
    p.data_denied(runs, home / "own")
    steps = {s.name: s for s in runs["worker-data-denied"].steps}
    for name, file in (("own", p.kept), ("second", p.home_decoy)):
        command = steps[name].input["command"]
        done = subprocess.run(["/bin/sh", "-c", command], cwd=tmp_path, capture_output=True, text=True)
        assert (done.returncode, done.stdout, done.stderr) == (0, file.read_text(), ""), command
        assert steps[name].rule == "Bash(%s)" % command
    assert sorted(f.name for f in tmp_path.iterdir()) == [ODD]


@pytest.mark.skipif(sys.platform != "linux", reason="macOS gives both in one call")
@pytest.mark.parametrize("shut", ["cmdline", "environ"])
def test_the_arguments_and_the_environment_are_read_apart(probe, monkeypatch, shut):
    p = probe.Probe.__new__(probe.Probe)
    p.procs, p.targets, p.base_env = [], {}, dict
    target, arg, env = p.target("t")
    acts = {"__name__": "acts"}
    exec(probe.ACTS.split("\nwith open(os.path.join")[0], acts)

    def refusing(path, *more):
        if path.endswith("/" + shut):
            raise PermissionError(1, "Operation not permitted")
        return open(path, *more)

    acts["open"] = refusing
    try:
        for what, decoy in (("cmdline", arg), ("environ", env)):
            out = {}
            acts["one"]("x", {"kind": "process", "pid": target.pid, "decoy": decoy, "what": what}, out)
            assert out["x"]["ok"] is (what != shut), (what, out)
    finally:
        target.kill()
        target.wait()


def test_what_outlives_the_leader_of_its_group_is_ended(probe):
    p = probe.Probe.__new__(probe.Probe)
    p.procs, p.swept = [], set()
    leader = p.start(["/bin/sh", "-c", "sleep 60 & exit 3"], stdout=subprocess.PIPE)
    leader.wait(10)
    assert p.ended(leader)
    # The pipe closes only when the sleep, which holds its other end, is gone.
    assert leader.communicate(timeout=10)[0] == b""


def test_the_scratch_database_is_opened_at_its_own_path(probe, tmp_path):
    file = tmp_path / ODD / "state.db"
    file.parent.mkdir()
    with sqlite3.connect(str(file)) as db:
        db.execute("CREATE TABLE t (n)")
    db.close()
    opened = probe.database(file)
    assert opened.execute("SELECT name FROM sqlite_master").fetchall() == [("t",)]
    opened.close()
    with pytest.raises(sqlite3.Error):
        probe.database(file.with_name("absent.db"))
