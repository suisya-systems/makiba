"""Issue 1794, diff review round 2: a kept Cargo target passes at the test commit only when at
least one of its tests passed there. Cargo's `running N tests` counts ignored tests too, so a kept
target whose every test is ignored ran no check and is refused at the test commit."""

import pytest

from test_acceptance_check import RS_BODY, Repo, last
from test_acceptance_kept_1794 import make_test_commit

IGNORED = "#[test]\n#[ignore]\nfn old() {\n    assert!(makiba::answer() >= 1);\n}\n"


@pytest.fixture
def repo(tmp_path):
    r = Repo(tmp_path / "r")
    r.main_commit("tests/old.rs", IGNORED)
    r.g("merge", "-q", "--ff-only", "main")
    return r


def test_a_kept_target_whose_every_test_is_ignored_is_refused_at_the_test_commit(repo):
    repo.write("tests/new.rs", RS_BODY)
    repo.g("add", "tests/new.rs")
    kept = IGNORED + "\n#[test]\n#[ignore]\nfn old_too() {\n    assert!(makiba::answer() < 10);\n}\n"
    make_test_commit(repo, {"tests/old.rs": kept}, ["tests/new.rs"], ["tests/old.rs"])
    first = repo.rev("HEAD")
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert (
        f"acceptance-check: tests/old.rs is declared Acceptance-Kept but fails at the test commit {first}"
        in out
    ), out
    assert "acceptance-check: not approvable" in out.splitlines(), out
