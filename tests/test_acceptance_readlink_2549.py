"""A link is followed by its exact bytes also where readlink forces no second newline (Issue 2549).

GNU's readlink ends its output with a newline of its own, always. On macOS the checker followed a
link to `hop\\n` as a link to `hop` and ran a test outside the tree (the macOS job's first run of
test_acceptance_check_link_newline.py). The stand-in here prints as that failure says: no newline
of its own after a target that ends in one. With it, `hop` and `hop\\n` print the same."""

import os

import pytest

from test_acceptance_bash32_2549 import on_linux, run, stand_ins
from test_acceptance_check import TEST_BODY, Repo, last
from test_acceptance_check_link_newline import declare_link_through_newline

OUTSIDE = "declared path tests/test_a.py leads outside the tree"
READLINK = """exec python3 -I -c '
import os, sys
to = os.readlink(os.fsencode(sys.argv[1]))
sys.stdout.buffer.write(to if to.endswith(b"\\n") else to + b"\\n")
' "$@\""""


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


@pytest.fixture
def env(tmp_path):
    return stand_ins(tmp_path / "mac", {"readlink": READLINK})


def refused(repo, env, mark):
    rc, out, err = run(repo, "--scope", repo.base, repo.rev("HEAD"), env=env)
    assert (rc, out.splitlines()) == (0, [f"full: {OUTSIDE}"]), out + err
    repo.fix()
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"), env=env)
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out + err
    assert f"acceptance-check: {OUTSIDE}" in out.splitlines(), out + err
    assert not mark.exists(), out


@on_linux
def test_a_target_ending_in_a_newline_is_not_followed_without_it(repo, tmp_path, env):
    refused(repo, env, declare_link_through_newline(repo, tmp_path))


@on_linux
def test_a_target_that_could_be_either_name_is_refused(repo, tmp_path, env):
    """Beside `hop\\n`, which leads outside, lies a harmless `hop`: what readlink prints names both."""
    repo.write("tests/common/hop", TEST_BODY)
    repo.g("add", "tests/common/hop")
    refused(repo, env, declare_link_through_newline(repo, tmp_path))


@pytest.mark.parametrize("name", ["hop", "hop\n"])
@pytest.mark.parametrize("own", [True, False], ids=["the system's readlink", "the stand-in"])
def test_a_link_inside_the_tree_is_followed(repo, env, name, own):
    """`tests/test_a.py` -> `common/<name>` -> a test of the tree, by a relative link each."""
    repo.write("tests/common/real.py", TEST_BODY)
    os.symlink("real.py", repo.path / "tests" / "common" / name)
    os.symlink(f"common/{name}", repo.path / "tests" / "test_a.py")
    repo.g("add", "tests")
    repo.test_commit("tests/test_a.py")
    repo.fix()
    how = {} if own else {"env": env}
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"), **how)
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out + err
