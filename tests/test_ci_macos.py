"""CI builds, lints and tests makiba on macOS (Issue 2530).

The job `macos` of `.github/workflows/ci.yml` runs clippy, the whole Rust suite on the real base, the
doctests and the Python tests on `macos-15`. `docs/macos-left-out.txt` names the tests that cannot
pass there yet; the job's verdict lets those fail and nothing else.

`problems(text)` lists what is wrong with a workflow text: the real file must have none, and each
changed copy below at least one. The steps' scripts are taken from the file and run with bash on
stand-in programs and made-up reports; nothing here runs on macOS.
"""

import json
import re
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
LEFT_OUT = "docs/macos-left-out.txt"
REPORTS = [f"target/nextest/ci/{f}" for f in ("list.json", "junit.xml", "pytest.xml")]
CLIPPY = "cargo clippy --locked --all-targets -- -D warnings"
SUITE = "MAKIBA_TEST_REAL_BASE=1 cargo nextest run --locked --profile ci --no-fail-fast || status=$?"
LIST = 'cargo nextest list --locked --profile ci --message-format json > "$dir/list.json"'
# Prints what a passing test says (Issue 2529); the suite judges the same tests.
FACTS = (
    "cargo nextest run --locked --no-fail-fast --success-output immediate --test process_facts_2529"
    " || [ $? -eq 100 ]"
)
PYTEST ='python3 -m pytest -q tests --junitxml="$dir/pytest.xml" || status=$?'
PROBE = 'bash scripts/probes/macos-facts.sh > "$said" 2>&1 & probe=$!'
BOUND = '(sleep 480; kill -TERM "$probe"; sleep 30; '  # shorter than the step's timeout-minutes
FACTS_STEP = "What makiba needs to know of a Mac"
VERDICT = "Verdict by the list of what cannot pass on macOS yet"
NEGATIVE = "The real base is what ran (a missing hc must fail the fixture)"
WIRE = "makiba::real_base_wire"
EVENTS = "events_subscribe_sends_a_snapshot_then_notices_and_heartbeats"
SCRATCH = "The tests' scratch lies outside the per-user folders"
SCRATCH_DIR = "${{ steps.scratch.outputs.dir }}"
SCRATCH_MADE = "dir=/private/tmp/t"  # outside the home; a longer name fails the probe's tests on macOS


def ci_text():
    return WORKFLOW.read_text(encoding="utf-8")


def step(name, text=None):
    steps = yaml.safe_load(text or ci_text())["jobs"]["macos"]["steps"]
    found = [s for s in steps if s.get("name") == name]
    assert len(found) == 1, (name, found)
    return found[0]


def runs(cond, event, test_commit, macos):
    """Whether the job's `if:` holds; only the terms it uses are understood, anything else raises."""
    text = str(cond).removeprefix("${{").removesuffix("}}").strip()
    for term, value in (
        ("!cancelled()", True),
        ("github.event_name == 'push'", event == "push"),
        ("github.event_name == 'pull_request'", event == "pull_request"),
        ("needs.scope.outputs.test_commit != 'true'", not test_commit),
        ("needs.scope.outputs.macos != 'skip'", macos != "skip"),
    ):
        text = text.replace(term, str(value))
    text = text.replace("&&", " and ").replace("||", " or ")
    if not re.fullmatch(r"(?:True|False|and|or|[() ])+", text):
        raise ValueError(f"condition not understood: {cond!r}")
    return eval(text, {"__builtins__": {}})  # only True/False/and/or/()


def problems(text):
    out = []
    jobs = yaml.safe_load(text)["jobs"]
    if "transfer-macos" in jobs:
        out.append("transfer-macos is still there")
    job = jobs.get("macos")
    if job is None:
        return out + ["no job macos"]
    if job.get("runs-on") != "macos-15" or job.get("needs") != "scope":
        out.append("not on macos-15 after scope")
    if not isinstance(job.get("timeout-minutes"), int):
        out.append("no timeout-minutes")
    if "continue-on-error" in yaml.safe_dump(job):
        out.append("a failure is hidden by continue-on-error")
    # Off pull_request scope says nothing of macOS; on one, nothing said (scope failed) is a run.
    for event, test_commit, macos, want in (
        ("push", False, "", True),
        ("pull_request", False, "run", True),
        ("pull_request", False, "", True),
        ("pull_request", False, "skip", False),
        ("pull_request", True, "run", False),
        ("merge_group", False, "", False),
    ):
        try:
            if runs(job.get("if"), event, test_commit, macos) != want:
                out.append(f"runs on {event} (test commit {test_commit}, macos {macos!r}): not {want}")
        except ValueError as e:
            out.append(str(e))
    if jobs["scope"]["outputs"].get("macos") != "${{ steps.macos.outputs.macos }}":
        out.append("scope does not output macos from its step macos")

    steps = job["steps"]
    checkout = steps[0]
    if not checkout.get("uses", "").startswith("actions/checkout@") or checkout.get("with") != {
        "persist-credentials": False
    }:
        out.append("the checkout is not the first step or keeps the token")
    scripts = [str(s.get("run", "")) for s in steps]

    def at(what, wanted):
        """The index of the one step whose script has the line `wanted`."""
        found = [i for i, run in enumerate(scripts) if wanted in map(str.strip, run.splitlines())]
        if len(found) != 1:
            out.append(f"{what}: {len(found)} steps run `{wanted}`, not one")
            return None
        return found[0]

    installs = [
        at("pytest", "python3 -m pip install pytest==9.1.1 pyyaml"),
        at("nextest", 'bash scripts/install-nextest.sh "$HOME/.cargo"'),
        at("the base", 'bash scripts/install-base.sh "$HOME/.makiba-base"'),
    ]
    checks = [
        at("clippy", CLIPPY),
        at("the suite", SUITE),
        at("the suite's list", LIST),
        at("what macOS shows of a process", FACTS),
        at("the doctests", "cargo test --locked --doc"),
        at("the Python tests", PYTEST),
    ]
    names = [s.get("name") for s in steps]
    for name in (NEGATIVE, VERDICT):
        if names.count(name) != 1:
            out.append(f"no step `{name}`")
        else:
            checks.append(names.index(name))
    if None in installs + checks:
        return out
    if max(installs) > min(checks) or checks[-1] != max(checks):
        out.append("the installs are not first, or the verdict is not last")
    for i in checks:
        if steps[i].get("if") != "${{ !cancelled() }}":
            out.append(f"step {names[i]!r} does not run after a failed one")
    if 'export HC_BIN="$HOME/.makiba-base/bin/hc"' not in scripts[checks[1]]:
        out.append("the suite does not name the installed base")
    # The scratch folder (Issue 2650): made and looked at before the suite, by a step that also runs
    # after a failed one, and the TMPDIR of the suite, the doctests and the Python tests.
    made = [i for i, s in enumerate(steps) if s.get("id") == "scratch"]
    if len(made) != 1 or names[made[0]] != SCRATCH or made[0] > checks[1]:
        out.append("no one step makes the scratch folder before the suite")
    elif steps[made[0]].get("if") != "${{ !cancelled() }}":
        out.append("the scratch folder is not made after a failed step")
    elif scripts[made[0]].splitlines()[0] != SCRATCH_MADE:
        out.append(f"the scratch folder is not `{SCRATCH_MADE}`")
    for i in (checks[1], checks[4], checks[5]):
        if (steps[i].get("env") or {}).get("TMPDIR") != SCRATCH_DIR or "TMPDIR" in scripts[i]:
            out.append(f"step {names[i]!r} does not run with the scratch folder as TMPDIR")
    if not jobs["lint"] or CLIPPY not in [s.get("run") for s in jobs["lint"]["steps"]]:
        out.append("clippy is not lint's command")
    uploads = [s for s in steps if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
    if [(s.get("if"), s["with"]["path"].split()) for s in uploads] != [("always()", REPORTS)]:
        out.append("the three reports are not kept whatever happened")
    # The probe (Issue 2528) reports and does not judge, and may hang: it comes after the reports.
    probe = at("the probe", PROBE)
    if probe is None or probe < max(checks) or steps[probe].get("timeout-minutes") != 10:
        out.append("the probe is not after the verdict, or has no bound of its own")
    elif BOUND not in scripts[probe]:
        out.append("a probe that hangs is ended by the runner, which fails the job")
    if steps[-1].get("run") != "cargo clean --locked -p makiba\nrm -rf target/tmp\n":
        out.append("makiba's own outputs are not removed last, before the cache is saved")
    return out


def test_the_macos_job_builds_lints_and_tests():
    assert problems(ci_text()) == []


@pytest.mark.parametrize(
    "old, new",
    [
        (SUITE, SUITE.replace("MAKIBA_TEST_REAL_BASE=1 ", "")),
        (SUITE, SUITE.replace("--no-fail-fast", "--no-fail-fast --test door")),
        (SUITE, "true"),
        (PYTEST, "true"),
        ("cargo test --locked --doc", "true"),
        ("github.event_name == 'push' ||", "github.event_name == 'merge_group' ||"),
        (" && needs.scope.outputs.test_commit != 'true'", ""),
        (" && needs.scope.outputs.macos != 'skip'", ""),
        ("needs.scope.outputs.macos != 'skip'", "needs.scope.outputs.macos == 'run'"),
        ("timeout-minutes: 90", "continue-on-error: true"),
        ("        timeout-minutes: 10\n", ""),
        (BOUND, BOUND.replace("480", "900")),
        (PROBE, "true"),
        ("persist-credentials: false", "persist-credentials: true"),
        ("if: ${{ !cancelled() }}", "if: success()"),
        ("runs-on: macos-15", "runs-on: ubuntu-latest"),
        ("if: always()", "if: failure()"),
    ],
)
def test_a_job_that_would_not_show_a_failure_is_refused(old, new):
    head, mark, rest = ci_text().partition("\n  macos:\n")
    body, lint, tail = rest.partition("\n  lint:\n")
    assert old in body, old
    assert problems(head + mark + body.replace(old, new) + lint + tail)


@pytest.mark.parametrize("name", ["Suite on the real base", "Doctests", "Python tests"])
def test_a_step_without_the_scratch_folder_is_refused(name):
    other_jobs, job, steps = ci_text().partition("\n  macos:\n")
    head, mark, rest = steps.partition(f"\n      - name: {name}\n")
    body, following, tail = rest.partition("\n      - name: ")
    env = f"        env:\n          TMPDIR: {SCRATCH_DIR}\n"
    assert body.count(env) == 1
    said = problems(other_jobs + job + head + mark + body.replace(env, "") + following + tail)
    assert said == [f"step {name!r} does not run with the scratch folder as TMPDIR"]


@pytest.mark.parametrize("place", ['dir="$HOME/t"', "dir=/private/tmp/makiba"])
def test_a_scratch_folder_in_the_home_or_with_a_longer_name_is_refused(place):
    assert ci_text().count(f" {SCRATCH_MADE}\n") == 1
    said = problems(ci_text().replace(f" {SCRATCH_MADE}\n", f" {place}\n"))
    assert said == [f"the scratch folder is not `{SCRATCH_MADE}`"]


def test_scope_must_say_whether_the_job_is_needed():
    line = "      macos: ${{ steps.macos.outputs.macos }}\n"
    assert ci_text().count(line) == 1
    assert problems(ci_text().replace(line, ""))


def git(repo, *args):
    env = {"PATH": "/usr/bin:/bin", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null"}
    who = ["-c", "user.name=t", "-c", "user.email=t@example.com"]
    r = subprocess.run(["git", *who, *args], cwd=repo, env=env, capture_output=True, text=True, timeout=60)
    assert r.returncode == 0, r.stderr
    return r.stdout.strip()


def commit(repo, *paths):
    for p in paths:
        (repo / p).parent.mkdir(parents=True, exist_ok=True)
        (repo / p).write_text(p, encoding="utf-8")
        git(repo, "add", "--", p)
    git(repo, "commit", "-q", "--allow-empty", "-m", "c")
    return git(repo, "rev-parse", "HEAD")


def needed(tmp_path, base, head):
    """What scope's step `macos` writes for the pull request `head` over `base`."""
    (one,) = [s for s in yaml.safe_load(ci_text())["jobs"]["scope"]["steps"] if s.get("id") == "macos"]
    assert one["if"] == "github.event_name == 'pull_request'"
    assert one["env"] == {
        "BASE_SHA": "${{ github.event.pull_request.base.sha }}",
        "HEAD_SHA": "${{ github.event.pull_request.head.sha }}",
    }
    out = tmp_path / "out"
    out.write_text("", encoding="utf-8")
    env = {"PATH": "/usr/bin:/bin", "BASE_SHA": base, "HEAD_SHA": head}
    env |= {"GITHUB_OUTPUT": str(out), "RUNNER_TEMP": str(tmp_path)}
    r = subprocess.run(
        ["bash", "-e", "-c", one["run"]], cwd=tmp_path / "r", env=env, capture_output=True, text=True, timeout=60
    )
    assert r.returncode == 0, r.stdout + r.stderr
    return out.read_text(encoding="utf-8")


@pytest.fixture
def repo(tmp_path):
    (tmp_path / "r").mkdir()
    git(tmp_path / "r", "init", "-q", "-b", "main")
    return tmp_path / "r"


@pytest.mark.parametrize(
    "paths, want",
    [
        ([LEFT_OUT], "run"),
        ([".github/workflows/ci.yml"], "run"),
        (["src/a.rs", LEFT_OUT, "tests/z.rs"], "run"),
        (["src/a.rs", "tests/a.rs", "docs/a.md", "Cargo.lock"], "skip"),
        ([".github/workflows/release.yml", "x/docs/macos-left-out.txt", "docs/macos-left-out.txt.md"], "skip"),
        (["x\n" + LEFT_OUT], "skip"),
    ],
)
def test_a_pull_request_gets_the_job_for_the_list_or_the_workflow_alone(tmp_path, repo, paths, want):
    base = commit(repo)
    assert needed(tmp_path, base, commit(repo, *paths)) == f"macos={want}\n"


def test_a_list_taken_away_gets_the_job_and_one_the_base_changed_does_not(tmp_path, repo):
    base = commit(repo, LEFT_OUT)
    git(repo, "checkout", "-q", "-b", "pr")
    head = commit(repo, "src/a.rs")
    git(repo, "rm", "-q", LEFT_OUT)
    assert needed(tmp_path, base, commit(repo)) == "macos=run\n"
    git(repo, "checkout", "-q", "main")
    assert needed(tmp_path, commit(repo, ".github/workflows/ci.yml"), head) == "macos=skip\n"


def test_in_doubt_the_pull_request_gets_the_job(tmp_path, repo):
    base = commit(repo)
    assert needed(tmp_path, base, commit(repo)) == "macos=run\n"
    assert needed(tmp_path, "0" * 40, base) == "macos=run\n"
    assert needed(tmp_path, "", base) == "macos=run\n"


def run_step(name, cwd, swap=("", ""), **env):
    env = {"PATH": f"{cwd / 'bin'}:/usr/bin:/bin", "HOME": str(cwd), **env}
    script = step(name)["run"].replace(*swap)
    return subprocess.run(
        ["bash", "-e", "-c", script], cwd=cwd, env=env, capture_output=True, text=True, timeout=60
    )


def program(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
    path.chmod(0o755)


def make_scratch(tmp_path, temp, cache):
    """The scratch step's run with `<tmp_path>/shared` for /private/tmp, and what it hands to later
    steps. The stand-in getconf makes and names the per-user folders `temp` and `cache`, or says
    nothing for ""."""
    (tmp_path / "shared").mkdir(exist_ok=True)
    says = [f"mkdir -p '{tmp_path / f}'; echo '{tmp_path / f}'" if f else "echo" for f in (temp, cache)]
    cases = f"DARWIN_USER_TEMP_DIR) {says[0]} ;;\nDARWIN_USER_CACHE_DIR) {says[1]} ;;\n*) exit 1 ;;\n"
    program(tmp_path / "bin" / "getconf", f'case "$1" in\n{cases}esac\n')
    out = tmp_path / "out"
    out.write_text("", encoding="utf-8")
    r = run_step(SCRATCH, tmp_path, (SCRATCH_MADE, f"dir='{tmp_path}/shared/t'"), GITHUB_OUTPUT=str(out))
    return r, out.read_text(encoding="utf-8")


def test_the_scratch_folder_is_new_and_its_users_alone(tmp_path):
    r, handed = make_scratch(tmp_path, "per-user/T", "per-user/C")
    assert r.returncode == 0, r.stdout + r.stderr
    made = tmp_path / "shared" / "t"
    assert handed == f"dir={made}\n"
    assert made.stat().st_mode & 0o7777 == 0o700
    assert f"the tests' TMPDIR: {made.resolve()}\n" in r.stdout
    assert f"DARWIN_USER_TEMP_DIR: {(tmp_path / 'per-user/T').resolve()}\n" in r.stdout
    again, _ = make_scratch(tmp_path, "per-user/T", "per-user/C")
    assert again.returncode != 0, "a folder that was already there is taken"


@pytest.mark.parametrize(
    "temp, cache, says",
    [
        ("shared", "c", "lies in DARWIN_USER_TEMP_DIR"),
        ("shared/t", "c", "lies in DARWIN_USER_TEMP_DIR"),
        ("link", "c", "lies in DARWIN_USER_TEMP_DIR"),  # a link on the way, as /var is on a Mac
        ("c", "shared", "lies in DARWIN_USER_CACHE_DIR"),
        ("", "c", "names no DARWIN_USER_TEMP_DIR"),
        ("c", "", "names no DARWIN_USER_CACHE_DIR"),
    ],
)
def test_a_scratch_folder_in_a_per_user_folder_is_red(tmp_path, temp, cache, says):
    (tmp_path / "link").symlink_to(tmp_path / "shared")
    r, _ = make_scratch(tmp_path, temp, cache)
    assert r.returncode == 1 and says in r.stdout, r.stdout + r.stderr


@pytest.mark.parametrize("exits, ends", [(0, 0), (100, 0), (101, 101), (1, 1), (96, 96)])
def test_the_suite_step_leaves_only_failed_tests_to_the_verdict(tmp_path, exits, ends):
    program(tmp_path / "bin" / "cargo", f'[ "$2" != run ] || exit {exits}\necho "{{}}"\n')
    program(tmp_path / ".makiba-base" / "bin" / "hc", "exit 0\n")
    old = tmp_path / "target" / "nextest" / "ci" / "junit.xml"
    old.parent.mkdir(parents=True)
    old.write_text("an earlier run's", encoding="utf-8")
    r = run_step("Suite on the real base", tmp_path)
    assert r.returncode == ends, r.stdout + r.stderr
    assert (old.parent / "list.json").read_text() == "{}\n"
    assert not old.exists()


def test_the_suite_step_fails_without_a_base(tmp_path):
    program(tmp_path / "bin" / "cargo", "exit 0\n")
    assert run_step("Suite on the real base", tmp_path).returncode != 0


@pytest.mark.parametrize("exits, ends", [(0, 0), (1, 0), (2, 2), (5, 5)])
def test_the_python_step_leaves_only_failed_tests_to_the_verdict(tmp_path, exits, ends):
    program(tmp_path / "bin" / "python3", f"exit {exits}\n")
    r = run_step("Python tests", tmp_path)
    assert r.returncode == ends, r.stdout + r.stderr


@pytest.mark.parametrize(
    "probe, short, ends, says",
    [
        ("echo RESULT", False, 0, ["RESULT"]),
        ("echo RESULT; exit 2", False, 2, ["RESULT"]),
        # Two that hang with a child in a process group of its own, as the probe's run is: one ends it
        # at TERM as the probe does, one hears no TERM and leaves the child behind.
        ("trap 'kill -KILL -- -$!; echo ENDED; exit 130' TERM; set -m; sleep 90 & wait", True, 130, ["ENDED"]),
        ("trap '' TERM; echo RESULT; set -m; sleep 90 & wait", True, 137, ["RESULT"]),
    ],
)
def test_the_probe_never_fails_the_job_and_ends_at_its_bound(tmp_path, probe, short, ends, says):
    program(tmp_path / "scripts" / "probes" / "macos-facts.sh", probe + "\n")
    script = step(FACTS_STEP)["run"]
    if short:
        script = script.replace(BOUND, BOUND.replace("480", "1").replace("30", "1"))
    r = subprocess.run(
        ["bash", "-e", "-c", script], cwd=tmp_path, env={"PATH": "/usr/bin:/bin", "RUNNER_TEMP": str(tmp_path)},
        capture_output=True, text=True, timeout=60,  # less than the child that is left behind lives
    )
    assert r.returncode == 0, r.stdout + r.stderr
    warning = [f"::warning title=macos-facts ended early::exit {ends}"] if ends else []
    assert r.stdout.splitlines() == says + warning


# The verdict, on made-up reports.

H = "[#12] why\n"
PY = '<testsuite><testcase classname="tests.t" name="ok"/></testsuite>'
PY_FAILS = '<testsuite><testcase classname="tests.t" name="a[b c]"><failure/></testcase></testsuite>'


def judge(tmp_path, left_out, rust, missing=(), ignored=(), py=PY, events='time="17.2"/>'):
    """The verdict on Rust tests `rust` (name: passed), the listed but not run `missing`, the
    `ignored`, the Python report `py` and the events test's entry `events`."""
    cases = f'<testcase classname="{WIRE}" name="{EVENTS}" {events}' + "".join(
        f'<testcase classname="makiba::a" name="{n}">{"" if ok else "<failure/>"}</testcase>'
        for n, ok in rust.items()
    )
    tests = {n: {"ignored": n in ignored} for n in [*rust, *missing, *ignored]}
    suites = {"makiba::a": {"testcases": tests}, WIRE: {"testcases": {EVENTS: {"ignored": False}}}}
    texts = [json.dumps({"rust-suites": suites}), f"<testsuites>{cases}</testsuites>", py]
    for name, text in zip([LEFT_OUT, *REPORTS], [left_out, *texts], strict=True):
        (tmp_path / name).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / name).write_text(text, encoding="utf-8")
    r = run_step(VERDICT, tmp_path)
    assert r.stderr == ""
    return r


@pytest.mark.parametrize(
    "left_out, rust, status, said",
    [
        ("", {"x": True}, 0, "3 passed, 0 failed as listed, 0 failed that"),
        ("", {"x": False}, 1, "FAILED makiba::a x"),
        (H + "makiba::a x\n", {"x": False, "y": True}, 0, "1 failed as listed under #12"),
        (H + "makiba::a x\n", {"x": False, "y": False}, 1, "FAILED makiba::a y"),
        (H + "makiba::a x\n", {"x": True}, 0, "makiba::a x passes: take it off"),
        (H + "makiba::a gone\n", {"x": True}, 0, "makiba::a gone is on"),
        ("# a comment\n\n" + H + "makiba::a x\n", {"x": False}, 0, "1 failed as listed"),
        ("makiba::a x\n", {"x": False}, 1, "under a `[#N] reason` header"),
        ("[#12]\nmakiba::a x\n", {"x": True}, 1, "under a `[#N] reason` header"),
        ("[#2x] why\nmakiba::a x\n", {"x": True}, 1, "under a `[#N] reason` header"),
        (H + "makiba::a\n", {"x": True}, 1, "under a `[#N] reason` header"),
        (H + "makiba::a x\nmakiba::a x\n", {"x": False}, 1, "listed twice"),
    ],
)
def test_the_list_decides_what_may_fail(tmp_path, left_out, rust, status, said):
    r = judge(tmp_path, left_out, rust)
    assert r.returncode == status, r.stdout
    assert said in r.stdout


def test_a_runnable_test_that_did_not_run_is_red_and_an_ignored_one_is_not(tmp_path):
    r = judge(tmp_path, "", {"x": True}, missing=["z"])
    assert r.returncode == 1 and "listed but not run [('makiba::a', 'z')]" in r.stdout
    assert judge(tmp_path, "", {"x": True}, ignored=["z"]).returncode == 0


def test_a_missing_report_is_red(tmp_path):
    r = judge(tmp_path, "", {"x": True}, py="")
    assert r.returncode == 1 and "pytest.xml: ParseError" in r.stdout
    for name in REPORTS:
        judge(tmp_path, "", {"x": True})
        (tmp_path / name).unlink()
        r = run_step(VERDICT, tmp_path)
        assert r.returncode == 1 and f"{name}: FileNotFoundError" in r.stdout


def test_a_python_test_is_judged_by_the_same_list(tmp_path):
    assert judge(tmp_path, "", {"x": True}, py=PY_FAILS).returncode == 1
    assert judge(tmp_path, H + "tests.t a[b c]\n", {"x": True}, py=PY_FAILS).returncode == 0


@pytest.mark.parametrize("listed", [False, True])
def test_a_short_pass_of_the_events_test_is_red(tmp_path, listed):
    """The stand-in answers at once: the suite was not on the real base."""
    r = judge(tmp_path, f"{H}{WIRE} {EVENTS}\n" if listed else "", {"x": True}, events='time="0.01"/>')
    assert r.returncode == 1 and "did not run on the real base" in r.stdout


def test_a_short_failure_of_the_events_test_is_green_only_when_listed(tmp_path):
    fails = 'time="0.01"><failure/></testcase>'
    r = judge(tmp_path, f"{H}{WIRE} {EVENTS}\n", {"x": True}, events=fails)
    assert r.returncode == 0 and "Real base not proven" in r.stdout
    r = judge(tmp_path, "", {"x": True}, events=fails)
    assert r.returncode == 1 and f"FAILED {WIRE} {EVENTS}" in r.stdout


def test_the_repositorys_list_is_of_the_form_the_verdict_accepts(tmp_path):
    r = judge(tmp_path, (ROOT / LEFT_OUT).read_text(encoding="utf-8"), {"x": True})
    assert r.returncode == 0, r.stdout
