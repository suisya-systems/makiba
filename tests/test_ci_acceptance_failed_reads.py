"""Each failed-read case of test_ci_acceptance_approval catches its own break (Issue 679).

tests/test_ci_acceptance_approval.py runs the acceptance job's read step with a stand-in `gh` and
checks that a read that fails leaves the approvals folder empty, in three cases: gh fails, the JSON
is malformed, a page is not a list. A case tests what its name says only when the read step broken
in exactly that way lets it fail: here the read step is broken one way per case (gh's exit status
ignored, a decode error read as the end of the pages, a page that is not a list skipped), and that
case of the existing test must then fail, with the good page the stand-in prints before the bad part
written to the folder.

The existing test file is loaded by path under a module name of its own, and its `read_step` is
replaced for the call only.
"""

import importlib.util
from pathlib import Path

import pytest

APPROVAL_TEST = Path(__file__).resolve().parent / "test_ci_acceptance_approval.py"


def load_approval():
    spec = importlib.util.spec_from_file_location("ci_acceptance_approval_under_break", APPROVAL_TEST)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


approval = load_approval()

GH = 'gh api --paginate "repos/$GITHUB_REPOSITORY/issues/$PR/comments?per_page=100" > "$RUNNER_TEMP/comments.json"'
BREAKS = {
    "gh fails": ("if " + GH + " \\", "if { " + GH + " || true; } \\"),
    "malformed json": (
        "    page, pos = dec.raw_decode(text, pos)\n",
        "    try:\n        page, pos = dec.raw_decode(text, pos)\n    except ValueError:\n        break\n",
    ),
    "not a list": ('        sys.exit("a page of comments is not a list")\n', "        continue\n"),
}


@pytest.mark.parametrize("case", sorted(BREAKS))
def test_each_failed_read_case_catches_its_own_break(tmp_path, monkeypatch, case):
    run = approval.read_step()["run"]
    old, new = BREAKS[case]
    assert run.count(old) == 1, case
    monkeypatch.setattr(approval, "read_step", lambda: {"run": run.replace(old, new)})
    with pytest.raises(AssertionError):
        approval.test_a_read_that_fails_leaves_the_folder_empty_and_succeeds(tmp_path, case)
    assert sorted(p.name for p in (tmp_path / "runner" / "approvals").iterdir()) == ["21"]


def test_the_break_cases_are_the_failed_read_cases():
    marks = [
        m
        for m in approval.test_a_read_that_fails_leaves_the_folder_empty_and_succeeds.pytestmark
        if m.name == "parametrize" and m.args[0] == "case"
    ]
    assert len(marks) == 1
    assert sorted(marks[0].args[1]) == sorted(BREAKS)
