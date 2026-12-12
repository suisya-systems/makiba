"""Issue 1718: one command, tools/source_scans.py, runs every check that scans tracked files.

- Every test that lists files of the checkout is classified; an unclassified one is named.
- The command runs the three tools and the scanning targets, all of them after a failure.
- It runs nothing when a git-listing scan would miss an untracked file, or cargo-nextest is missing.
- The worker's rules say to run it before the test commit.
"""
# source-scan: no, the command runs the completeness check itself
import importlib.util
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
# A new test that lists files of the checkout, as the recognition rule reads it.
LISTS = 'const ROOT: &str = env!("CARGO_MANIFEST_DIR");\nfn f() { std::fs::read_dir(ROOT); }\n'
LISTS_PY = "ROOT = __file__\nfor f in ROOT.rglob('*'):\n    pass\n"
TOOLS = ["check_language.py", "check_test_executables.py", "shell_lint.py"]


def load():
    spec = importlib.util.spec_from_file_location("source_scans", ROOT / "tools" / "source_scans.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def write(base, rel, text=""):
    p = base / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text, encoding="utf-8")
    return p


def git(base, *args):
    subprocess.run(["git", "-C", str(base), *args], check=True, capture_output=True)


@pytest.fixture
def repo(tmp_path, monkeypatch):
    """A scratch git repository holding every file the command's tables name, all added."""
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", "/dev/null")
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    sc = load()
    for rel in [*sc.SCANS, *sc.NOT_SCANS]:
        write(tmp_path, rel)
    masks = (ROOT / "src/daemon/run_repo.rs").read_text(encoding="utf-8")
    write(tmp_path, "src/daemon/run_repo.rs", masks)
    git(tmp_path, "init", "-q")
    git(tmp_path, "add", "-A")
    return tmp_path


class Runner:
    """Records what the command runs; a call holding one of `failing` exits 1."""

    def __init__(self, failing=()):
        self.calls, self.failing = [], failing

    def __call__(self, argv):
        self.calls.append(argv)
        return 1 if any(word in part for word in self.failing for part in argv) else 0

    def tools(self):
        return [Path(a[1]).name for a in self.calls if len(a) == 2 and a[1].startswith("tools/")]

    def cargo(self):
        return [a for a in self.calls if a[:3] == ["cargo", "nextest", "run"]]


def test_the_repository_classifies_every_scanning_test():
    problems, selected = load().classify(ROOT)
    assert problems == []
    assert {
        "tests/no_terminal_tools.rs",
        "tests/docs_design_moved.rs",
        "tests/skills_roles_name_no_design_docs.rs",
    } <= set(selected)


@pytest.mark.parametrize("name, text, mark", [
    ("tests/new_scan.rs", LISTS, "//"),
    ("tests/test_new_scan.py", LISTS_PY, "#"),
])
def test_a_new_scanning_test_outside_the_set_is_named_until_classified(tmp_path, name, text, mark):
    sc = load()

    def classify(body):
        write(tmp_path, name, body)
        return sc.classify(tmp_path, scans=[], not_scans={})

    problems, selected = classify(text)
    assert len(problems) == 1 and problems[0].startswith(name), problems
    assert selected == []
    assert classify(f"{mark} source-scan: yes\n{text}") == ([], [name])
    assert classify(f"{mark} source-scan: no, only a scratch folder\n{text}") == ([], [])
    problems, _ = classify(f"{mark} source-scan: no\n{text}")
    assert len(problems) == 1 and "reason" in problems[0], problems


def test_a_table_that_names_no_file_and_a_marker_against_a_table_are_reported(tmp_path):
    sc = load()
    write(tmp_path, "tests/a.rs", "// source-scan: no, because\n")
    write(tmp_path, "tests/b.rs", "// source-scan: yes\n")
    problems, _ = sc.classify(tmp_path, scans=["tests/a.rs", "tests/gone.rs"], not_scans={"tests/b.rs": "x"})
    assert sorted(p.split(":")[0] for p in problems) == ["tests/a.rs", "tests/b.rs", "tests/gone.rs"], problems


def test_the_command_runs_every_step_also_after_a_failure(repo):
    sc = load()
    write(repo, "tests/test_marked.py", "# source-scan: yes\n")
    git(repo, "add", "-A")
    good = Runner()
    assert sc.main(repo, good) == 0
    bad = Runner(failing=["check_language.py"])
    assert sc.main(repo, bad) == 1
    for run in (good, bad):
        assert run.tools() == TOOLS
        (cargo,) = run.cargo()
        assert "--locked" in cargo and "--no-fail-fast" in cargo
        named = [cargo[i + 1] for i, a in enumerate(cargo) if a == "--test"]
        assert named == sorted(Path(rel).stem for rel in sc.SCANS)
        assert [a[-1] for a in run.calls if "pytest" in a] == ["tests/test_marked.py"]
    assert sc.main(repo, Runner(failing=["pytest"])) == 1
    assert sc.main(repo, Runner(failing=["--no-fail-fast"])) == 1


def test_the_command_fails_on_an_unclassified_scanning_test(repo):
    sc = load()
    write(repo, "tests/new_scan.rs", LISTS)
    git(repo, "add", "-A")
    run = Runner()
    assert sc.main(repo, run) == 1
    assert run.tools() == TOOLS and len(run.cargo()) == 1


@pytest.mark.parametrize("rel, text, mode", [
    ("tests/new_target.rs", "fn main() {}\n", 0o644),
    ("goals/example.json", "{}\n", 0o644),
    ("goals/empty.json", "", 0o444),
])
def test_the_command_refuses_an_untracked_file(repo, capsys, rel, text, mode):
    sc = load()
    write(repo, rel, text).chmod(mode)
    run = Runner()
    assert sc.main(repo, run) == 2
    err = capsys.readouterr().err
    assert "git add -N" in err and rel in err, err
    assert run.tools() == [] and run.cargo() == []
    git(repo, "add", "-N", "--", rel)
    assert sc.main(repo, Runner()) == 0


def test_the_command_passes_over_a_sandbox_placeholder(repo):
    sc = load()
    write(repo, ".mcp.json").chmod(0o444)
    write(repo, ".claude/settings.json").chmod(0o444)
    assert sc.main(repo, Runner()) == 0
    write(repo, ".bashrc", "x\n")
    assert sc.main(repo, Runner()) == 2


def test_the_command_runs_nothing_without_cargo_nextest(repo, capsys):
    sc = load()
    run = Runner(failing=["--version"])
    assert sc.main(repo, run) == 2
    assert "scripts/install-nextest.sh" in capsys.readouterr().err
    assert run.tools() == [] and run.cargo() == []


def test_the_worker_rules_say_to_run_it_before_the_test_commit():
    rules = (ROOT / "roles/worker/rules.md").read_text(encoding="utf-8")
    section = rules.split("\n## Test first\n")[1].split("\n## ")[0]
    first_step = next(line for line in section.splitlines() if line.startswith("1. "))
    for words in ["tools/source_scans.py", "`git add -N`", "`python3 tools/source_scans.py`"]:
        assert words in first_step, words
