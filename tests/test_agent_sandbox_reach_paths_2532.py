"""agent-sandbox-reach.py (Issue 2532) in a home whose path holds spaces and shell characters."""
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
