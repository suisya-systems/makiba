"""CI splits the suite over runners behind the same required checks (Issue 1597).

`tests` and `real-base` of `.github/workflows/ci.yml` are verdicts over the matrix jobs
`tests-shard` and `real-base-shard` (and `tests-py`). Each shard runs one slice of the suite,
`slice:K/N` with N the length of its own matrix list, and uploads that string, the list of every
test taken with the same slice, and its JUnit report. A verdict is green only when every needed job
succeeded, the reports are of shards 1 to N once each, and every non-ignored test is run by exactly
one of them; `real-base` also reads there that the real base ran.

The verdict step is taken from the file and run with bash and python3 on made-up reports. Nothing
here fixes the number of shards: it is read from the matrix.
"""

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
PARTITION = "slice:${{ matrix.shard }}/${{ strategy.job-total }}"
EVENTS_TEST = ("makiba::real_base_wire", "events_subscribe_sends_a_snapshot_then_notices_and_heartbeats")


def jobs():
    return yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))["jobs"]


def named(job, name):
    found = [s for s in jobs()[job]["steps"] if s.get("name") == name]
    assert len(found) == 1, (job, name, found)
    return found[0]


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
def test_a_shard_runs_and_lists_the_same_slice_and_uploads_both(name):
    verdict_job, profile = SHARDED[name]
    suite = named(name, "Suite" if name == "tests-shard" else "Suite on the real base")
    # Eight tests at once in tests-shard (#1593); real-base-shard has it from its `ci` profile.
    threads = {"NEXTEST_TEST_THREADS": "8"} if name == "tests-shard" else {}
    assert suite["env"] == {**threads, "PARTITION": PARTITION}
    assert "if" not in suite
    lines = suite["run"].splitlines()
    runs = [line for line in lines if "cargo nextest run" in line]
    lists = [line for line in lines if "cargo nextest list" in line]
    assert len(runs) == 1 and runs[0].endswith('--partition "$PARTITION" || status=$?'), runs
    assert f"--profile {profile} " in runs[0] and "--no-fail-fast" in runs[0]
    assert lists == [
        f'cargo nextest list --locked --profile {profile} --partition "$PARTITION"'
        ' --message-format json > "$dir/list.json"'
    ]
    assert f"dir=target/nextest/{profile}" in lines
    removed = 'rm -f "$dir/shard" "$dir/list.json" "$dir/junit.xml"'
    assert lines.index(removed) < lines.index(runs[0]) < lines.index(lists[0])
    assert lines[-2:] == ['echo "$PARTITION" > "$dir/shard"', 'exit "$status"']

    upload = named(name, "Keep the shard's report")
    assert upload["if"] == "always()" and upload["uses"].startswith("actions/upload-artifact@")
    assert upload["with"]["name"] == f"{name}-${{{{ matrix.shard }}}}"
    assert upload["with"]["overwrite"] is True
    assert upload["with"]["path"].split() == [
        f"target/nextest/{profile}/{f}" for f in ("shard", "list.json", "junit.xml")
    ]
    download = [s for s in jobs()[verdict_job]["steps"] if str(s.get("uses", "")).startswith("actions/download-artifact@")]
    assert [(s["if"], s["with"]) for s in download] == [(WHOLE[verdict_job], {"pattern": f"{name}-*", "path": "shards"})]


@pytest.mark.parametrize("name", sorted(SHARDED))
@pytest.mark.parametrize("status", [0, 100])
def test_a_shard_whose_tests_fail_still_reports_and_still_fails(tmp_path, name, status):
    """Without its list and shard string, the verdict could not name the failed tests."""
    profile = SHARDED[name][1]
    suite = named(name, "Suite" if name == "tests-shard" else "Suite on the real base")
    (tmp_path / "target" / "nextest" / profile).mkdir(parents=True)
    # `cargo nextest run` ends with RUN_STATUS; `cargo nextest list` writes a list.
    for path, body in (
        (tmp_path / "bin" / "cargo", '[ "$2" != run ] || exit "$RUN_STATUS"\necho "{}"\n'),
        (tmp_path / ".makiba-base" / "bin" / "hc", "exit 0\n"),
    ):
        path.parent.mkdir(parents=True)
        path.write_text("#!/bin/sh\n" + body)
        path.chmod(0o755)
    env = {
        "PATH": f"{tmp_path / 'bin'}:/usr/bin:/bin",
        "HOME": str(tmp_path),
        "PARTITION": "slice:2/2",
        "RUN_STATUS": str(status),
    }
    r = subprocess.run(["bash", "-e", "-c", suite["run"]], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=60)
    assert r.returncode == status, r.stdout + r.stderr
    made = tmp_path / "target" / "nextest" / profile
    assert (made / "list.json").read_text() == "{}\n"
    assert (made / "shard").read_text() == "slice:2/2\n"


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


# The verdict step, run on made-up reports.


TESTS = {
    ("makiba", "unit::one"): False,
    ("makiba::alpha", "a"): False,
    ("makiba::alpha", "b"): False,
    ("makiba::alpha", "helper"): True,
    EVENTS_TEST: False,
}
NOT_IGNORED = [k for k, ignored in TESTS.items() if not ignored]
OTHER_PARTITION = {"status": "mismatch", "reason": "partition"}


def split(n):
    return [NOT_IGNORED[k::n] for k in range(n)]


class Report:
    def __init__(self, k, n, mine):
        self.shard = f"slice:{k}/{n}"
        self.mine = list(mine)  # assigned by the list
        self.ran = list(mine)  # in the JUnit report
        self.tests = dict(TESTS)
        self.filtered = {}  # (binary, test) -> filter-match
        self.status = {}  # binary -> suite status
        self.times = {}
        self.failed = []

    def write(self, d):
        d.mkdir(parents=True, exist_ok=True)
        suites = {}
        for (binary, name), ignored in self.tests.items():
            suite = suites.setdefault(binary, {"status": self.status.get(binary, "listed"), "testcases": {}})
            if (binary, name) in self.filtered:
                match = self.filtered[binary, name]
            elif ignored:
                match = {"status": "mismatch", "reason": "ignored"}
            else:
                match = {"status": "matches"} if (binary, name) in self.mine else OTHER_PARTITION
            suite["testcases"][name] = {"ignored": ignored, "filter-match": match}
        cases = "".join(
            f'<testcase classname="{b}" name="{t}" time="{self.times.get((b, t), 16.0)}">'
            f'{"<failure/>" if (b, t) in self.failed else ""}</testcase>'
            for b, t in self.ran
        )
        (d / "shard").write_text(self.shard + "\n")
        (d / "list.json").write_text(json.dumps({"rust-suites": suites}))
        (d / "junit.xml").write_text(f"<testsuites><testsuite>{cases}</testsuite></testsuites>")


def reports(n=2):
    return [Report(k + 1, n, mine) for k, mine in enumerate(split(n))]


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
    made[0].mine = made[0].ran = list(NOT_IGNORED)
    del made[1]


def _one_shard_number_twice(made):
    made[1].shard = made[0].shard


def _shards_of_different_totals(made):
    made[1].shard = "slice:2/3"


def _a_shard_string_that_is_no_slice(made):
    made[1].shard = "count:2/2"


def _a_report_that_is_not_its_list(made):
    made[0].ran, made[1].ran = made[1].ran, made[0].ran


def _a_test_run_twice(made):
    made[1].mine.append(made[0].mine[0])
    made[1].ran.append(made[0].mine[0])


def _a_test_twice_in_one_report(made):
    made[0].ran.append(made[0].ran[0])


def _a_test_nobody_runs(made):
    made[0].mine.pop()
    made[0].ran = list(made[0].mine)


def _a_test_no_list_names(made):
    made[0].ran.append(("makiba::alpha", "unheard_of"))


def _lists_that_differ(made):
    del made[1].tests["makiba::alpha", "helper"]


def _a_suite_that_is_not_listed(made):
    for report in made:
        report.status["makiba::alpha"] = "skipped"


def _a_test_filtered_out(made):
    for report in made:
        report.mine = [k for k in report.mine if k != ("makiba::alpha", "a")]
        report.ran = list(report.mine)
        report.filtered["makiba::alpha", "a"] = {"status": "mismatch", "reason": "default-filter"}


def _nothing_listed(made):
    for report in made:
        report.tests, report.mine, report.ran = {}, [], []


@pytest.mark.parametrize(
    "broken",
    [
        _no_report,
        _a_missing_report,
        _a_missing_shard_whose_tests_another_ran,
        _one_shard_number_twice,
        _shards_of_different_totals,
        _a_shard_string_that_is_no_slice,
        _a_report_that_is_not_its_list,
        _a_test_run_twice,
        _a_test_twice_in_one_report,
        _a_test_nobody_runs,
        _a_test_no_list_names,
        _lists_that_differ,
        _a_suite_that_is_not_listed,
        _a_test_filtered_out,
        _nothing_listed,
    ],
)
def test_a_wrong_split_is_red(tmp_path, broken):
    made = reports()
    broken(made)
    r = judge(tmp_path, made)
    assert r.returncode == 1 and "VERDICT: " in r.stdout, r.stdout + r.stderr


@pytest.mark.parametrize("name", ["shard", "list.json", "junit.xml"])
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
    assert r.returncode == 1 and f"FAILED {binary} {name} (slice:1/2)" in r.stdout, r.stdout + r.stderr


def _events_test_absent(made):
    for report in made:
        report.tests.pop(EVENTS_TEST, None)
        report.mine = [k for k in report.mine if k != EVENTS_TEST]
        report.ran = list(report.mine)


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
        report.mine = [k for k in report.mine if k != EVENTS_TEST] + [EVENTS_TEST]
        report.ran = list(report.mine)
    r = judge(tmp_path, made, "real-base")
    assert r.returncode == 1 and "2 entries in the JUnit reports" in r.stdout, r.stdout + r.stderr


def test_tests_does_not_ask_that_the_real_base_ran(tmp_path):
    made = reports()
    _events_test_on_the_stand_in(made)
    r = judge(tmp_path, made, "tests")
    assert r.returncode == 0, r.stdout + r.stderr
