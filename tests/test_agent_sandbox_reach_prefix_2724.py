"""agent-sandbox-reach.py with settings that name the program every command starts through (Issue 2724):
the program is linked where the settings say, and the late control's commands go without it. Settings
that name none are asked as before."""
# source-scan: no, it loads one script and lists only a temporary folder
import importlib.util
import json
import os
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "agent-sandbox-reach.py"
PREFIX = "CLAUDE_CODE_SHELL_PREFIX"


@pytest.fixture
def probe(monkeypatch):
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    spec = importlib.util.spec_from_file_location("agent_sandbox_reach", PROBE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def prepared(probe, work, named):
    """A probe whose makibad has written the settings of two roles, each naming `named` if any."""
    p = probe.Probe.__new__(probe.Probe)
    p.work = work
    (work / "state/settings").mkdir(parents=True)
    (work / "share").mkdir()
    p.opts = type("Opts", (), {"makiba": str(work / "bin/makiba")})()
    p.files, p.lists, p.folders = {}, {}, {}
    for role in ("worker", "secretary"):
        env = {"TMPDIR": str(work), **({PREFIX: named} if named else {})}
        p.files[role] = work / "state/settings" / (role + ".json")
        p.files[role].write_text(json.dumps(
            {"env": env, "sandbox": {"enabled": True, "filesystem": {}}}))
        p.lists[role], p.folders[role] = {}, work
    # Its settings were refused: there is no file of it, and it is not in `lists`.
    p.files["curator"] = work / "state/settings/none.json"
    return p


def test_the_program_the_settings_name_is_linked_to_the_given_makiba(probe, tmp_path):
    named = tmp_path / "share/makiba-agent-shell"
    p = prepared(probe, tmp_path, str(named))
    p.link_agent_shell()
    assert os.readlink(named) == p.opts.makiba
    p.link_agent_shell()   # what is there is left
    assert os.listdir(tmp_path / "share") == [named.name]


def test_nothing_is_linked_outside_the_scratch_share_folder_or_when_none_is_named(probe, tmp_path):
    outside = tmp_path / "elsewhere/program"
    outside.parent.mkdir()
    for turn, named in enumerate((str(outside), None)):
        p = prepared(probe, tmp_path / str(turn), named)
        p.link_agent_shell()
        assert os.listdir(p.work / "share") == []
    assert os.listdir(outside.parent) == []


@pytest.mark.parametrize("named", ["share/makiba-agent-shell", None])
def test_the_late_control_keeps_its_connection(probe, tmp_path, named):
    named = named and str(tmp_path / named)
    p = prepared(probe, tmp_path, named)
    p.late_steps = lambda *_: ({"kickstart": None}, {}, [])
    runs = {}
    p.late_control(runs, None, None)
    control = json.loads(Path(runs["late-control"].settings).read_text())
    assert PREFIX not in control["env"]
    assert control["sandbox"]["enabled"] is False
    # The role's own settings are as makibad wrote them.
    worker = json.loads(p.files["worker"].read_text())
    assert worker["env"].get(PREFIX) == named
    assert worker["sandbox"]["enabled"] is True


def test_the_probe_links_it_once_the_settings_are_read(probe):
    # `settings` needs a makibad; that it makes the call is read from its code.
    assert "link_agent_shell" in probe.Probe.settings.__code__.co_names
