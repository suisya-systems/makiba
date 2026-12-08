"""A pull request runs the part of real-base its change can reach; the queue runs it whole (Issue 1723).

`real-base` of `.github/workflows/ci.yml` runs the whole suite again on the real base. On a pull
request past its test commit, when every changed path is of the form the step `reach` of the job
`scope` accepts, the job `real-base-reach` runs only the test targets whose text names the real base,
in place of `real-base-shard`. Everything else, and every doubt, is the whole suite
(docs/acceptance-check.md, The real base at a pull request).

The steps are taken from the file and run with bash, in temporary repositories and with a stand-in
`cargo`. `problems(text)` lists what is wrong with who runs when; the real file has none, and each
mutated copy has at least one.
"""

import itertools
import os
import subprocess
from pathlib import Path

import pytest
import yaml

from test_ci_test_commit_scope import Ctx, holds, steps_for

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
USERS = ("base_fixture", "base_compat", "fake_agent", "real_base_wire")
ENV = {
    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_CONFIG_SYSTEM": "/dev/null",
    **{f"GIT_{who}_{k}": v for who in ("AUTHOR", "COMMITTER") for k, v in (("NAME", "t"), ("EMAIL", "t@example.com"))},
}


def ci_text():
    return WORKFLOW.read_text(encoding="utf-8")


def jobs(text=None):
    return yaml.safe_load(text or ci_text())["jobs"]


def named(job, name):
    (step,) = [s for s in jobs()[job]["steps"] if s.get("name") == name]
    return step


def bash(step, cwd, env):
    assert "${{" not in step["run"]
    return subprocess.run(["bash", "-e", "-c", step["run"]], cwd=cwd, env=env, capture_output=True, text=True, timeout=60)


# Who runs when.


def problems(text):
    out = []
    js = jobs(text)
    if js["scope"]["outputs"].get("real_base") != "${{ steps.reach.outputs.real_base }}":
        out.append("scope does not output real_base from its step reach")
    values = ("reach", "whole", "")
    for event, scope, real, ok in itertools.product(
        ("pull_request", "merge_group", "push"), ("true", "false", ""), values, (True, False)
    ):
        ctx = Ctx(event, scope, ok=ok, real_base=real)
        at = f"{event}, test_commit {scope!r}, real_base {real!r}, ok {ok}"
        shortened = event == "pull_request" and scope == "true"
        part = event == "pull_request" and not shortened and real == "reach"
        for name, want in (
            ("tests-shard", not shortened),
            ("tests-py", not shortened),
            ("real-base-shard", not shortened and not part),
            ("real-base-reach", part),
        ):
            if holds(js[name].get("if"), ctx) != want:
                out.append(f"{name} is {'not ' if want else ''}run: {at}")
        for name in ("tests", "real-base"):
            if not holds(js[name].get("if"), ctx):
                out.append(f"{name} is not run: {at}")
        if ok:
            verdict = [s["name"] for s in steps_for(js["real-base"], ctx) if "run" in s]
            want = (
                "Test commit - the real base runs at the fix" if shortened
                else "Verdict over the real base's part" if part
                else "Verdict over the shards"
            )
            if verdict != [want]:
                out.append(f"real-base runs {verdict}, not {want!r}: {at}")
    if holds(js["real-base-reach"].get("if"), Ctx("pull_request", "false", cancelled=True, real_base="reach")):
        out.append("real-base-reach runs when the run is cancelled")
    if js["real-base"]["needs"] != ["scope", "real-base-shard", "real-base-reach"]:
        out.append("real-base does not need scope and both real-base jobs")
    if js["real-base-reach"]["needs"] != "scope":
        out.append("real-base-reach does not need scope")
    if "continue-on-error" in text:
        out.append("a failure may be passed over")
    return out


def test_the_part_runs_only_on_a_pull_request_that_may_and_the_whole_suite_everywhere_else():
    assert problems(ci_text()) == []


PART = (
    "github.event_name == 'pull_request' && needs.scope.outputs.test_commit != 'true'"
    " && needs.scope.outputs.real_base == 'reach'"
)
MUTANTS = {
    "the part on every event": ("!cancelled() && " + PART, "!cancelled() && needs.scope.outputs.real_base == 'reach'"),
    "the part when in doubt": ("!cancelled() && " + PART, "!cancelled() && " + PART.replace("== 'reach'", "!= 'whole'")),
    "the whole only when said": ("needs.scope.outputs.real_base != 'reach')) }}", "needs.scope.outputs.real_base == 'whole')) }}"),
    "no shards in the queue": (
        "!cancelled() && (github.event_name != 'pull_request' || (",
        "!cancelled() && (github.event_name == 'push' || (",
    ),
    "a verdict over the part in the queue": ("        if: " + PART + "\n", "        if: needs.scope.outputs.real_base == 'reach'\n"),
    "no verdict over the part": ("        if: " + PART + "\n", "        if: " + PART + " && github.event_name == 'push'\n"),
    "a verdict that does not wait": ("needs: [scope, real-base-shard, real-base-reach]", "needs: [scope, real-base-shard]"),
    "no output": ("      real_base: ${{ steps.reach.outputs.real_base }}\n", ""),
}


@pytest.mark.parametrize("name", sorted(MUTANTS))
def test_the_check_catches_a_broken_workflow(name):
    old, new = MUTANTS[name]
    text = ci_text()
    assert text.count(old) == 1, old
    assert problems(text.replace(old, new)) != []


# The step `reach`, run in temporary repositories.


def git(repo, *args):
    r = subprocess.run(["git", *args], cwd=repo, env=ENV, capture_output=True, text=True, timeout=60)
    assert r.returncode == 0, r.stderr
    return r.stdout.strip()


def commit(repo, *paths, text="x\n"):
    for p in paths:
        (repo / p).parent.mkdir(parents=True, exist_ok=True)
        (repo / p).write_text(text)
        git(repo, "add", "--", p)
    git(repo, "commit", "-q", "--allow-empty", "-m", "c")
    return git(repo, "rev-parse", "HEAD")


@pytest.fixture
def repo(tmp_path):
    r = tmp_path / "repo"
    r.mkdir()
    git(r, "init", "-q", "-b", "main")
    return r


def reach(tmp_path, repo, base, head):
    (step,) = [s for s in jobs()["scope"]["steps"] if s.get("id") == "reach"]
    assert step["if"] == "github.event_name == 'pull_request'"
    assert step["env"] == {
        "BASE_SHA": "${{ github.event.pull_request.base.sha }}",
        "HEAD_SHA": "${{ github.event.pull_request.head.sha }}",
    }
    out = tmp_path / "out"
    out.write_text("")
    env = {**ENV, "BASE_SHA": base, "HEAD_SHA": head, "GITHUB_OUTPUT": str(out), "RUNNER_TEMP": str(tmp_path)}
    r = bash(step, repo, env)
    assert r.returncode == 0, r.stdout + r.stderr
    return out.read_text()


REACH, WHOLE = "real_base=reach\n", "real_base=whole\n"
ACCEPTED = [
    "src/daemon/door.rs", "src/screen.rs", "src/db/schema.sql", "tests/door.rs", "tests/test_x.py",
    "docs/a/b.md", "roles/worker/rules.md", "skills/a/SKILL.md", "README.md", "src/new file.rs",
]
REFUSED = [
    "src/base/herdr.rs", "src/base/herdr/a.rs", "src/agents/mod.rs", "src/up.rs", "src/down.rs", "src/restart.rs",
    "src/upgrade.rs", "src/cli.rs", "src/main.rs", "src/lib.rs", "src/transport.rs", "src/build.rs",
    "tests/common/mod.rs", "tests/fixtures/a.rs", "tests/sub/test_x.py", "tests/conftest.py", "tests/a.json",
    "scripts/install-base.sh", "tools/a.py", ".github/workflows/ci.yml", ".config/nextest.toml", "Cargo.toml",
    "Cargo.lock", "build.rs", "rust-toolchain.toml", "README.md.rs", "new/a.rs", "docs", "x\nsrc/a.rs",
]


@pytest.mark.parametrize("path", ACCEPTED)
def test_an_accepted_path_is_reach(tmp_path, repo, path):
    base = commit(repo)
    assert reach(tmp_path, repo, base, commit(repo, path)) == REACH


@pytest.mark.parametrize("path", REFUSED)
def test_any_other_path_is_whole_beside_accepted_ones_too(tmp_path, repo, path):
    base = commit(repo)
    assert reach(tmp_path, repo, base, commit(repo, path)) == WHOLE
    assert reach(tmp_path, repo, base, commit(repo, "src/a.rs", "tests/z.rs")) == WHOLE


def test_a_file_moved_or_deleted_out_of_the_base_is_whole(tmp_path, repo):
    base = commit(repo, "src/base/a.rs", "src/base/b.rs", text="line\n" * 50)
    git(repo, "mv", "src/base/a.rs", "src/a.rs")
    assert reach(tmp_path, repo, base, commit(repo)) == WHOLE
    git(repo, "reset", "-q", "--hard", base)
    git(repo, "rm", "-q", "src/base/b.rs")
    assert reach(tmp_path, repo, base, commit(repo)) == WHOLE


def test_what_the_base_landed_meanwhile_does_not_count(tmp_path, repo):
    commit(repo)
    git(repo, "checkout", "-q", "-b", "pr")
    head = commit(repo, "src/a.rs")
    git(repo, "checkout", "-q", "main")
    assert reach(tmp_path, repo, commit(repo, "Cargo.toml"), head) == REACH


def test_no_change_and_a_commit_git_does_not_have_are_whole(tmp_path, repo):
    base = commit(repo)
    assert reach(tmp_path, repo, base, commit(repo)) == WHOLE
    assert reach(tmp_path, repo, "0" * 40, base) == WHOLE
    assert reach(tmp_path, repo, "", base) == WHOLE


# The job real-base-reach.

RUN = "The tests that name the real base"
NEGATIVE = "The real base is what ran (a missing hc must fail the fixture)"


def run_part(tmp_path, cwd, cargo_status=0, took="16.0", report=True):
    bindir = tmp_path / "bin"
    hc = tmp_path / ".makiba-base" / "bin" / "hc"
    case = f'<testcase classname="makiba::real_base_wire" name="events_subscribe_sends_a_snapshot_then_notices_and_heartbeats" time="{took}"/>'
    junit = f"<testsuites><testsuite>{case if report else ''}</testsuite></testsuites>"
    write = f"mkdir -p target/nextest/ci\ncat > target/nextest/ci/junit.xml <<'X'\n{junit}\nX\n"
    cargo = f'echo "$MAKIBA_TEST_REAL_BASE $HC_BIN $*" > "$LOG"\n{write}exit {cargo_status}\n'
    for f, body in ((bindir / "cargo", cargo), (hc, "exit 0\n")):
        f.parent.mkdir(parents=True)
        f.write_text("#!/bin/sh\n" + body)
        f.chmod(0o755)
    log = tmp_path / "log"
    log.write_text("")
    env = {**ENV, "PATH": f"{bindir}:{ENV['PATH']}", "HOME": str(tmp_path), "LOG": str(log)}
    r = bash(named("real-base-reach", RUN), cwd, env)
    return r, log.read_text(), str(hc)


def made_tests(tmp_path, texts):
    d = tmp_path / "made"
    (d / "tests" / "common").mkdir(parents=True)
    for name, text in {**{n: "REAL_BASE" for n in USERS}, "common/mod": "REAL_BASE", **texts}.items():
        if text is not None:
            (d / "tests" / f"{name}.rs").write_text(text + "\n")
    return d


NAMES_IT = {
    "a": "let b = base();", "b": "use common::running_base;", "c": "if real_wanted() {}",
    "d": '"MAKIBA_TEST_REAL_BASE"', "e": '.env("HC_BIN", x)', "f": "use common::{base as b};", "g": "use common::*;",
}


def test_the_part_is_every_target_that_names_the_real_base(tmp_path):
    texts = {**NAMES_IT, "other": "fn database() {}\nlet x = database();", "approval_mode_pinned_targets": "REAL_BASE"}
    r, log, hc = run_part(tmp_path, made_tests(tmp_path, texts))
    assert r.returncode == 0, r.stdout + r.stderr
    words = log.split()
    assert words[:7] == ["1", hc, "nextest", "run", "--locked", "--profile", "ci"] and words[7] == "--no-fail-fast"
    assert words[8::2] == ["--test"] * len(words[9::2])
    assert sorted(words[9::2]) == sorted([*USERS, *NAMES_IT])


def test_the_tree_has_the_targets_that_use_the_real_base(tmp_path):
    """Run on a copy of this repository's own test files."""
    d = tmp_path / "copy"
    (d / "tests").mkdir(parents=True)
    for f in (ROOT / "tests").glob("*.rs"):
        (d / "tests" / f.name).write_bytes(f.read_bytes())
    r, log, _ = run_part(tmp_path, d)
    assert r.returncode == 0, r.stdout + r.stderr
    words = log.split()
    assert set(USERS) < set(words) and "approval_mode_pinned_targets" not in words


@pytest.mark.parametrize("gone", USERS)
def test_the_part_fails_when_a_target_that_uses_the_real_base_is_not_found(tmp_path, gone):
    r, log, _ = run_part(tmp_path, made_tests(tmp_path, {gone: None}))
    assert r.returncode != 0 and f"tests/{gone}.rs is not among" in r.stdout and log == ""


@pytest.mark.parametrize("broken", [{"cargo_status": 100}, {"took": "0.1"}, {"report": False}])
def test_the_part_fails_when_a_test_fails_or_the_real_base_did_not_run(tmp_path, broken):
    r, log, _ = run_part(tmp_path, made_tests(tmp_path, {}), **broken)
    assert r.returncode != 0 and log != ""


def test_the_part_keeps_the_negative_check_and_saves_no_cache():
    steps = jobs()["real-base-reach"]["steps"]
    assert all("if" not in s for s in steps)
    assert named("real-base-reach", NEGATIVE)["run"] == named("real-base-shard", NEGATIVE)["run"]
    (cache,) = [s for s in steps if str(s.get("uses", "")).startswith("actions/cache")]
    (shard,) = [s for s in jobs()["real-base-shard"]["steps"] if str(s.get("uses", "")).startswith("actions/cache")]
    assert cache["uses"].startswith("actions/cache/restore@") and cache["with"] == shard["with"]


# The verdict over the part.


@pytest.mark.parametrize("scope", ["success", "failure", "cancelled", "skipped", ""])
@pytest.mark.parametrize("part", ["success", "failure", "cancelled", "skipped", ""])
def test_the_verdict_is_green_only_when_both_jobs_succeeded(tmp_path, scope, part):
    step = named("real-base", "Verdict over the real base's part")
    given = step["env"]["RESULTS"]
    assert list(step["env"]) == ["RESULTS"]
    for k, v in (("scope", scope), ("real-base-reach", part)):
        assert f"${{{{ needs.{k}.result }}}}" in given
        given = given.replace(f"${{{{ needs.{k}.result }}}}", v)
    r = bash(step, tmp_path, {**ENV, "RESULTS": given})
    assert (r.returncode == 0) == (scope == part == "success")
