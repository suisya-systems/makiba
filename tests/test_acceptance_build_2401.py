"""Acceptance test for Issue 2401: a test commit may change the build manifests and lock files its
test needs when it declares each with `Acceptance-Build: <path>`. The acceptance check's main mode
(CI's acceptance step) lets the declared change through rule 2, never runs it as a test, protects
it after the test commit as every path the test commit changed, and refuses a declaration that is
not valid, one with no Acceptance-Test beside it, and one on a later commit. Each case builds the
scratch repository of tests/test_acceptance_check.py (a Cargo package and lib.py on the base); the
declared test is a pytest test, and the manifest change adds no crate, so nothing is fetched."""

from test_acceptance_check import Repo, last

TOML_MORE = "\n[features]\nextra = []\n"
LOCK_MORE = "# one more line\n"


def repo_at(tmp_path):
    return Repo(tmp_path / "r")


def append(repo, rel, more):
    text = (repo.path / rel).read_text(encoding="utf-8")
    repo.write(rel, text + more)
    repo.g("add", "--", rel)


def commit(repo, trailers):
    repo.g("commit", "-q", "-m", f"test: declare\n\n{trailers}Co-Authored-By: t <t@t>")


def commit_with_manifests(repo, trailers, lock=True):
    """The test tests/test_answer.py with Cargo.toml (and Cargo.lock) changed, and `trailers`."""
    repo.add_test("tests/test_answer.py")
    repo.g("add", "tests/test_answer.py")
    append(repo, "Cargo.toml", TOML_MORE)
    if lock:
        append(repo, "Cargo.lock", LOCK_MORE)
    commit(repo, trailers)


DECLARED = (
    "Acceptance-Test: tests/test_answer.py\n"
    "Acceptance-Build: Cargo.toml\n"
    "Acceptance-Build: Cargo.lock\n"
)


def test_declared_manifests_pass(tmp_path):
    repo = repo_at(tmp_path)
    commit_with_manifests(repo, DECLARED)
    first = repo.rev("HEAD")
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out
    assert f"acceptance-check: test commit {first} declares as build: Cargo.toml Cargo.lock" in out, out
    assert "tests/test_answer.py fails at the test commit (expected)" in out, out
    assert "Cargo.toml is not a test target" not in out, out


def test_undeclared_manifests_fail(tmp_path):
    repo = repo_at(tmp_path)
    commit_with_manifests(repo, "Acceptance-Test: tests/test_answer.py\n")
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    for p in ("Cargo.toml", "Cargo.lock"):
        assert f"acceptance-check: test commit changes {p}, which is neither declared nor a test helper" in out, out


def test_a_declared_manifest_left_unchanged_fails(tmp_path):
    repo = repo_at(tmp_path)
    commit_with_manifests(repo, DECLARED, lock=False)
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: test commit declares Acceptance-Build Cargo.lock, which is not a build manifest" in out, out


def test_a_build_declaration_with_no_test_fails(tmp_path):
    repo = repo_at(tmp_path)
    append(repo, "Cargo.toml", TOML_MORE)
    commit(repo, "Acceptance-Build: Cargo.toml\n")
    first = repo.rev("HEAD")
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert f"commit {first} declares Acceptance-Build (Cargo.toml) and no Acceptance-Test" in out, out


def test_a_build_declaration_on_a_later_commit_fails(tmp_path):
    repo = repo_at(tmp_path)
    repo.declare("tests/test_answer.py")
    append(repo, "Cargo.toml", TOML_MORE)
    repo.g("commit", "-q", "-m", "build: more\n\nAcceptance-Build: Cargo.toml")
    later = repo.rev("HEAD")
    repo.fix()
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert f"acceptance-check: commit {later} declares Acceptance-Build but is not the first commit of the branch" in out, out


def test_a_declared_manifest_changed_after_the_test_commit_is_approvable(tmp_path):
    repo = repo_at(tmp_path)
    commit_with_manifests(repo, DECLARED)
    repo.fix()
    append(repo, "Cargo.toml", "# after\n")
    repo.g("commit", "-q", "-m", "more")
    rc, out = repo.check()
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out
    assert "acceptance-check: approvable changed Cargo.toml" in out.splitlines(), out
