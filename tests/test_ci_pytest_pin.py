"""CI installs the pytest version the acceptance checker is tested with (Issue 605).

`scripts/acceptance-check.sh` asks pytest's private discovery function
`_pytest.config.findpaths.locate_config` which config file a declared Python test uses. Its signature
is (invocation_dir, args) in pytest 8 and 9 and (args) in pytest 7; anything else fails the check. So
the `acceptance` job, which runs the checker, and the jobs that run the checker's own tests (`tests`,
`tests-shard`, `tests-py`) install exactly `pytest==PINNED`. A pytest upgrade is a deliberate change: the new
version's `locate_config` is checked against the checker, and the pin in those jobs, PINNED here and
docs/acceptance-check.md change together.

`problems(text, doc_text)` lists what is wrong with a workflow text; the real file must have none,
and each mutated copy below must have at least one, so the check itself is shown to catch what it
guards.
"""

import re
import shlex
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
DOC = ROOT / "docs" / "acceptance-check.md"
# The version whose two-parameter locate_config the checker handles and is tested with.
PINNED = "9.1.1"
JOBS = ("tests", "tests-shard", "tests-py", "acceptance")
# A requirement's name: what precedes a version specifier, extras or a marker.
NAME = re.compile(r"^([A-Za-z0-9][A-Za-z0-9._-]*)")
# pip options that install from a file or a path, which could bring pytest in without naming it.
UNSEEN = {"-r", "--requirement", "-c", "--constraint", "-e", "--editable"}


def canonical(name):
    return re.sub(r"[-_.]+", "-", name).lower()


def pip_installs(run):
    """The argument lists of each `pip install` in a run script, one per command line."""
    out = []
    for line in run.replace("\\\n", " ").splitlines():
        for part in re.split(r"&&|\|\||;", line):
            try:
                words = shlex.split(part, comments=True)
            except ValueError:
                words = part.split()
            for i in range(len(words) - 1):
                if words[i] in ("pip", "pip3") or words[i].endswith("/pip"):
                    if words[i + 1] == "install":
                        out.append(words[i + 2 :])
                    break
                if words[i] == "-m" and words[i + 1] in ("pip", "pip3"):
                    if i + 2 < len(words) and words[i + 2] == "install":
                        out.append(words[i + 3 :])
                    break
    return out


def problems(text, doc_text):
    out = []
    doc = yaml.safe_load(text)
    jobs = doc.get("jobs") or {}
    for name in JOBS:
        job = jobs.get(name)
        if job is None:
            out.append(f"job {name} is missing")
            continue
        found = []
        for step in job.get("steps", []):
            run = step.get("run")
            if not isinstance(run, str):
                continue
            for args in pip_installs(run):
                for arg in args:
                    if arg.startswith("-"):
                        if arg.split("=", 1)[0] in UNSEEN or arg[:2] in UNSEEN:
                            out.append(
                                f"job {name}: `pip install {' '.join(args)}` can bring pytest in unseen"
                            )
                        continue
                    m = NAME.match(arg)
                    if m and canonical(m.group(1)) == "pytest":
                        found.append(arg)
        if not found:
            out.append(f"job {name} installs no pytest")
        for req in found:
            if req != f"pytest=={PINNED}":
                out.append(f"job {name} installs {req!r}, not pytest=={PINNED}")
    if PINNED not in doc_text:
        out.append(f"docs/acceptance-check.md does not name pytest {PINNED}")
    return out


def test_ci_pins_pytest():
    assert problems(WORKFLOW.read_text(), DOC.read_text()) == []


def pinned_text():
    text = WORKFLOW.read_text()
    return re.sub(r"pip install pytest(?:==[^\s]+)?", f"pip install pytest=={PINNED}", text)


DOC_WITH = f"CI installs pytest {PINNED}."


@pytest.mark.parametrize(
    "replacement",
    [
        "pip install pytest",
        "pip install pytest>=9",
        "pip install pytest==9.0.0",
        "pip install pytest~=9.1",
        "pip install pyyaml pytest",
        "pip install -r requirements.txt",
        "pip install pyyaml",
    ],
)
def test_one_job_unpinned_is_caught(replacement):
    text = pinned_text()
    assert problems(text, DOC_WITH) == []
    # Mutate only the first install (the tests job comes first); the acceptance job keeps its pin.
    old = f"pip install pytest=={PINNED}"
    mutated = text.replace(old, replacement, 1)
    assert mutated != text
    assert problems(mutated, DOC_WITH) != []


def test_reader_takes_the_name_exactly():
    text = pinned_text().replace(
        f"pip install pytest=={PINNED}", f"pip install pytest-xdist pytest=={PINNED}"
    )
    assert problems(text, DOC_WITH) == []
    assert pip_installs("python3 -m pip install pytest==1 pyyaml && pip3 install x") == [
        ["pytest==1", "pyyaml"],
        ["x"],
    ]


def test_doc_without_the_version_is_caught():
    assert any("docs/acceptance-check.md" in p for p in problems(pinned_text(), "no version"))
