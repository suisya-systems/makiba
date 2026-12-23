"""CI splits the suite over runners behind the same required checks (Issue 1597).

`tests` and `real-base` of `.github/workflows/ci.yml` are verdicts over the matrix jobs
`tests-shard` and `real-base-shard` (and `tests-py`). Each shard builds and runs only its own
targets (Issue 2638) and uploads its place `K/N`, with N the length of its own matrix list, the
names of every target of the tree, the list of its own tests and its JUnit report. A verdict is
green only when every needed job succeeded, the reports are of shards 1 to N once each and name the
same targets, each target is built by exactly one of them, and every non-ignored test is run by
exactly one of them; `real-base` also reads there that the real base ran.

`macos-shard` deals its targets the same way, but for the files its first shard has alone, and
`macos` has the same step `Verdict over the shards` (Issue 2728). Both are held to it here; the rest
of the macOS jobs is in tests/test_ci_macos.py.

The verdict step is taken from the file and run with bash and python3 on made-up reports, and the
suite steps are run with a stand-in cargo. Nothing here fixes the number of shards: it is read from
the matrix.
"""

import collections
import json
import os
import subprocess
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"

T = "github.event_name == 'pull_request' && needs.scope.outputs.test_commit == 'true'"
NOT_T = "github.event_name != 'pull_request' || needs.scope.outputs.test_commit != 'true'"
# real-base-shard is also skipped where real-base-reach runs (#1723, tests/test_ci_reach.py).
WHOLE = {
    "tests": NOT_T,
    "real-base": "github.event_name != 'pull_request' || (needs.scope.outputs.test_commit != 'true'"
    " && needs.scope.outputs.real_base != 'reach')",
}
VERDICTS = {"tests": ("tests-shard", "tests-py"), "real-base": ("real-base-shard",)}
SHARDED = {"tests-shard": ("tests", "ci"), "real-base-shard": ("real-base", "ci")}
SHARD = "${{ matrix.shard }}/${{ strategy.job-total }}"
PINNED = "approval_mode_pinned_targets"
# The jobs that deal the targets, each with the files its first shard has alone.
ALONE = {"tests-shard": [PINNED], "real-base-shard": [PINNED], "macos-shard": ["agent_sandbox_reach_2532", PINNED]}
EVENTS_TEST = ("makiba::real_base_wire", "events_subscribe_sends_a_snapshot_then_notices_and_heartbeats")


def jobs():
    return yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))["jobs"]


def named(job, name):
    found = [s for s in jobs()[job]["steps"] if s.get("name") == name]
    assert len(found) == 1, (job, name, found)
    return found[0]


def suite_of(name):
    return named(name, "Suite" if name == "tests-shard" else "Suite on the real base")


# The shape of the jobs.


@pytest.mark.parametrize("name", sorted(SHARDED))
def test_a_sharded_job_takes_its_slice_from_its_one_list(name):
    job = jobs()[name]
    shards = job["strategy"]["matrix"]
    assert list(shards) == ["shard"]
    assert shards["shard"] == list(range(1, len(shards["shard"]) + 1)) and len(shards["shard"]) >= 2
    assert job["strategy"]["fail-fast"] is False
    assert job["needs"] == "scope"
    assert job["if"] == f"${{{{ !cancelled() && ({WHOLE[SHARDED[name][0]]}) }}}}"
    assert "continue-on-error" not in yaml.safe_dump(job)


@pytest.mark.parametrize("name", sorted(SHARDED))
def test_a_shard_runs_and_lists_the_same_targets_and_uploads_both(name):
    verdict_job, profile = SHARDED[name]
    suite = suite_of(name)
    # Eight tests at once in tests-shard (#1593); real-base-shard has it from its `ci` profile.
    threads = {"NEXTEST_TEST_THREADS": "8"} if name == "tests-shard" else {}
    assert suite["env"] == {**threads, "SHARD": SHARD}
    assert "if" not in suite
    lines = suite["run"].splitlines()
    runs = [line for line in lines if "cargo nextest run" in line]
    lists = [line for line in lines if "cargo nextest list" in line]
    assert len(runs) == 1 and runs[0].endswith(' "${args[@]}" || status=$?'), runs
    assert f"--profile {profile} " in runs[0] and "--no-fail-fast" in runs[0]
    # Nothing leaves out a test of the shard's own targets.
    assert not {"--partition", "-E", "--filterset", "--filter-expr", "--skip"} & set(runs[0].split()), runs
    assert lists == [
        f'cargo nextest list --locked --profile {profile} "${{args[@]}}"'
        ' --message-format json > "$dir/list.json"'
    ]
    assert f"dir=target/nextest/{profile}" in lines
    removed = 'rm -f "$dir/shard" "$dir/targets" "$dir/list.json" "$dir/junit.xml"'
    assert lines.index(removed) < lines.index(runs[0]) < lines.index(lists[0])
    assert lines[-2:] == ['echo "$SHARD" > "$dir/shard"', 'exit "$status"']

    upload = named(name, "Keep the shard's report")
    assert upload["if"] == "always()" and upload["uses"].startswith("actions/upload-artifact@")
    assert upload["with"]["name"] == f"{name}-${{{{ matrix.shard }}}}"
    assert upload["with"]["overwrite"] is True
    assert upload["with"]["path"].split() == [
        f"target/nextest/{profile}/{f}" for f in ("shard", "targets", "list.json", "junit.xml")
    ]
    download = [s for s in jobs()[verdict_job]["steps"] if str(s.get("uses", "")).startswith("actions/download-artifact@")]
    assert [(s["if"], s["with"]) for s in download] == [(WHOLE[verdict_job], {"pattern": f"{name}-*", "path": "shards"})]


@pytest.mark.parametrize("name", sorted(SHARDED))
@pytest.mark.parametrize("status", [0, 100])
def test_a_shard_whose_tests_fail_still_reports_and_still_fails(tmp_path, name, status):
    """Without its list and shard string, the verdict could not name the failed tests."""
    r, made, _ = run_suite(tmp_path, name, "2/2", TREE, status)
    assert r.returncode == status, r.stdout + r.stderr
    assert (made / "list.json").read_text() == "{}\n"
    assert (made / "shard").read_text() == "2/2\n"
    assert (made / "targets").read_text().splitlines() == TREE_NAMES


# The deal of the targets, run from the suite steps with a stand-in cargo.


def target(name, kind="test"):
    return {"name": name, "kind": [kind]}


TREE = [
    target("makiba", "lib"),
    target("makiba", "bin"),
    target("makiba-fake-agent", "bin"),
    target("build-script-build", "custom-build"),
    *(target(f"t{i:02}") for i in reversed(range(20))),
    target(PINNED),
]
TREE_NAMES = sorted(
    ["makiba", "makiba::bin/makiba", "makiba::bin/makiba-fake-agent", f"makiba::{PINNED}"]
    + [f"makiba::t{i:02}" for i in range(20)]
)


def tree_of(name):
    """The tree with every file the first shard of job name has alone, and its targets' names."""
    more = [t for t in ALONE[name] if t != PINNED]
    return [*TREE, *map(target, more)], sorted(TREE_NAMES + [f"makiba::{t}" for t in more])


def run_suite(tmp_path, name, shard, tree, status=0):
    """The suite step of job name as shard `shard`; cargo answers `metadata` with tree. Returns the
    result, the folder of the report and every other call of cargo, as its arguments."""
    made = tmp_path / "target" / "nextest" / "ci"
    metadata = {"packages": [{"name": "makiba", "targets": tree}]}
    (tmp_path / "answer.json").write_text(json.dumps(metadata))
    (tmp_path / "log").write_text("")
    # `cargo nextest run` ends with RUN_STATUS; `cargo nextest list` writes a list.
    for path, body in (
        (
            tmp_path / "bin" / "cargo",
            f'if [ "$1" = metadata ]; then cat "{tmp_path}/answer.json"; exit 0; fi\n'
            f'echo "$*" >> "{tmp_path}/log"\n'
            '[ "$2" != run ] || exit "$RUN_STATUS"\necho "{}"\n',
        ),
        (tmp_path / ".makiba-base" / "bin" / "hc", "exit 0\n"),
    ):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/sh\n" + body)
        path.chmod(0o755)
    env = {
        "PATH": f"{tmp_path / 'bin'}:/usr/bin:/bin",
        "HOME": str(tmp_path),
        "SHARD": shard,
        "RUN_STATUS": str(status),
    }
    r = subprocess.run(
        ["bash", "-e", "-c", suite_of(name)["run"]], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=60
    )
    return r, made, [line.split() for line in (tmp_path / "log").read_text().splitlines()]


def taken(call):
    """The targets a cargo call names, under nextest's names; the library and the binaries by option."""
    names = [f"makiba::{call[i + 1]}" for i, word in enumerate(call) if word == "--test"]
    if "--lib" in call:
        names.append("makiba")
    if "--bins" in call:
        names += ["makiba::bin/makiba", "makiba::bin/makiba-fake-agent"]
    return names


@pytest.mark.parametrize("name", sorted(ALONE))
@pytest.mark.parametrize("n", [2, 3, 8, 9])
def test_every_target_is_dealt_to_exactly_one_shard(tmp_path, name, n):
    tree, tree_names = tree_of(name)
    dealt = collections.Counter()
    for k in range(1, n + 1):
        r, made, calls = run_suite(tmp_path, name, f"{k}/{n}", tree)
        assert r.returncode == 0, r.stdout + r.stderr
        assert (made / "targets").read_text().splitlines() == tree_names
        (run,) = [c for c in calls if c[:2] == ["nextest", "run"]]
        (listed,) = [c for c in calls if c[:2] == ["nextest", "list"]]
        assert taken(run) == taken(listed)
        dealt += collections.Counter(taken(run))
        if k == 1:
            assert sorted(taken(run)) == sorted(t for t in tree_names if "::t" not in t)
        else:
            assert "--lib" not in run and "--bins" not in run
            assert abs(len(taken(run)) - 20 / (n - 1)) < 1
    assert dealt == collections.Counter(tree_names)


@pytest.mark.parametrize("name", sorted(ALONE))
def test_the_first_shard_alone_builds_what_the_pinned_file_runs_again(tmp_path, name):
    (tmp_path / "tests").mkdir()
    for file, text in (
        ("t01", "makibad::run_until(MODE_ENV)"),
        ("t02", "fn in_mode() { MAKIBA_MERGE_APPROVAL_MODE }"),
        ("t03", "makibad::run_until()"),
        ("t04", "MODE_ENV"),
    ):
        (tmp_path / "tests" / f"{file}.rs").write_text(text)
    r, _, calls = run_suite(tmp_path, name, "1/3", TREE)
    assert r.returncode == 0, r.stdout + r.stderr
    build = calls[0]
    assert build[:3] == ["test", "--locked", "--no-run"]
    assert set(taken(build)) - set(taken(calls[1])) == {"makiba::t01", "makiba::t02"}
    assert set(taken(calls[1])) <= set(taken(build))
    r, _, calls = run_suite(tmp_path, name, "2/3", TREE)
    assert r.returncode == 0 and [c[0] for c in calls] == ["nextest", "nextest"], calls


@pytest.mark.parametrize("name", sorted(ALONE))
@pytest.mark.parametrize(
    "shard,tree",
    [
        ("2/3", [*TREE, target("shown", "example")]),
        ("2/3", [*TREE, target("timed", "bench")]),
        ("1/1", TREE),
        ("4/3", TREE),
        ("3/3", [target("makiba", "lib"), target(PINNED), target("t00")]),
    ],
)
def test_a_deal_that_would_leave_a_target_out_is_red(tmp_path, name, shard, tree):
    r, made, calls = run_suite(tmp_path, name, shard, tree)
    assert r.returncode == 1 and calls == [], r.stdout + r.stderr
    assert not (made / "shard").exists()


def deal(name):
    run = suite_of(name)["run"]
    return run[run.index("dir=target/nextest/ci\n") : run.index("# A failed test still leaves")]


def test_the_two_jobs_deal_with_one_text():
    assert deal("tests-shard") == deal("real-base-shard")


def test_the_macos_job_deals_with_the_same_text_but_for_the_files_alone():
    def code(name):
        """The deal without its comments."""
        return "".join(f"{line}\n" for line in deal(name).splitlines() if not line.lstrip().startswith("#"))

    linux, macos = code("real-base-shard"), code("macos-shard")
    for old, new in (
        (f'alone = "{PINNED}"\n', f'alone = ("{ALONE["macos-shard"][0]}", "{PINNED}")\n'),
        ("if t != alone)", "if t not in alone)"),
        ("if t == alone]", "if t in alone]"),
    ):
        assert linux.count(old) == 1, old
        linux = linux.replace(old, new)
    assert macos == linux


def test_each_file_a_first_shard_has_alone_is_in_the_tree():
    """A renamed file would go to another shard and make it the longest, with nothing red."""
    for files in ALONE.values():
        for file in files:
            assert (ROOT / "tests" / f"{file}.rs").is_file(), file


def test_the_ci_profile_writes_the_report_the_shards_upload():
    config = (ROOT / ".config" / "nextest.toml").read_text(encoding="utf-8")
    assert '[profile.ci.junit]\npath = "junit.xml"\n' in config


@pytest.mark.parametrize("name", sorted(SHARDED))
@pytest.mark.parametrize("index,runs", [("0", True), ("1", False)])
def test_the_doctests_run_in_the_first_shard_only(tmp_path, name, index, runs):
    step = named(name, "Doctests")
    assert step["env"] == {"SHARD_INDEX": "${{ strategy.job-index }}"} and "if" not in step
    log = tmp_path / "log"
    log.write_text("")
    cargo = tmp_path / "cargo"
    cargo.write_text('#!/bin/sh\necho "$*" >> "$LOG"\n')
    cargo.chmod(0o755)
    env = {"PATH": f"{tmp_path}:/usr/bin:/bin", "LOG": str(log), "SHARD_INDEX": index}
    r = subprocess.run(["bash", "-e", "-c", step["run"]], env=env, capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
    assert log.read_text().splitlines() == (["test --locked --doc"] if runs else [])


def test_the_negative_check_runs_in_every_real_base_shard():
    step = named("real-base-shard", "The real base is what ran (a missing hc must fail the fixture)")
    assert "if" not in step
    assert "MAKIBA_TEST_REAL_BASE=1 HC_BIN=/nonexistent cargo nextest run --locked --test base_fixture" in step["run"]


@pytest.mark.parametrize("name", sorted(SHARDED))
def test_a_shard_removes_makibas_outputs_last_before_the_cache_is_saved(name):
    """#1598: actions/cache saves after the last step; one key for every shard of a job."""
    verdict_job = SHARDED[name][0]
    steps = jobs()[name]["steps"]
    assert steps[-1] == {
        "name": "Keep only the dependencies in the cache",
        "run": "cargo clean --locked -p makiba\nrm -rf target/tmp\n",
    }
    (cache,) = [s for s in steps if str(s.get("uses", "")).startswith("actions/cache@")]
    assert f"-cargo-deps-{verdict_job}-${{{{ hashFiles(" in cache["with"]["key"]


@pytest.mark.parametrize("name", sorted(VERDICTS))
def test_a_verdict_is_passed_every_needed_result_and_always_runs(name):
    job = jobs()[name]
    also = ["real-base-reach"] if name == "real-base" else []
    assert job["needs"] == ["scope", *VERDICTS[name], *also]
    assert job["if"] == "${{ always() }}"
    assert "continue-on-error" not in yaml.safe_dump(job)
    assert job["steps"][0]["if"] == "cancelled()" and job["steps"][0]["run"] == "exit 1"
    step = named(name, "Verdict over the shards")
    assert step["if"] == WHOLE[name] and job["steps"][-1] == step
    env = dict(step["env"])
    assert env.pop("RESULTS").replace("${{ ", "").replace(" }}", "").split() == [
        f"{n}=needs.{n}.result" for n in VERDICTS[name]
    ]
    assert env == ({"REAL_BASE": "1"} if name == "real-base" else {})


def test_the_two_verdicts_are_one_text():
    assert named("tests", "Verdict over the shards")["run"] == named("real-base", "Verdict over the shards")["run"]


def test_the_macos_verdict_over_the_shards_is_the_same_text():
    assert named("macos", "Verdict over the shards")["run"] == named("tests", "Verdict over the shards")["run"]


# The verdict step, run on made-up reports.


TESTS = {
    ("makiba", "unit::one"): False,
    ("makiba::alpha", "a"): False,
    ("makiba::alpha", "b"): False,
    ("makiba::alpha", "helper"): True,
    EVENTS_TEST: False,
}
NOT_IGNORED = [k for k, ignored in TESTS.items() if not ignored]
EMPTY = "makiba::bin/makiba"  # a program with no test
PROGRAMS = ["makiba", "makiba::alpha", EVENTS_TEST[0], EMPTY]


def split(n):
    return [PROGRAMS[k::n] for k in range(n)]


class Report:
    def __init__(self, k, n, programs):
        self.shard = f"{k}/{n}"
        self.targets = sorted(PROGRAMS)  # every target of the tree
        self.programs = list(programs)  # built here, so in the list
        self.tests = {k: ignored for k, ignored in TESTS.items() if k[0] in programs}
        self.ran = [k for k, ignored in self.tests.items() if not ignored]  # in the JUnit report
        self.filtered = {}  # (binary, test) -> filter-match
        self.status = {}  # binary -> suite status
        self.times = {}
        self.failed = []

    def write(self, d):
        d.mkdir(parents=True, exist_ok=True)
        suites = {b: {"status": self.status.get(b, "listed"), "testcases": {}} for b in self.programs}
        for (binary, name), ignored in self.tests.items():
            if (binary, name) in self.filtered:
                match = self.filtered[binary, name]
            elif ignored:
                match = {"status": "mismatch", "reason": "ignored"}
            else:
                match = {"status": "matches"}
            suites[binary]["testcases"][name] = {"ignored": ignored, "filter-match": match}
        cases = "".join(
            f'<testcase classname="{b}" name="{t}" time="{self.times.get((b, t), 16.0)}">'
            f'{"<failure/>" if (b, t) in self.failed else ""}</testcase>'
            for b, t in self.ran
        )
        (d / "shard").write_text(self.shard + "\n")
        (d / "targets").write_text("".join(f"{t}\n" for t in self.targets))
        (d / "list.json").write_text(json.dumps({"rust-suites": suites}))
        (d / "junit.xml").write_text(f"<testsuites><testsuite>{cases}</testsuite></testsuites>")


def reports(n=2):
    return [Report(k + 1, n, programs) for k, programs in enumerate(split(n))]


def judge(tmp_path, made, job="tests", results=None, flat=False):
    """The verdict step of job over the reports `made`, as downloaded into shards/."""
    step = named(job, "Verdict over the shards")
    (tmp_path / "shards").mkdir()
    for i, report in enumerate(made):
        report.write(tmp_path / "shards" if flat else tmp_path / "shards" / f"x-{i}")
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(tmp_path)}
    env.update({k: v for k, v in step["env"].items() if k != "RESULTS"})
    env["RESULTS"] = " ".join(f"{n}={(results or {}).get(n, 'success')}" for n in VERDICTS[job])
    return subprocess.run(["bash", "-e", "-c", step["run"]], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=60)


@pytest.mark.parametrize("job", sorted(VERDICTS))
@pytest.mark.parametrize("n", [2, 3])
def test_a_complete_split_is_green(tmp_path, job, n):
    r = judge(tmp_path, reports(n), job)
    assert r.returncode == 0, r.stdout + r.stderr
    assert f"{len(NOT_IGNORED)} tests, each run by exactly one of {n} shards" in r.stdout


def test_one_report_downloaded_without_a_folder_of_its_own_is_read(tmp_path):
    r = judge(tmp_path, reports(1), flat=True)
    assert r.returncode == 0, r.stdout + r.stderr


@pytest.mark.parametrize(
    "job,needed", [(job, n) for job, needs in sorted(VERDICTS.items()) for n in needs]
)
@pytest.mark.parametrize("result", ["failure", "skipped", "cancelled", ""])
def test_a_needed_job_that_did_not_succeed_is_red(tmp_path, job, needed, result):
    r = judge(tmp_path, reports(), job, results={needed: result})
    assert r.returncode == 1, r.stdout + r.stderr


def test_no_result_passed_in_is_red(tmp_path):
    step = named("tests", "Verdict over the shards")
    (tmp_path / "shards").mkdir()
    for i, report in enumerate(reports()):
        report.write(tmp_path / "shards" / str(i))
    r = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=tmp_path, capture_output=True, text=True, timeout=60)
    assert r.returncode == 1 and "result was passed in" in r.stdout, r.stdout + r.stderr


def _no_report(made):
    made.clear()


def _a_missing_report(made):
    del made[1]


def _a_missing_shard_whose_tests_another_ran(made):
    made[0] = Report(1, 2, PROGRAMS)
    del made[1]


def _one_shard_number_twice(made):
    made[1].shard = made[0].shard


def _shards_of_different_totals(made):
    made[1].shard = "2/3"


def _a_shard_string_that_is_no_place(made):
    made[1].shard = "slice:2/2"


def _a_report_that_is_not_its_list(made):
    made[0].ran, made[1].ran = made[1].ran, made[0].ran


def _a_test_run_twice(made):
    binary, name = made[0].ran[0]
    made[1].programs.append(binary)
    made[1].tests[binary, name] = False
    made[1].ran.append((binary, name))


def _a_test_twice_in_one_report(made):
    made[0].ran.append(made[0].ran[0])


def _a_test_nobody_runs(made):
    made[0].ran.pop()


def _a_test_no_list_names(made):
    made[0].ran.append(("makiba::alpha", "unheard_of"))


def _lists_that_differ(made):
    made[1].targets.append("makiba::only_here")


def _a_target_in_no_shard(made):
    for report in made:
        report.targets.append("makiba::left_out")


def _a_target_with_no_test_in_no_shard(made):
    for report in made:
        report.programs = [b for b in report.programs if b != EMPTY]


def _a_target_in_two_shards(made):
    (one,) = [report for report in made if EMPTY not in report.programs]
    one.programs.append(EMPTY)


def _a_program_that_is_no_target(made):
    made[0].programs.append("makiba::unheard_of")


def _no_target_named(made):
    for report in made:
        report.targets = []


def _a_target_named_twice(made):
    for report in made:
        report.targets.append(report.targets[0])


def _a_suite_that_is_not_listed(made):
    for report in made:
        report.status["makiba::alpha"] = "skipped"


def _filtered_out(made, reason):
    for report in made:
        report.ran = [k for k in report.ran if k != ("makiba::alpha", "a")]
        report.filtered["makiba::alpha", "a"] = {"status": "mismatch", "reason": reason}


def _a_test_filtered_out(made):
    _filtered_out(made, "default-filter")


def _a_test_left_to_another_partition(made):
    _filtered_out(made, "partition")


def _nothing_listed(made):
    for report in made:
        report.tests, report.ran = {}, []


@pytest.mark.parametrize(
    "broken,why",
    [
        (_no_report, "not of shards 1 to N"),
        (_a_missing_report, "not of shards 1 to N"),
        (_a_missing_shard_whose_tests_another_ran, "not of shards 1 to N"),
        (_one_shard_number_twice, "not of shards 1 to N"),
        (_shards_of_different_totals, "not of shards 1 to N"),
        (_a_shard_string_that_is_no_place, "not K/N"),
        (_a_report_that_is_not_its_list, "not assigned [("),
        (_a_test_run_twice, "not each test run by exactly one shard"),
        (_a_test_twice_in_one_report, "not each test run by exactly one shard"),
        (_a_test_nobody_runs, "not each test run by exactly one shard"),
        (_a_test_no_list_names, "not each test run by exactly one shard"),
        (_lists_that_differ, "its list of targets differs"),
        (_a_target_in_no_shard, "not each target built by exactly one shard: missing ['makiba::left_out']"),
        (_a_target_with_no_test_in_no_shard, f"not each target built by exactly one shard: missing ['{EMPTY}']"),
        (_a_target_in_two_shards, f"twice or unknown ['{EMPTY}']"),
        (_a_program_that_is_no_target, "twice or unknown ['makiba::unheard_of']"),
        (_no_target_named, "0 targets is empty"),
        (_a_target_named_twice, "names one twice"),
        (_a_suite_that_is_not_listed, "is skipped, not listed"),
        (_a_test_filtered_out, "a is filtered out"),
        (_a_test_left_to_another_partition, "a is filtered out"),
        (_nothing_listed, "no test is listed"),
    ],
)
def test_a_wrong_split_is_red(tmp_path, broken, why):
    made = reports()
    broken(made)
    r = judge(tmp_path, made)
    assert r.returncode == 1 and "VERDICT: " in r.stdout and why in r.stdout, r.stdout + r.stderr


@pytest.mark.parametrize("name", ["shard", "targets", "list.json", "junit.xml"])
def test_a_report_without_one_of_its_files_is_red(tmp_path, name):
    step = named("tests", "Verdict over the shards")
    for i, report in enumerate(reports()):
        report.write(tmp_path / "shards" / str(i))
    (tmp_path / "shards" / "1" / name).unlink()
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "RESULTS": "tests-shard=success tests-py=success"}
    r = subprocess.run(["bash", "-e", "-c", step["run"]], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=60)
    assert r.returncode == 1 and "VERDICT: report " in r.stdout, r.stdout + r.stderr


def test_the_failed_tests_are_named(tmp_path):
    made = reports()
    made[0].failed = [made[0].ran[0]]
    r = judge(tmp_path, made, results={"tests-shard": "failure"})
    binary, name = made[0].ran[0]
    assert r.returncode == 1 and f"FAILED {binary} {name} (1/2)" in r.stdout, r.stdout + r.stderr


def _events_test_absent(made):
    for report in made:
        report.tests.pop(EVENTS_TEST, None)
        report.ran = [k for k in report.ran if k != EVENTS_TEST]


def _events_test_on_the_stand_in(made):
    for report in made:
        report.times[EVENTS_TEST] = 0.1


@pytest.mark.parametrize("broken", [_events_test_absent, _events_test_on_the_stand_in])
def test_real_base_is_red_when_the_real_base_did_not_run(tmp_path, broken):
    made = reports()
    broken(made)
    r = judge(tmp_path, made, "real-base")
    assert r.returncode == 1 and "real" in r.stdout, r.stdout + r.stderr


def test_real_base_is_red_when_the_events_test_ran_twice(tmp_path):
    made = reports()
    for report in made:
        if EVENTS_TEST not in report.ran:
            report.programs.append(EVENTS_TEST[0])
            report.tests[EVENTS_TEST] = False
            report.ran.append(EVENTS_TEST)
    r = judge(tmp_path, made, "real-base")
    assert r.returncode == 1 and "2 entries in the JUnit reports" in r.stdout, r.stdout + r.stderr


def test_tests_does_not_ask_that_the_real_base_ran(tmp_path):
    made = reports()
    _events_test_on_the_stand_in(made)
    r = judge(tmp_path, made, "tests")
    assert r.returncode == 0, r.stdout + r.stderr
