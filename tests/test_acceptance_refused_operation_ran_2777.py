"""Issue 2777: only a test that ran and failed can have been refused something. A run that failed no
test is a failure of its own, whatever words it printed. Beside
tests/test_acceptance_refused_operation_2777.py, whose stand-ins it uses."""

import json
import shutil

import pytest

from test_acceptance_refused_operation_2777 import (
    EACH,
    GO,
    LISTER,
    OWN,
    OWN_REASON,
    PACKAGE,
    VITEST,
    WORDS,
    branch,
    check,
    failed_for,
    on_main,
    on_path,
    repo,  # noqa: F401 (a fixture)
)

GO_MOD = "module example.com/s\n\ngo 1.18\n"
# pytest collects nothing here (exit 5), and shows the warning.
COLLECTS_NOTHING = f'import warnings\n\nwarnings.warn("{WORDS}")\n'


def go(tmp_path, ended):
    """TestA prints the words and ends so; TestB never runs."""
    events = [{"Action": "output", "Test": "TestA", "Output": WORDS}, {"Action": ended, "Test": "TestA"}]
    return {
        **on_path(tmp_path, go=GO),
        "FAKE_LISTER": LISTER.replace('("pass", "fail")', '("pass", "fail", "skip")'),
        "FAKE_EVENTS": "".join(json.dumps(e) + "\n" for e in events),
    }


ENDED = pytest.mark.parametrize("ended, line", [("pass", OWN), ("skip", OWN), ("fail", EACH)])


@ENDED
@pytest.mark.parametrize("side", ["head", "test-commit"])
def test_a_go_test_that_did_not_run_beside_one_that_ended_so(repo, tmp_path, side, ended, line):  # noqa: F811
    on_main(repo, {"go.mod": GO_MOD})
    branch(repo, {"pkg/a_test.go": "package pkg\n"}, ["Acceptance-Test: pkg/a_test.go"])
    head = "HEAD" if side == "head" else "HEAD^"
    rc, out = check(repo, "--side", side, head=head, **go(tmp_path, ended))
    assert "TestB of pkg/a_test.go was not run by go test at" in out, out
    failed_for(rc, out, line)


@ENDED
def test_a_kept_go_test_that_did_not_run_beside_one_that_ended_so(repo, tmp_path, ended, line):  # noqa: F811
    on_main(repo, {"go.mod": GO_MOD, "pkg/k_test.go": "package pkg\n"})
    branch(
        repo,
        {"tests/test_a.py": OWN_REASON, "pkg/k_test.go": "package pkg // kept\n"},
        ["Acceptance-Test: tests/test_a.py", "Acceptance-Kept: pkg/k_test.go"],
    )
    rc, out = check(repo, "--side", "test-commit", head="HEAD^", **go(tmp_path, ended))
    assert "pkg/k_test.go is declared Acceptance-Kept but does not pass" in out, out
    assert "(notrun TestB)" in out, out
    failed_for(rc, out, line)


@pytest.mark.parametrize("said, line", [(WORDS, EACH), ("syntax error", OWN)])
def test_a_go_file_that_does_not_build_at_head(repo, tmp_path, said, line):  # noqa: F811
    """The lister cannot read the file, and says why."""
    on_main(repo, {"go.mod": GO_MOD})
    branch(repo, {"pkg/a_test.go": "package pkg\n"}, ["Acceptance-Test: pkg/a_test.go"])
    env = {**on_path(tmp_path, go=GO), "FAKE_LISTER": f"import sys\nsys.exit({said!r})\n"}
    rc, out = check(repo, "--side", "head", **env)
    assert "pkg/a_test.go fails at head" in out and "it does not build or load" in out, out
    failed_for(rc, out, line)


# `cargo fetch` prints FAKE_FETCH and succeeds; `cargo test` prints FAKE_CARGO and fails.
CARGO = """import os, sys
if sys.argv[1] == "fetch":
    print(os.environ["FAKE_FETCH"])
elif sys.argv[1] == "test":
    print(os.environ["FAKE_CARGO"])
    sys.exit(101)
"""


@pytest.mark.parametrize("fetched, said, line", [(WORDS, "not fixed", OWN), ("", WORDS, EACH)])
def test_what_a_fetch_printed_is_not_the_tests(repo, tmp_path, fetched, said, line):  # noqa: F811
    branch(repo, {"tests/b.rs": "#[test]\nfn b() {}\n"}, ["Acceptance-Test: tests/b.rs"])
    ran = f"running 1 test\n{said}\ntest result: FAILED. 0 passed; 1 failed; 0 ignored"
    env = {**on_path(tmp_path, cargo=CARGO), "FAKE_FETCH": fetched, "FAKE_CARGO": ran}
    rc, out = check(repo, "--side", "head", **env)
    assert "tests/b.rs fails at head" in out and f"  {said}" in out, out
    assert "\0" not in out, out
    failed_for(rc, out, line)


@pytest.mark.parametrize("said, line", [(WORDS.upper(), OWN), (WORDS, EACH), (WORDS.lower(), EACH)])
def test_the_forms_of_the_words_are_the_same_in_a_report(repo, tmp_path, said, line):  # noqa: F811
    """The two forms that the search of the output knows, and no other."""
    on_main(repo, {"package.json": PACKAGE, "node_modules/.bin/vitest": VITEST})
    branch(repo, {"src/a.test.js": "\n"}, ["Acceptance-Test: src/a.test.js"])
    report = json.dumps([{"status": "failed", "failureMessages": [f"Error: {said}"]}])
    rc, out = check(repo, "--side", "head", FAKE_REPORT=report, **on_path(tmp_path))
    assert "src/a.test.js fails at head" in out, out
    failed_for(rc, out, line)


# A runner that took a second file as well: FAKE_SIBLING is the error of its one test.
WITH_SIBLING = VITEST.replace(
    '"assertionResults": cases}]',
    '"assertionResults": cases}, {"name": "/s/src/a.test.js", "status": "failed", "assertionResults": '
    '[{"status": "failed", "failureMessages": [os.environ["FAKE_SIBLING"]]}]}]',
)


@pytest.mark.parametrize(
    "own, sibling, printed, line",
    [("not fixed", WORDS, WORDS, OWN), ("not fixed", "", WORDS, OWN), (WORDS, "", "", EACH)],
)
def test_what_a_sibling_file_printed_is_not_the_tests(repo, tmp_path, own, sibling, printed, line):  # noqa: F811
    """No line of the output says which file printed it, so the declared file's report alone counts."""
    assert WITH_SIBLING != VITEST
    on_main(repo, {"package.json": PACKAGE, "node_modules/.bin/vitest": WITH_SIBLING})
    branch(repo, {"src/a.test.js": "\n"}, ["Acceptance-Test: src/a.test.js"])
    report = json.dumps([{"status": "failed", "failureMessages": [f"Error: {own}"]}])
    env = {"FAKE_REPORT": report, "FAKE_SIBLING": sibling, "FAKE_SAYS": f"{printed}\n"}
    rc, out = check(repo, "--side", "head", **env, **on_path(tmp_path))
    assert "src/a.test.js fails at head" in out, out
    failed_for(rc, out, line)


def test_what_a_file_that_ran_alone_printed_is_the_tests(repo, tmp_path):  # noqa: F811
    on_main(repo, {"package.json": PACKAGE, "node_modules/.bin/vitest": VITEST})
    branch(repo, {"src/a.test.js": "\n"}, ["Acceptance-Test: src/a.test.js"])
    report = json.dumps([{"status": "failed", "failureMessages": ["Error: no port"]}])
    failed_for(*check(repo, "--side", "head", FAKE_REPORT=report, FAKE_SAYS=f"{WORDS}\n", **on_path(tmp_path)), EACH)


@pytest.mark.parametrize("tool, said, line", [(WORDS, "not fixed", OWN), ("", WORDS, EACH)])
def test_what_go_itself_printed_is_not_the_tests(repo, tmp_path, tool, said, line):  # noqa: F811
    """What the test prints is in the events; the rest is go's own, such as a cache it cannot write."""
    on_main(repo, {"go.mod": GO_MOD})
    branch(repo, {"pkg/a_test.go": "package pkg\n"}, ["Acceptance-Test: pkg/a_test.go"])
    events = [{"Action": "output", "Test": "TestA", "Output": said}]
    events += [{"Action": "fail", "Test": "TestA"}, {"Action": "pass", "Test": "TestB"}]
    env = {
        **on_path(tmp_path, go=GO.replace("else:\n", "else:\n    sys.stderr.write(os.environ['FAKE_GO'])\n")),
        "FAKE_GO": f"go: writing stat cache: {tool}\n",
        "FAKE_LISTER": LISTER,
        "FAKE_EVENTS": "".join(json.dumps(e) + "\n" for e in events),
    }
    rc, out = check(repo, "--side", "head", **env)
    assert "pkg/a_test.go fails at head" in out and "go: writing stat cache" in out, out
    failed_for(rc, out, line)


@pytest.mark.parametrize(
    "ran, line",
    [
        (f"warning: {WORDS}\nrunning 1 test\nnot fixed\ntest result: FAILED. 0 passed; 1 failed; 0 ignored", OWN),
        (f"warning: x\nrunning 1 test\n{WORDS}\ntest result: FAILED. 0 passed; 1 failed; 0 ignored", EACH),
        (f"{WORDS}\nerror: could not compile `x` (test \"b\")", EACH),
    ],
)
def test_what_cargo_printed_before_the_tests_ran_is_not_the_tests(repo, tmp_path, ran, line):  # noqa: F811
    """A target that does not build has nothing but that output."""
    branch(repo, {"tests/b.rs": "#[test]\nfn b() {}\n"}, ["Acceptance-Test: tests/b.rs"])
    env = {**on_path(tmp_path, cargo=CARGO), "FAKE_FETCH": "", "FAKE_CARGO": ran}
    rc, out = check(repo, "--side", "head", **env)
    assert "tests/b.rs fails at head" in out and WORDS in out, out
    failed_for(rc, out, line)


# A sed that notes in FAKE_CUTS each call that cuts Cargo's own output off.
SED = f"""import os, sys
if any(a.startswith("/^running ") for a in sys.argv[1:]):
    with open(os.environ["FAKE_CUTS"], "a") as f:
        f.write("cut\\n")
os.execv({shutil.which("sed")!r}, sys.argv)
"""


def test_cargos_output_is_cut_only_to_judge_a_failure(repo, tmp_path):  # noqa: F811
    """A run that ends as it should has no use for it, so a cut that failed there would go unread
    (tests/test_acceptance_tool_status_2549.py)."""
    branch(repo, {"tests/b.rs": "#[test]\nfn b() {}\n"}, ["Acceptance-Test: tests/b.rs"])
    cuts = tmp_path / "cuts"
    ran = f"running 1 test\n{WORDS}\ntest result: FAILED. 0 passed; 1 failed; 0 ignored"
    env = {**on_path(tmp_path, cargo=CARGO, sed=SED), "FAKE_FETCH": "", "FAKE_CARGO": ran, "FAKE_CUTS": str(cuts)}
    rc, out = check(repo, "--side", "test-commit", head="HEAD^", **env)
    assert (rc, "tests/b.rs fails at the test commit (expected)" in out) == (0, True), out
    assert not cuts.exists(), out
    rc, out = check(repo, "--side", "head", **env)
    failed_for(rc, out, EACH)
    assert cuts.read_text(encoding="utf-8") == "cut\n", out


def test_a_pytest_file_that_collects_nothing_at_head(repo):  # noqa: F811
    branch(repo, {"tests/test_a.py": COLLECTS_NOTHING}, ["Acceptance-Test: tests/test_a.py"])
    rc, out = check(repo, "--side", "head")
    assert "tests/test_a.py fails at head" in out and WORDS in out, out
    failed_for(rc, out, OWN)


def test_a_kept_pytest_file_that_collects_nothing(repo):  # noqa: F811
    on_main(repo, {"tests/test_k.py": "def test_k():\n    pass\n"})
    branch(
        repo,
        {"tests/test_a.py": OWN_REASON, "tests/test_k.py": COLLECTS_NOTHING},
        ["Acceptance-Test: tests/test_a.py", "Acceptance-Kept: tests/test_k.py"],
    )
    rc, out = check(repo, "--side", "test-commit", head="HEAD^")
    assert "tests/test_k.py is declared Acceptance-Kept but fails" in out and WORDS in out, out
    failed_for(rc, out, OWN)
