"""Issue 2308, diff review round 1: two more ways a declared Go or JS/TS test could pass while part
of it did not.

- A JS/TS runner may report the declared file more than once (Vitest or Jest projects that each
  take it). Every entry for the file is judged: one passing entry does not hide a failing one.
- A Go test whose subtest is skipped while the test itself passes skipped a test: the checker's own
  lister counts it, so it is refused at head as any skipped test is. This case needs the real Go
  toolchain, as tests/test_acceptance_languages_2308.py's real-Go cases do.

The scratch projects and stand-ins are those of tests/test_acceptance_languages_2308.py."""

import os
import shutil

import pytest

from test_acceptance_check import ENV
from test_acceptance_languages_2308 import (
    REAL_SUM,
    SUM_JS_RIGHT,
    Tools,
    declare,
    fix,
    node_project,
    real_go_repo,
    refused,
    run,
)

# A stand-in runner that reports the declared file twice: once passing, once with a failed test.
TWICE = r'''
import json, os, sys
args = sys.argv[1:]
out = [a.split("=", 1)[1] for a in args if a.startswith("--outputFile=")][0]
path = os.path.abspath(args[-1])
report = {"testResults": [
    {"name": path, "status": "passed", "assertionResults": [{"title": "a", "status": "passed"}]},
    {"name": path, "status": "failed", "assertionResults": [{"title": "b", "status": "failed"}]},
]}
with open(out, "w") as f:
    json.dump(report, f)
sys.exit(1)
'''


def test_a_failing_entry_for_the_declared_file_is_not_hidden_by_a_passing_one(tmp_path):
    repo, _ = node_project(tmp_path, "vitest", "src/sum.test.js", "./sum.js")
    fix(repo, "src/sum.js", SUM_JS_RIGHT)
    tools = Tools(tmp_path)
    tools.env["STANDIN_RUNNER"] = TWICE
    rc, out = run(repo, tools)
    refused(rc, out, "src/sum.test.js fails at head")
    assert "src/sum.test.js passes at head" not in out, out


REAL_SUBTEST_SKIP = (
    'package pkg\n\nimport "testing"\n\n'
    "func TestSum(t *testing.T) {\n"
    "\tif Sum(2, 2) != 4 {\n\t\tt.Fatal(\"sum\")\n\t}\n"
    "\tt.Run(\"later\", func(t *testing.T) {\n\t\tt.Skip(\"later\")\n\t})\n"
    "}\n"
)


def test_real_go_a_skipped_subtest_is_a_skipped_test(tmp_path):
    if shutil.which("go", path=ENV["PATH"]) is None:
        if os.environ.get("GITHUB_ACTIONS"):
            pytest.fail("GitHub Actions' runner has Go; this case needs it")
        pytest.skip("no Go toolchain on PATH")
    repo = real_go_repo(tmp_path)
    declare(repo, {"mod/pkg/sum_test.go": REAL_SUBTEST_SKIP}, "mod/pkg/sum_test.go")
    fix(repo, "mod/pkg/sum.go", REAL_SUM % ("+", 2))
    tools = Tools(tmp_path, go=True)
    tools.env["PATH"] = ENV["PATH"]
    rc, out = run(repo, tools, GOTOOLCHAIN="local")
    refused(rc, out, "mod/pkg/sum_test.go skips a test at head")
