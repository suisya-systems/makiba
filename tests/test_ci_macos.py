"""CI builds, lints and tests makiba on macOS (Issue 2530).

Three jobs of `.github/workflows/ci.yml` do it (Issue 2728): on `macos-15`, `macos-shard` runs the
whole Rust suite on the real base, each shard its own targets, and the doctests, and `macos-py` runs
clippy and the Python tests; `macos` is the verdict over both. `docs/macos-left-out.txt` names the
tests that cannot pass there yet; the verdict lets those fail and nothing else. How the targets are
dealt, and the text of the step `Verdict over the shards`, are in tests/test_ci_shards.py.

`problems(text)` lists what is wrong with a workflow text: the real file must have none, and each
changed copy below at least one. The steps' scripts are taken from the file and run with bash on
stand-in programs and made-up reports; nothing here runs on macOS.
"""

import json
import re
import subprocess
from pathlib import Path
from types import SimpleNamespace

import pytest
import yaml

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
LEFT_OUT = "docs/macos-left-out.txt"
# Each job: its runner and what it needs.
JOBS = {
    "macos-shard": ("macos-15", "scope"),
    "macos-py": ("macos-15", "scope"),
    "macos": ("ubuntu-latest", ["scope", "macos-shard", "macos-py"]),
}
ALWAYS = "${{ !cancelled() }}"  # also after a failed step
FIRST = "${{ !cancelled() && strategy.job-index == 0 }}"  # the same, in the first shard only
SHARD_FILES = ("shard", "targets", "list.json", "junit.xml")
# What each job uploads: the name and the files.
REPORTS = {
    "macos-shard": ("macos-shard-${{ matrix.shard }}", [f"target/nextest/ci/{f}" for f in SHARD_FILES]),
    "macos-py": ("macos-py", ["target/nextest/ci/pytest.xml"]),
}
CLIPPY = "cargo clippy --locked --all-targets -- -D warnings"
SUITE = 'MAKIBA_TEST_REAL_BASE=1 cargo nextest run --locked --profile ci --no-fail-fast "${args[@]}" || status=$?'
LIST = 'cargo nextest list --locked --profile ci "${args[@]}" --message-format json > "$dir/list.json"'
SHARD = "${{ matrix.shard }}/${{ strategy.job-total }}"
# Prints what a passing test says (Issue 2529); the suite judges the same tests.
FACTS = (
    "cargo nextest run --locked --no-fail-fast --success-output immediate --test process_facts_2529"
    " || [ $? -eq 100 ]"
)
PYTEST ='python3 -m pytest -q tests --junitxml="$dir/pytest.xml" || status=$?'
PROBE = 'bash scripts/probes/macos-facts.sh > "$said" 2>&1 & probe=$!'
BOUND = '(sleep 480; kill -TERM "$probe"; sleep 30; '  # shorter than the step's timeout-minutes
FACTS_STEP = "What makiba needs to know of a Mac"
OVER = "Verdict over the shards"
RESULTS = "macos-shard=${{ needs.macos-shard.result }} macos-py=${{ needs.macos-py.result }}"
VERDICT = "Verdict by the list of what cannot pass on macOS yet"
NEGATIVE = "The real base is what ran (a missing hc must fail the fixture)"
WIRE = "makiba::real_base_wire"
EVENTS = "events_subscribe_sends_a_snapshot_then_notices_and_heartbeats"
SCRATCH = "The tests' scratch lies outside the per-user folders"
SCRATCH_DIR = "${{ steps.scratch.outputs.dir }}"
SCRATCH_MADE = "dir=/private/tmp/t"  # outside the home; a longer name fails the probe's tests on macOS


def ci_text():
    return WORKFLOW.read_text(encoding="utf-8")


def step(name):
    """The step of this name; where two of the jobs have it, both run the same text."""
    jobs = yaml.safe_load(ci_text())["jobs"]
    found = [s for job in JOBS for s in jobs[job]["steps"] if s.get("name") == name]
    assert found and all(s["run"] == found[0]["run"] for s in found), (name, found)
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
    if jobs["scope"]["outputs"].get("macos") != "${{ steps.macos.outputs.macos }}":
        out.append("scope does not output macos from its step macos")
    if not jobs["lint"] or CLIPPY not in [s.get("run") for s in jobs["lint"]["steps"]]:
        out.append("clippy is not lint's command")
    for name in JOBS:
        if name in jobs:
            out += job_problems(name, jobs[name])
        else:
            out.append(f"no job {name}")
    return out


def uses(steps, action):
    return [i for i, s in enumerate(steps) if str(s.get("uses", "")).startswith(f"actions/{action}@")]


def job_problems(name, job):
    out = []
    runner, needs = JOBS[name]
    on_macos = name != "macos"
    if job.get("runs-on") != runner or job.get("needs") != needs:
        out.append(f"{name} is not on {runner} after {needs}")
    if on_macos and not isinstance(job.get("timeout-minutes"), int):
        out.append(f"{name} has no timeout-minutes")
    if "continue-on-error" in yaml.safe_dump(job):
        out.append(f"a failure of {name} is hidden by continue-on-error")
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
                out.append(f"{name} runs on {event} (test commit {test_commit}, macos {macos!r}): not {want}")
        except ValueError as e:
            out.append(str(e))

    steps = job["steps"]
    if uses(steps, "checkout") != [0] or steps[0].get("with") != {"persist-credentials": False}:
        out.append(f"the checkout of {name} is not the first step or keeps the token")
    scripts = [str(s.get("run", "")) for s in steps]
    names = [s.get("name") for s in steps]

    def at(what, wanted):
        """The index of the one step whose script has the line `wanted`."""
        found = [i for i, run in enumerate(scripts) if wanted in map(str.strip, run.splitlines())]
        if len(found) != 1:
            out.append(f"{what}: {len(found)} steps of {name} run `{wanted}`, not one")
            return None
        return found[0]

    def called(what):
        if names.count(what) != 1:
            out.append(f"no one step `{what}` in {name}")
            return None
        return names.index(what)

    nextest = at("nextest", 'bash scripts/install-nextest.sh "$HOME/.cargo"') if on_macos else None
    if name == "macos-shard":
        installs = [nextest, at("the base", 'bash scripts/install-base.sh "$HOME/.makiba-base"')]
        suite, doctests = at("the suite", SUITE), at("the doctests", "cargo test --locked --doc")
        facts = at("what macOS shows of a process", FACTS)
        checks = {suite: ALWAYS, at("the suite's list", LIST): ALWAYS, called(NEGATIVE): ALWAYS}
        checks |= {facts: FIRST, doctests: FIRST}
        scratched = [suite, doctests]
    elif name == "macos-py":
        installs = [nextest, at("pytest", "python3 -m pip install pytest==9.1.1 pyyaml")]
        python = at("the Python tests", PYTEST)
        checks = {at("clippy", CLIPPY): ALWAYS, python: ALWAYS}
        scratched = [python]
    else:
        installs = uses(steps, "download-artifact")
        checks = {called(OVER): ALWAYS, called(VERDICT): ALWAYS}
        scratched = []
    if None in [*installs, *checks]:
        return out
    if max(installs) > min(checks):
        out.append(f"what {name} needs is not got first")
    for i, wanted in checks.items():
        if steps[i].get("if") != wanted:
            out.append(f"step {names[i]!r} does not run after a failed one")

    if name == "macos":
        # Both reports are fetched, the second also when the first is not there.
        got = [(steps[i].get("if"), steps[i]["with"]) for i in installs]
        if got != [
            (None, {"pattern": "macos-shard-*", "path": "shards"}),
            (ALWAYS, {"name": "macos-py", "path": "macos-py"}),
        ]:
            out.append("the verdict does not get the reports of both jobs")
        if steps[names.index(OVER)].get("env") != {"RESULTS": RESULTS}:
            out.append("the verdict is not told how both jobs ended")
        if len(steps) - 1 != names.index(VERDICT):
            out.append("the verdict is not last")
        return out

    if name == "macos-shard":
        strategy = job.get("strategy") or {}
        shards = (strategy.get("matrix") or {}).get("shard") or []
        if strategy != {"fail-fast": False, "matrix": {"shard": list(range(1, len(shards) + 1))}} or len(shards) < 2:
            out.append("the shards are not 1 to N, or one that fails stops the others")
        if (steps[suite].get("env") or {}).get("SHARD") != SHARD:
            out.append("the suite does not know its shard")
        if 'export HC_BIN="$HOME/.makiba-base/bin/hc"' not in scripts[suite]:
            out.append("the suite does not name the installed base")
    # The scratch folder (Issue 2650): made and looked at before the tests, by a step that also runs
    # after a failed one, and the TMPDIR of the suite, the doctests and the Python tests.
    made = [i for i, s in enumerate(steps) if s.get("id") == "scratch"]
    if len(made) != 1 or names[made[0]] != SCRATCH or made[0] > min(scratched):
        out.append(f"no one step of {name} makes the scratch folder before the tests")
    elif steps[made[0]].get("if") != ALWAYS:
        out.append("the scratch folder is not made after a failed step")
    elif scripts[made[0]].splitlines()[0] != SCRATCH_MADE:
        out.append(f"the scratch folder of {name} is not `{SCRATCH_MADE}`")
    for i in scratched:
        if (steps[i].get("env") or {}).get("TMPDIR") != SCRATCH_DIR or "TMPDIR" in scripts[i]:
            out.append(f"step {names[i]!r} does not run with the scratch folder as TMPDIR")
    uploads = uses(steps, "upload-artifact")
    kept = [(steps[i].get("if"), steps[i]["with"]["name"], steps[i]["with"]["path"].split()) for i in uploads]
    if kept != [("always()", *REPORTS[name])] or uploads[0] < max(checks):
        out.append(f"the reports of {name} are not kept whatever happened")
    if name == "macos-py":
        # The probe (Issue 2528) reports and does not judge, and may hang: it comes after the report.
        probe = at("the probe", PROBE)
        if probe is None or probe < max(*checks, *uploads) or steps[probe].get("timeout-minutes") != 10:
            out.append("the probe is not after the report, or has no bound of its own")
        elif BOUND not in scripts[probe]:
            out.append("a probe that hangs is ended by the runner, which fails the job")
    if steps[-1].get("run") != "cargo clean --locked -p makiba\nrm -rf target/tmp\n":
        out.append(f"makiba's own outputs are not removed last in {name}, before the cache is saved")
    return out


def test_the_macos_job_builds_lints_and_tests():
    assert problems(ci_text()) == []


def test_neither_macos_job_restores_the_others_cache():
    """What clippy leaves of the dependencies is not what the build leaves."""
    jobs = yaml.safe_load(ci_text())["jobs"]
    caches = [jobs[name]["steps"][i]["with"] for name in REPORTS for i in uses(jobs[name]["steps"], "cache")]
    assert len(caches) == 2
    for one, other in (caches, caches[::-1]):
        assert one["key"].startswith(one["restore-keys"].strip())
        assert not other["key"].startswith(one["restore-keys"].strip())


def with_job(name, change):
    """The workflow with the text of the job `name` changed by `change`."""
    head, mark, rest = ci_text().partition(f"\n  {name}:\n")
    end = re.search(r"\n  [a-z-]+:\n", rest).start()
    return head + mark + change(rest[:end]) + rest[end:]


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
        (FIRST, "${{ strategy.job-index == 0 }}"),
        (FIRST, "${{ !cancelled() && strategy.job-index == 9 }}"),
        ("shard: [1, 2, 3]", "shard: [1, 3]"),
        ("fail-fast: false", "fail-fast: true"),
        ("needs: [scope, macos-shard, macos-py]", "needs: [scope, macos-shard]"),
        (" macos-py=${{ needs.macos-py.result }}", ""),
        ("pattern: macos-shard-*", "pattern: macos-shard-1"),
    ],
)
def test_a_job_that_would_not_show_a_failure_is_refused(old, new):
    """In each of the jobs that has the text, changed there alone."""
    jobs = [name for name in JOBS if with_job(name, lambda body: body.replace(old, new)) != ci_text()]
    assert jobs, old
    for name in jobs:
        assert problems(with_job(name, lambda body: body.replace(old, new))), name


@pytest.mark.parametrize("name", ["Suite on the real base", "Doctests", "Python tests"])
def test_a_step_without_the_scratch_folder_is_refused(name):
    other_jobs, job, steps = ci_text().partition("\n  macos-shard:\n")
    head, mark, rest = steps.partition(f"\n      - name: {name}\n")
    body, following, tail = rest.partition("\n      - name: ")
    env = f"          TMPDIR: {SCRATCH_DIR}\n"
    assert body.count(env) == 1
    said = problems(other_jobs + job + head + mark + body.replace(env, "") + following + tail)
    assert said == [f"step {name!r} does not run with the scratch folder as TMPDIR"]


@pytest.mark.parametrize("job", ["macos-shard", "macos-py"])
@pytest.mark.parametrize("place", ['dir="$HOME/t"', "dir=/private/tmp/makiba"])
def test_a_scratch_folder_in_the_home_or_with_a_longer_name_is_refused(job, place):
    assert ci_text().count(f" {SCRATCH_MADE}\n") == 2
    said = problems(with_job(job, lambda body: body.replace(f" {SCRATCH_MADE}\n", f" {place}\n")))
    assert said == [f"the scratch folder of {job} is not `{SCRATCH_MADE}`"]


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


def cargo(tmp_path, exits):
    """A stand-in cargo that knows a package of a library, a binary and two test files, ends
    `nextest run` with `exits`, prints `{}` for the rest, and writes each call to `calls`."""
    kinds = [("makiba", "lib"), ("makiba", "bin"), ("a", "test"), ("b", "test")]
    package = {"name": "makiba", "targets": [{"name": n, "kind": [k]} for n, k in kinds]}
    (tmp_path / "metadata").write_text(json.dumps({"packages": [package]}), encoding="utf-8")
    program(
        tmp_path / "bin" / "cargo",
        f"echo \"$*\" >> '{tmp_path}/calls'\n"
        f"[ \"$1\" != metadata ] || exec cat '{tmp_path}/metadata'\n"
        f'[ "$2" != run ] || exit {exits}\necho "{{}}"\n',
    )


@pytest.mark.parametrize("exits, ends", [(0, 0), (100, 0), (101, 101), (1, 1), (96, 96)])
def test_the_suite_step_leaves_only_failed_tests_to_the_verdict(tmp_path, exits, ends):
    cargo(tmp_path, exits)
    program(tmp_path / ".makiba-base" / "bin" / "hc", "exit 0\n")
    old = tmp_path / "target" / "nextest" / "ci" / "junit.xml"
    old.parent.mkdir(parents=True)
    old.write_text("an earlier run's", encoding="utf-8")
    r = run_step("Suite on the real base", tmp_path, SHARD="2/3")
    assert r.returncode == ends, r.stdout + r.stderr
    assert (old.parent / "list.json").read_text() == "{}\n"
    assert not old.exists()
    # The verdict names the shard and its targets also when the shard failed.
    assert (old.parent / "shard").read_text() == "2/3\n"
    assert (old.parent / "targets").read_text().splitlines() == [
        "makiba", "makiba::a", "makiba::b", "makiba::bin/makiba",
    ]
    ran = [line for line in (tmp_path / "calls").read_text().splitlines() if line.startswith("nextest run")]
    assert ran == ["nextest run --locked --profile ci --no-fail-fast --test a"]


def test_the_suite_step_fails_without_a_base(tmp_path):
    cargo(tmp_path, 0)
    r = run_step("Suite on the real base", tmp_path, SHARD="2/3")
    # The bash of macOS, 3.2, ends with 1 here and newer ones with 127.
    assert r.returncode != 0 and ".makiba-base/bin/hc" in r.stderr, r.stdout + r.stderr
    assert not (tmp_path / "calls").exists()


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


SHARDS = ("shards/macos-shard-1", "shards/macos-shard-2")  # makiba::a is of the first, WIRE of the second
PY_REPORT = "macos-py/pytest.xml"


def suite(tests, ignored=()):
    said = {
        n: {
            "ignored": n in ignored,
            "filter-match": {"status": "mismatch", "reason": "ignored"} if n in ignored else {"status": "matches"},
        }
        for n in tests
    }
    return {"status": "listed", "testcases": said}


def verdict(tmp_path, results="macos-shard=success macos-py=success"):
    """Both steps of the verdict on the reports as they lie there: red when one of them is."""
    over, left = run_step(OVER, tmp_path, RESULTS=results), run_step(VERDICT, tmp_path)
    assert over.stderr == left.stderr == ""
    return SimpleNamespace(
        returncode=over.returncode or left.returncode, stdout=over.stdout + left.stdout, over=over, left=left
    )


def judge(tmp_path, left_out, rust, missing=(), ignored=(), py=PY, events='time="17.2"/>'):
    """The verdict on Rust tests `rust` (name: passed), the listed but not run `missing`, the
    `ignored`, the Python report `py` and the events test's entry `events`."""
    cases = "".join(
        f'<testcase classname="makiba::a" name="{n}">{"" if ok else "<failure/>"}</testcase>'
        for n, ok in rust.items()
    )
    texts = {LEFT_OUT: left_out, PY_REPORT: py}
    for k, (folder, binary, listed, ran) in enumerate(
        (
            (SHARDS[0], "makiba::a", suite([*rust, *missing, *ignored], ignored), cases),
            (SHARDS[1], WIRE, suite([EVENTS]), f'<testcase classname="{WIRE}" name="{EVENTS}" {events}'),
        ),
        1,
    ):
        texts[f"{folder}/shard"] = f"{k}/2\n"
        texts[f"{folder}/targets"] = f"makiba::a\n{WIRE}\n"
        texts[f"{folder}/list.json"] = json.dumps({"rust-suites": {binary: listed}})
        texts[f"{folder}/junit.xml"] = f"<testsuites>{ran}</testsuites>"
    for name, text in texts.items():
        (tmp_path / name).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / name).write_text(text, encoding="utf-8")
    return verdict(tmp_path)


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
    assert (r.over.returncode, r.left.returncode) == (0, status), r.stdout
    assert said in r.left.stdout


def test_a_runnable_test_that_did_not_run_is_red_and_an_ignored_one_is_not(tmp_path):
    r = judge(tmp_path, "", {"x": True}, missing=["z"])
    assert r.returncode == 1 and "listed but not run [('makiba::a', 'z')]" in r.stdout
    assert judge(tmp_path, "", {"x": True}, ignored=["z"]).returncode == 0


def test_a_missing_report_is_red(tmp_path):
    r = judge(tmp_path, "", {"x": True}, py="")
    assert r.returncode == 1 and "pytest.xml: ParseError" in r.stdout
    judge(tmp_path, "", {"x": True})
    (tmp_path / PY_REPORT).unlink()
    r = verdict(tmp_path)
    assert r.left.returncode == 1 and f"{PY_REPORT}: FileNotFoundError" in r.left.stdout
    for folder in SHARDS:
        for name in SHARD_FILES:
            assert judge(tmp_path, "", {"x": True}).returncode == 0
            (tmp_path / folder / name).unlink()
            r = verdict(tmp_path)
            assert r.over.returncode == 1 and f"report {folder}: FileNotFoundError" in r.over.stdout
            # The step by the list sees by itself that a list or a run is not there.
            assert r.left.returncode == (1 if "." in name else 0), r.left.stdout


def test_a_shard_that_left_no_report_is_red(tmp_path):
    for gone in (SHARDS[:1], SHARDS[1:], SHARDS):
        judge(tmp_path, "", {"x": True})
        for folder in gone:
            for name in SHARD_FILES:
                (tmp_path / folder / name).unlink()
        r = verdict(tmp_path)
        assert r.over.returncode == 1 and "not of shards 1 to N" in r.over.stdout
    assert r.over.returncode == r.left.returncode == 1
    assert "shards: no junit.xml" in r.left.stdout and "shards: no list.json" in r.left.stdout


def test_a_target_in_two_shards_is_red(tmp_path):
    judge(tmp_path, "", {"x": True})
    for name in ("list.json", "junit.xml"):
        both = (tmp_path / SHARDS[1] / name).read_text(encoding="utf-8")
        one = (tmp_path / SHARDS[0] / name).read_text(encoding="utf-8")
        if name == "list.json":
            both = json.dumps({"rust-suites": json.loads(both)["rust-suites"] | json.loads(one)["rust-suites"]})
        else:
            both = both.replace("</testsuites>", one.removeprefix("<testsuites>"))
        (tmp_path / SHARDS[1] / name).write_text(both, encoding="utf-8")
    r = verdict(tmp_path)
    assert r.over.returncode == 1 and "twice or unknown ['makiba::a']" in r.over.stdout


def test_a_target_in_no_shard_is_red(tmp_path):
    judge(tmp_path, "", {"x": True})
    for folder in SHARDS:
        with (tmp_path / folder / "targets").open("a", encoding="utf-8") as f:
            f.write("makiba::left_out\n")
    r = verdict(tmp_path)
    assert r.over.returncode == 1 and "missing ['makiba::left_out']" in r.over.stdout


@pytest.mark.parametrize("job", ["macos-shard", "macos-py"])
@pytest.mark.parametrize("ended", ["failure", "cancelled", "skipped", ""])
def test_a_job_that_did_not_succeed_is_red(tmp_path, job, ended):
    """Clippy, the doctests and a build that fails are in no report: only the job's end shows them."""
    judge(tmp_path, "", {"x": True})
    r = verdict(tmp_path, " ".join(f"{j}={ended if j == job else 'success'}" for j in ("macos-shard", "macos-py")))
    assert r.over.returncode == 1 and f"job result '{job}={ended}' is not success" in r.over.stdout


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
