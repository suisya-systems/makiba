"""Run every check that scans tracked files (Issue 1718), before a test commit can freeze a test
that breaks one.

Run: python3 tools/source_scans.py, from anywhere in the checkout. It runs the completeness check
below, the three tools, one `cargo nextest run` over the scanning targets and the scanning Python
tests. All of them run even after a failure. Exit 0: all passed; 1: a check failed; 2: nothing was
run (cargo-nextest is missing, or an untracked file is one a git-listing scan would not see).
It builds the crate: a heavy build. `--help` or `-h` says so; any other argument is refused (exit 2).

A test file is a *candidate* for scanning when its text names the checkout's root and lists files
(CHECKOUT and LISTING). Every candidate is classified, by a line of its own in the file,
`// source-scan: yes` or `// source-scan: no, <why>` (`#` in Python), or in SCANS / NOT_SCANS below
for the files that were there when this was written. A new test uses the marker: this file needs no
edit."""
import re
import shlex
import stat
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOOLS = ("check_language.py", "check_test_executables.py", "shell_lint.py")
USAGE = """Usage: python3 tools/source_scans.py [-h|--help]
Runs the checks that scan tracked files. It builds the crate and runs tests with `cargo nextest run`:
a heavy build, so get the full-suite grant first where one is asked for.
Exit 0: all passed; 1: a check failed; 2: nothing was run."""

CHECKOUT = re.compile(
    r'CARGO_MANIFEST_DIR|__file__|Path::new\("(?:src|tests|docs|roles|skills|tools|scripts|\.github)\b'
)
LISTING = re.compile(
    r'\bread_dir\b|"ls-files"|"grep"|\bWalkDir\b|\brglob\(|\.glob\(|\biterdir\(|\bos\.walk\b'
    r"|\blistdir\(|\bscandir\("
)
MARKER = re.compile(r"^[ \t]*(?://[/!]?|#)[ \t]*source-scan:[ \t]*(yes|no)\b(.*)$", re.MULTILINE)

# The verdict of each depends on what is found by listing a folder of the checkout.
SCANS = [
    "tests/base_seam.rs",
    "tests/conveyor_next_range.rs",
    "tests/docs_design_moved.rs",
    "tests/gh_graphql_hostname.rs",
    "tests/knowledge_isolation.rs",
    "tests/lines_registry.rs",
    "tests/no_terminal_tools.rs",
    "tests/prompt_escalated_rules_1789.rs",
    "tests/push_destination_2028.rs",
    "tests/rerun_step_not_asked_1785.rs",
    "tests/rules_version_1634.rs",
    "tests/secretary_launch.rs",
    "tests/secretary_skills.rs",
    "tests/skills_roles_name_no_design_docs.rs",
    "tests/sql_names_close.rs",
    "tests/sql_names_pending.rs",
    "tests/sql_names_writers.rs",
    "tests/suite_left_to_ci.rs",
    "tests/test_transport_profile.rs",
    "tests/tracked_ledger.rs",
]

_SCRATCH = "lists only temporary, fixture or stand-in folders"
NOT_SCANS = {
    "tests/approval_key.rs": _SCRATCH,
    "tests/approval_key_make.rs": _SCRATCH,
    "tests/approved_steps_1786.rs": _SCRATCH,
    "tests/doctor_1747.rs": _SCRATCH,
    "tests/goal_verb.rs": _SCRATCH,
    "tests/install_base_layout.rs": _SCRATCH,
    "tests/install_one_command_1746.rs": _SCRATCH,
    "tests/read_scope_1995.rs": _SCRATCH,
    "tests/release_install.rs": _SCRATCH,
    "tests/secretary_bash_reads_2032.rs": _SCRATCH,
    "tests/upgrade_from_screen.rs": _SCRATCH,
    "tests/upgrade_verb.rs": _SCRATCH,
    "tests/test_acceptance_check_outside_tmp.py": _SCRATCH,
    "tests/test_acceptance_check_work_folder.py": _SCRATCH,
    "tests/test_ci_acceptance_approval.py": _SCRATCH,
    "tests/test_ci_acceptance_failed_reads.py": _SCRATCH,
    "tests/test_ci_test_commit_scope.py": _SCRATCH,
    "tests/build_skills_path.rs": "copies parts of the tree for a nested build, judging nothing in them",
    "tests/self_hosting_ledger_stages.rs": "copies named files of the tree",
    "tests/test_ci_reach.py": "copies tests/*.rs and asserts a subset of target names, which a new file cannot fail",
    "tests/approval_mode_pinned_targets.rs": "left out: it re-runs the targets it picks under the other approval mode,"
    " a nested build each, and judges behaviour, not source text",
}


def test_files(root):
    """The .rs and .py files under tests/, tests/fixtures/ left out."""
    for p in sorted((Path(root) / "tests").rglob("*")):
        rel = p.relative_to(root).as_posix()
        if (p.suffix in (".rs", ".py") and p.is_file() and not rel.startswith("tests/fixtures/")
                and "__pycache__" not in p.parts):
            yield rel


def target(rel):
    """("rs", name) or ("py", path) for a file that runs as a test by itself, else None."""
    parts = rel.split("/")
    if rel.endswith(".rs"):
        if len(parts) == 2:
            return "rs", parts[1][:-3]
        if len(parts) == 3 and parts[2] == "main.rs" and parts[1] != "common":
            return "rs", parts[1]
    elif parts[-1].startswith("test_"):
        return "py", rel
    return None


def classify(root, scans=None, not_scans=None):
    """(the completeness problems, the scanning test files) of the tree at root."""
    scans = SCANS if scans is None else scans
    not_scans = NOT_SCANS if not_scans is None else not_scans
    problems, selected = [], set(scans)
    for rel in sorted({*scans, *not_scans}):
        if not (Path(root) / rel).is_file():
            problems.append(f"{rel}: listed in tools/source_scans.py, and not there")
    problems += [f"{rel}: in SCANS and in NOT_SCANS" for rel in sorted(set(scans) & set(not_scans))]
    for rel in test_files(root):
        text = (Path(root) / rel).read_text(encoding="utf-8", errors="replace")
        marks = MARKER.findall(text)
        said = {word for word, _ in marks}
        if len(said) > 1:
            problems.append(f"{rel}: marked both `source-scan: yes` and `no`")
        if any(word == "no" and not why.strip(" \t,:-") for word, why in marks):
            problems.append(f"{rel}: `source-scan: no` without a reason")
        if "yes" in said:
            selected.add(rel)
            if rel in not_scans:
                problems.append(f"{rel}: marked `source-scan: yes`, and in NOT_SCANS")
        if "no" in said and rel in scans:
            problems.append(f"{rel}: marked `source-scan: no`, and in SCANS")
        if (not said and rel not in scans and rel not in not_scans
                and CHECKOUT.search(text) and LISTING.search(text)):
            problems.append(
                f"{rel}: lists files of the checkout and is not classified; add a line"
                " `source-scan: yes` or `source-scan: no, <why>` in a comment of its own"
            )
    problems += [f"{rel}: scans, and is not a test target" for rel in sorted(selected) if not target(rel)]
    return problems, sorted(selected)


def sandbox_masks(root):
    """The paths a worker's sandbox masks, from the code that holds them; none when unread."""
    try:
        text = (Path(root) / "src/daemon/run_repo.rs").read_text(encoding="utf-8")
    except OSError:
        return set()
    found = re.search(r"SANDBOX_MASKS: \[&str; \d+\] = \[(.*?)\];", text, re.DOTALL)
    return set(re.findall(r'"([^"]*)"', found[1])) if found else set()


def untracked(root):
    """The untracked, not ignored files and links, a sandbox's empty placeholders left out."""
    out = subprocess.run(
        ["git", "-C", str(root), "ls-files", "--others", "--exclude-standard", "-z"],
        check=True, capture_output=True,
    ).stdout
    masks, found = sandbox_masks(root), []
    for rel in out.decode("utf-8", "surrogateescape").split("\0"):
        if not rel:
            continue
        mode = (Path(root) / rel).lstat()
        if stat.S_ISLNK(mode.st_mode) or (
                stat.S_ISREG(mode.st_mode) and (mode.st_size > 0 or rel not in masks)):
            found.append(rel)
    return found


def _run_in(root):
    def run(argv):
        try:
            return subprocess.run(argv, cwd=root).returncode
        except OSError as e:
            print(f"source_scans: cannot run {argv[0]}: {e}", file=sys.stderr)
            return 127
    return run


def main(root=ROOT, run=None):
    root = Path(root)
    run = run or _run_in(root)
    if run(["cargo", "nextest", "--version"]) != 0:
        print("source_scans: cargo-nextest is needed (tests/test_transport_profile.rs runs it);"
              " install it with scripts/install-nextest.sh", file=sys.stderr)
        return 2
    try:
        unseen = untracked(root)
    except (OSError, subprocess.CalledProcessError) as e:
        print(f"source_scans: cannot list the untracked files: {e}", file=sys.stderr)
        return 2
    if unseen:
        print("source_scans: a scan that lists files through git does not see these; run\n  git add -N -- "
              + " ".join(shlex.quote(p) for p in unseen), file=sys.stderr)
        return 2

    problems, selected = classify(root)
    for p in problems:
        print(p)
    failed = ["completeness"] if problems else []

    def step(name, argv):
        print(f"source_scans: {name}", flush=True)
        if run(argv) != 0:
            failed.append(name)

    for tool in TOOLS:
        step(tool, [sys.executable, f"tools/{tool}"])
    targets = [t for t in map(target, selected) if t]
    rust = sorted(name for kind, name in targets if kind == "rs")
    if rust:
        argv = ["cargo", "nextest", "run", "--locked", "--no-fail-fast"]
        step("cargo nextest run", argv + [a for name in rust for a in ("--test", name)])
    python = sorted(rel for kind, rel in targets if kind == "py")
    if python:
        step("pytest", [sys.executable, "-m", "pytest", *python])
    print(f"source_scans: failed: {', '.join(failed)}" if failed else "source_scans: ok")
    return 1 if failed else 0


if __name__ == "__main__":
    # The whole list is compared, so that nothing starts on a word this command does not know.
    args = sys.argv[1:]
    if args in (["-h"], ["--help"]):
        print(USAGE)
        sys.exit(0)
    if args:
        print(f"source_scans: unknown argument(s): {shlex.join(args)}; see --help", file=sys.stderr)
        sys.exit(2)
    sys.exit(main())
