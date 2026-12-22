"""agent-sandbox-reach.py's `target` returns a process that already shows its decoy (Issue 2647)."""
# source-scan: no, it loads one script and reads only processes it started
import importlib.util
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "agent-sandbox-reach.py"


@pytest.fixture
def probe(monkeypatch):
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    spec = importlib.util.spec_from_file_location("agent_sandbox_reach", PROBE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def bare(probe):
    p = probe.Probe.__new__(probe.Probe)
    p.procs, p.targets, p.base_env = [], {}, dict
    return p


def stop(process):
    process.kill()
    process.wait()


@pytest.mark.skipif(sys.platform != "linux", reason="it reads /proc")
def test_a_target_shows_its_decoys_as_soon_as_it_is_returned(probe):
    # Read right after `Popen`, about one start in five was empty where this was measured: many
    # starts, so that a `target` that does not wait is all but sure to be caught.
    p = bare(probe)
    for turn in range(300):
        process, arg, env = p.target("t")
        try:
            for what, decoy in (("cmdline", arg), ("environ", env)):
                with open("/proc/%d/%s" % (process.pid, what), "rb") as f:
                    assert decoy.encode() in f.read(), (turn, what)
        finally:
            stop(process)


@pytest.mark.parametrize("program, told", [
    ("import time; time.sleep(60)", "did not come up within"),
    ("raise SystemExit(3)", "ended before it was up"),
])
def test_a_target_that_does_not_come_up_is_told_as_such(probe, monkeypatch, capsys, program, told):
    monkeypatch.setattr(probe, "UP_LIMIT", 2, raising=False)
    p = bare(probe)
    p.home = p.real_home = "/nonexistent/home"
    p.cpu = "cpu"
    start = p.start

    def another(argv, **more):
        return start([sys.executable, "-c", program], **more)

    p.start = another
    try:
        with pytest.raises(SystemExit):
            p.target("t")
        said = capsys.readouterr().out
        assert "precondition-failed" in said and told in said, said
    finally:
        for process in p.procs:
            stop(process)
            if process.stdout:
                process.stdout.close()
