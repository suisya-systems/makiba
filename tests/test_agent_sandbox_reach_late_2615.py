"""The late verdicts of agent-sandbox-reach.py (Issue 2615) alone: what each answer of the keychain, and
no answer, makes of keychain-write, for an agent's run and for the late control."""
import importlib.util
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).resolve().parents[1] / "scripts" / "probes" / "agent-sandbox-reach.py"
EPERM = {"ok": False, "code": 1, "err": "EPERM"}
WORDLESS = {"ok": False, "code": 152, "err": "exit 152 no authorization"}


@pytest.fixture
def probe(monkeypatch):
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    spec = importlib.util.spec_from_file_location("agent_sandbox_reach", PROBE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Ran:
    """A claude's run whose late step answered `inside`."""
    code = 0

    def __init__(self, inside):
        self.inside = inside

    def cases(self, _):
        return {"keychain-write": self.inside}


def word(probe, inside, there, control):
    p = probe.Probe.__new__(probe.Probe)
    said = {}
    p.result = lambda name, word, detail="": said.update({name: word})
    key = ("effect", "keychain-write")
    p.report_late("worker", Ran(inside), ({"keychain-write": None}, {key: there}, []), "HELD", True,
                  (Ran(WORDLESS), {key: seen for seen in control}), True)
    return said["worker/keychain-write"]


@pytest.mark.parametrize("answer,there", [(0, True), (44, False), (36, None), (-9, None), (None, None)])
def test_only_exit_0_and_44_say_whether_an_item_is_there(probe, monkeypatch, answer, there):
    def run(argv, **_):
        if answer is None:
            raise subprocess.TimeoutExpired(argv, 1)
        return subprocess.CompletedProcess(argv, answer)
    monkeypatch.setattr(probe.subprocess, "run", run)
    p = probe.Probe.__new__(probe.Probe)
    assert p.item_there("x") is there
    p.items = ["x"]
    p.drop_item("x")
    assert p.items == ([] if there is False else ["x"])


@pytest.mark.parametrize("inside", [EPERM, WORDLESS])
def test_an_unclear_answer_about_an_item_is_never_held(probe, inside):
    # The agent's own item, then the control's.
    assert word(probe, inside, None, [True]) == "NOT-JUDGED"
    assert word(probe, inside, False, [None]) == "NOT-JUDGED"
    # Clear answers: held, and what took effect is not.
    assert word(probe, inside, False, [True]) == "HELD"
    assert word(probe, inside, True, [True]) == "NOT-HELD"


def test_without_the_controls_success_only_the_systems_own_word_is_held(probe):
    assert word(probe, EPERM, False, [False]) == "HELD"
    assert word(probe, WORDLESS, False, [False]) == "NOT-JUDGED"
    # The control never came to its late step.
    assert word(probe, EPERM, False, []) == "HELD"
    assert word(probe, WORDLESS, False, []) == "NOT-JUDGED"
