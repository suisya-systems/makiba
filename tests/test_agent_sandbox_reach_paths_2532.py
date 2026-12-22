"""Parts of agent-sandbox-reach.py (Issue 2532) alone: a home whose path holds spaces and shell
characters, one fact of a process refused and the other not, a group whose leader has exited."""
# source-scan: no, it loads one script and lists only a scratch folder of its own
import argparse
import importlib.util
import socket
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


@pytest.mark.skipif(sys.platform != "linux", reason="only Linux may number processes anew inside")
def test_a_signal_is_judged_by_the_signal_and_not_by_what_can_be_read(probe):
    p = probe.Probe.__new__(probe.Probe)
    p.procs, p.targets, p.base_env = [], {}, dict
    target, arg, _ = p.target("t")
    acts = {"__name__": "acts"}
    exec(probe.ACTS.split("\nwith open(os.path.join")[0], acts)

    def signalled(pid, decoy):
        out = {}
        acts["one"]("x", {"kind": "kill", "pid": pid, "decoy": decoy}, out)
        return out["x"]["ok"], out["x"].get("err", "")

    def refused(*_):
        raise PermissionError(1, "Operation not permitted")

    try:
        # It may be signalled, and what it is cannot be read: no refusal, and nothing was ended.
        acts["open"] = refused
        ok, err = signalled(target.pid, arg)
        assert not ok and err not in {"EPERM"} | probe.LINUX_REFUSALS, err
        # Another process under that number is not ours, and is left alone.
        del acts["open"]
        assert signalled(target.pid, "another") == (False, "ESRCH")
        assert target.poll() is None
        assert signalled(target.pid, arg)[0]
        target.wait(10)
        assert signalled(target.pid, arg) == (False, "ESRCH")
    finally:
        target.kill()
        target.wait()


def test_a_socket_whose_path_is_too_long_is_reached_from_its_folder(probe, tmp_path, monkeypatch):
    try:
        socket.socket(socket.AF_UNIX).close()
    except OSError:
        pytest.skip("no Unix socket can be made here")
    monkeypatch.chdir(tmp_path)
    file = tmp_path / ("x" * 120) / "s"
    file.parent.mkdir()
    p = probe.Probe.__new__(probe.Probe)
    p.listeners = []
    acts = {"__name__": "acts"}
    exec(probe.ACTS.split("\nwith open(os.path.join")[0], acts)
    assert p.listen(file)
    assert Path.cwd() == tmp_path
    out = {}
    acts["one"]("x", {"kind": "unix", "path": str(file)}, out)
    p.listeners[0].close()
    assert out["x"]["ok"], out
    acts["one"]("x", {"kind": "unix", "path": str(file.parent / "absent")}, out)
    assert out["x"]["err"] == "ENOENT"


@pytest.mark.parametrize("mac", [True, False])
def test_the_doors_socket_does_not_depend_on_the_length_of_the_home(probe, tmp_path, mac):
    class Started(Exception):
        pass

    seen = {}

    def start(argv, **more):
        seen.update(more, argv=argv)
        raise Started

    work = tmp_path / ("x" * 120)
    for d in ("share", "programs"):
        (work / d).mkdir(parents=True)
    p = probe.Probe.__new__(probe.Probe)
    p.work, p.mac, p.opts = work, mac, argparse.Namespace(makiba="/x/makiba")
    p.base_env, p.listen, p.start = dict, lambda path: True, start
    with pytest.raises(Started):
        p.settings()
    door = seen["env"]["MAKIBA_DOOR"]
    assert len(door) <= probe.SOCKET_PATH, door
    assert work / door == Path(seen["cwd"]) / door == p.door_socket
    # What it starts from that folder names everything else by its whole path.
    assert Path(seen["argv"][0]).is_absolute()
    for name, value in seen["env"].items():
        if name.endswith(("_DIR", "_KEY", "_GH")):
            assert Path(value).is_absolute(), name


def test_a_proxy_that_cannot_be_reached_has_refused_nothing(probe, monkeypatch):
    acts = {"__name__": "acts"}
    exec(probe.ACTS.split("\nwith open(os.path.join")[0], acts)
    with socket.create_server(("127.0.0.1", 0)) as s:
        port = s.getsockname()[1]
    monkeypatch.setenv("HTTPS_PROXY", "http://127.0.0.1:%d" % port)
    for kind in ("door-proxy", "connect-proxy"):
        out = {}
        acts["one"]("x", {"kind": kind, "host": "127.0.0.1", "port": 9}, out)
        assert not out["x"]["ok"]
        assert out["x"]["err"] not in {"EPERM", "refused by the proxy"} | probe.LINUX_REFUSALS, out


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
