"""The acceptance checker runs with the bash 3.2 and the tools macOS ships (Issue 2549).

As far as Linux can see it:

- the script's text: shellcheck reads it as POSIX sh and names each construct beyond that; only the
  ones bash 3.2 has are accepted. What shellcheck does not name, and what 3.2 parses or runs
  otherwise (an empty array under `set -u`, a `case` inside `$( )`, a tool's option), has a rule of
  its own here, and each rule is shown to catch the line it is for;
- stand-ins for the tools, which refuse what the macOS ones do not have: the verdict and the lines
  are the same with them;
- a tool that fails, or stops after its first line: a branch that is refused stays refused;
- a declared or kept test that reads its standard input does not hide the tests after it.

That macOS's tools lack these options rests on their manual pages, not on a run. On macOS itself the
last test runs the checker with /bin/bash and says its version."""

import json
import os
import platform
import re
import shutil
import subprocess
import warnings

import pytest

from test_acceptance_check import ENV, SCRIPT, Repo, last

MAC = platform.system() == "Darwin"
on_linux = pytest.mark.skipif(MAC, reason="Linux stands in for macOS here; macOS runs the real thing")

# ---- the script's text -------------------------------------------------------------------------

# What shellcheck 0.9 says of sh about a construct bash 3.2 has. Any other SC3xxx is refused.
IN_BASH_32 = [
    r"process substitution is undefined",
    r"\$'\.\.' is undefined",
    r"here-strings are undefined",
    r"\+= is undefined",
    r"arrays are undefined",
    r"array references are undefined",
    r"string replacement is undefined",
    r"set option pipefail is undefined",
    r"'local' is undefined",
    r"'compgen' is undefined",
    r"read -[adr] is undefined",
]
# Lines of the script that are another language's, or a tool's program.
HEREDOC = re.compile(r"<<'(\w+)'")
OPEN_PROGRAM = re.compile(r"\$\(python3 -I -c '$")

# What shellcheck does not name.
WORDS = {
    "an append of both outputs": r"&>>",
    "a case that falls through": r";;?&(?!&)",
    "a transformed expansion": r"\$\{[^}]*@[A-Za-z]\}",
    "printf's time": r"printf [^|;]*%\(",
    "a declaration's attribute": r"\b(?:local|declare|typeset|readonly) +-",
    "a test of a reference": r"\[ -[Rv] ",
    "all elements in one word": r"\[\*\]\}",
}
# A comment that turns shellcheck off, or tells it another shell.
DIRECTIVE = re.compile(r"# *shellcheck +\w+=")
# Without associative arrays bash reads such a subscript as arithmetic, a path's name included.
SUBSCRIPT = re.compile(r"\w\[(?![0-9]+\]|[@*]\])[^\]]*\](?:=|\+|\})")
GUARDED = re.compile(r'\$\{(\w+)\[@\]\+"\$\{\1\[@\]\}"\}|\$\{#\w+\[@\]\}')

# A tool in command position, and the forms of its call that both sets of tools have.
AT = r"(?:^|[|;(!{]|&&|\bthen\b|\bdo\b|\bif\b|\belif\b|\belse\b) *(?:\w+=\S* +)*"
TOOLS = {
    "mktemp": r'(?:-d )?"[^"]*X{6,}"',
    "sort": r"(?:-(?:u|z|zu)\b)?(?! *-)",
    "sed": r"(?:-n |-e )?'",
    "grep": r"(?:-q|-qF|-qE)? ?['\"]",
    "find": r"\"\$\w+\"(?: -(?:type f|print0|mindepth 1|maxdepth 1))+(?: *[|)]|$)",
    "head": r"-[0-9]+\b|\) side=",  # the second is --side's own word in a case
    "tail": r"-[0-9]+\b",
    "wc": r"-[lw]\b",
    "cut": r"-d' ' -f1\b",
    "tr": r"(?:-d )?'",
    "readlink": r"\"",
    "cmp": r"-s - ",
    "awk": r"(?:-v |')",
}
ABSENT = ("uniq", "stat", "date", "realpath", "tac", "xargs", "timeout", "seq", "paste", "install")
SED_GNU = re.compile(r"\bsed (?:(?! \| ).)*\\[|+?swb]")
QUOTED = re.compile(r"'[^']*'")


def shell_lines(text):
    """(number, line) of the shell itself: no comment line, no heredoc, no Python program."""
    end = None
    for n, line in enumerate(text.splitlines(), 1):
        if end is not None:
            if line == end or (end == "'" and line.startswith("'")):
                end = None
            continue
        if line.lstrip().startswith("#"):
            continue
        yield n, line
        if m := HEREDOC.search(line):
            end = m[1]
        elif OPEN_PROGRAM.search(line):
            end = "'"


def substitution_findings(line):
    """bash 3.2 finds the end of `$( )` by counting parentheses, so the `)` of a case pattern ends
    it. A substitution closes on its line (but for a Python program) and holds no case."""
    found = []
    for m in re.finditer(r"[$<]\(", line):
        depth, end = 1, m.end()
        while depth and end < len(line):
            depth += {"(": 1, ")": -1}.get(line[end], 0)
            end += 1
        if re.search(r"(?:^|[;|&({]) *case ", line[m.end():end]):
            found.append("a case inside a substitution")
        elif depth and not OPEN_PROGRAM.search(line):
            found.append("a substitution that does not close on its line")
    return found


def findings(text):
    found = [
        (n, "a directive to shellcheck")
        for n, line in enumerate(text.splitlines(), 1)
        if DIRECTIVE.search(line)
    ]
    for n, line in shell_lines(text):
        if 'echo "usage: ' in line:
            continue
        found += [(n, name) for name, rule in WORDS.items() if re.search(rule, line)]
        if SUBSCRIPT.search(QUOTED.sub("", line)):
            found.append((n, "a subscript that is no number"))
        if "[@]" in GUARDED.sub("", line):
            found.append((n, "an array that may be empty, expanded without its guard"))
        found += [(n, why) for why in substitution_findings(line)]
        for tool, form in TOOLS.items():
            for m in re.finditer(AT + tool + r"\b(?!=)", line):
                if not re.match(" *(?:" + form + ")", line[m.end():]):
                    found.append((n, f"{tool} in a form not known to both"))
                if tool == "sort" and not line[: m.end()].endswith("LC_ALL=C sort"):
                    found.append((n, "sort in the caller's order"))
        found += [(n, tool) for tool in ABSENT if re.search(AT + tool + r" ", line)]
        if SED_GNU.search(line):
            found.append((n, "a sed expression only GNU sed has"))
    return found


def beyond_bash_32(path):
    r = subprocess.run(
        ["shellcheck", "--shell=sh", "-f", "json", "--", str(path)], capture_output=True, text=True
    )
    says = json.loads(r.stdout)
    return [
        (c["line"], c["message"])
        for c in says
        if (c["code"] < 2000 and c["level"] == "error")
        or c["code"] == 2127
        or (3000 <= c["code"] < 4000 and not any(re.search(ok, c["message"]) for ok in IN_BASH_32))
    ]


@on_linux
def test_the_checker_holds_only_what_bash_32_has():
    assert beyond_bash_32(SCRIPT) == []


@on_linux
def test_the_checker_holds_nothing_bash_32_or_the_macos_tools_take_otherwise():
    assert findings(SCRIPT.read_text(encoding="utf-8")) == []


@on_linux
@pytest.mark.parametrize(
    "line",
    [
        "mapfile -t a",
        "readarray a",
        "declare -A m=()",
        'echo "${x^^}"',
        'echo "${!m[@]}"',
        'echo "${x: -1}"',
        "read -N 1 x",
        "printf -v x a",
        "a |& b",
        "a &> b",
        "case x in a) b ;& c) d ;; esac",
        "coproc cat",
        "wait -n",
        "echo $BASHPID",
        "[ -v x ]",
        "shopt -s lastpipe",
    ],
)
def test_a_construct_newer_than_bash_32_is_found(tmp_path, line):
    script = tmp_path / "x.sh"
    script.write_text("f() {\n%s\n}\n" % line, encoding="utf-8")
    assert beyond_bash_32(script) != []


@pytest.mark.parametrize(
    "line",
    [
        "local -A conf=() own=()",
        "local -n r=x",
        "a &>> b",
        "case x in a) b ;;& c) d ;; esac",
        'echo "${x@Q}"',
        "printf '%(%s)T'",
        "in_test_commit[$f]=1",
        '[ -n "${conf[$f]+x}" ]',
        "# shellcheck disable=SC3044",
        "# shellcheck shell=bash",
        'for f in "${helpers_changed[@]}"; do',
        'echo "left to CI: ${unclassified[*]}"',
        "found=$(cd x && find . | while read -r f; do",
        "x=$(case $y in a) echo b ;; esac)",
        "x=$(cd z; case $y in a) echo b ;; esac)",
        "done < <(cd z && case $y in a) echo b ;; esac)",
        "list=$(mktemp)",
        "work=$(mktemp -d)",
        "a | sort -z",
        "a | LC_ALL=C sort -V",
        "a | uniq -zc",
        r"a | sed -e 's#\(^\|/\)\./#\1#'",
        "a | sed -r 's/x/y/'",
        "sed -i 's/x/y/' f",
        "a | grep -P 'x'",
        "n=$(readlink -f x)",
        'find "$p" -type f -printf x',
        "n=$(stat -c %s x)",
        "n=$(date -d x)",
        "a | head -n -1",
    ],
)
def test_a_line_macos_takes_otherwise_is_found(line):
    assert findings(line + "\n") != []


# ---- the tools ---------------------------------------------------------------------------------

REFUSES = {
    "uniq": 'case " $* " in *" -z"* | *" -c"*z* | *" -zc"*) echo "uniq: illegal option -- z" >&2; exit 1 ;; esac',
    "sed": r'case "$*" in *"\\|"*) echo "sed: no alternation in a basic expression" >&2; exit 1 ;; esac',
    "mktemp": 'case "$*" in *XXXXXX*) ;; *) echo "mktemp: not the folder of TMPDIR" >&2; exit 1 ;; esac',
    "sort": '[ "${LC_ALL:-}" = C ] || { echo "sort: another order" >&2; exit 1; }',
}


def stand_ins(folder, bodies):
    """A PATH whose first folder holds, for each tool, `body` before the real tool's own run."""
    folder.mkdir()
    for tool, body in bodies.items():
        f = folder / tool
        f.write_text(f'#!/bin/sh\n{body}\nexec {shutil.which(tool)} "$@"\n', encoding="utf-8")
        f.chmod(0o755)
    return {**ENV, "PATH": f"{folder}{os.pathsep}{ENV['PATH']}"}


def run(repo, *args, env=ENV, bash="bash", script=SCRIPT):
    r = subprocess.run(
        [bash, str(script), *args], cwd=repo.path, env=env, capture_output=True, text=True
    )
    return r.returncode, r.stdout, r.stderr


def commit(repo, files, msg="more"):
    for rel, text in files.items():
        repo.write(rel, text)
        repo.g("add", "--", rel)
    repo.g("commit", "-q", "-m", msg)


@pytest.fixture
def repo(tmp_path):
    return Repo(tmp_path / "r")


def octopus(repo, own=None):
    """Merge two branches of the base into the branch in one commit, with `own` written into it."""
    for side in ("one", "two"):
        repo.g("checkout", "-q", "-b", side, "main")
        commit(repo, {f"docs/{side}.md": side})
    repo.g("checkout", "-q", "main")
    repo.g("merge", "-q", "--no-ff", "-m", "both", "one", "two")
    repo.base = repo.rev("HEAD")
    repo.g("checkout", "-q", "feat/x")
    repo.g("merge", "-q", "--no-commit", "--no-ff", "one", "two")
    for rel, text in (own or {}).items():
        repo.write(rel, text)
        repo.g("add", "--", rel)
    repo.g("commit", "-q", "-m", "octopus")


@on_linux
def test_the_macos_tools_give_the_same_verdict_and_lines(repo, tmp_path):
    """A dotted declaration, a declared folder, a changed helper and an octopus merge."""
    for rel in ("tests/test_new.py", "tests/unit/test_b.py", "tests/unit/test_a.py"):
        repo.add_test(rel)
        repo.g("add", rel)
    repo.test_commit("./tests/./test_new.py", "tests//unit/")
    repo.fix()
    commit(repo, {"tests/common/h.py": "x = 1\n"})
    octopus(repo)
    args = (repo.base, repo.rev("HEAD"))
    env = stand_ins(tmp_path / "mac", REFUSES)
    rc, out, err = run(repo, *args)
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out + err
    assert "declares: tests/test_new.py tests/unit/" in out
    assert run(repo, *args, env=env) == (rc, out, err)


@on_linux
def test_the_macos_tools_name_an_octopus_merges_own_change(repo, tmp_path):
    repo.declare("tests/test_new.py")
    repo.fix()
    octopus(repo, {".github/workflows/ci.yml": "name: other\n", "tests/test_new.py": "def test_x(): pass\n"})
    args = ("--after-test-commit", repo.base, repo.rev("HEAD"))
    env = stand_ins(tmp_path / "mac", REFUSES)
    want = (1, "approvable tests/test_new.py\nnot-approvable .github/workflows/ci.yml\n", "")
    assert run(repo, *args) == want
    assert run(repo, *args, env=env) == want


# ---- a tool that fails -------------------------------------------------------------------------

USED = ("sed", "sort", "find", "mktemp", "head", "tail", "tr", "wc", "grep", "cut", "awk", "readlink")
BROKEN = {
    "nothing": "exit 1",
    "first line": 'exec 3>&1; { %s "$@" | %s -n 1 >&3; }; exit 1',
}


def broken(folder, tool, how):
    body = BROKEN[how]
    if "%s" in body:
        body %= (shutil.which(tool), shutil.which("head"))
    return stand_ins(folder, {tool: body})


def refused_folder(repo):
    """A declared folder, one test of which still fails at the head."""
    repo.add_test("tests/unit/test_a.py")
    repo.write("tests/unit/test_b.py", "def test_b():\n    assert False\n")
    repo.g("add", "tests/unit")
    repo.test_commit("tests/unit")
    repo.fix()


def refused_later(repo):
    """The workflow changed and a second declaration after the test commit."""
    repo.declare("tests/test_new.py")
    repo.fix()
    commit(repo, {".github/workflows/ci.yml": "name: other\n"})
    repo.add_test("tests/test_more.py")
    repo.g("add", "tests/test_more.py")
    repo.test_commit("tests/test_more.py")


@on_linux
@pytest.mark.parametrize("how", BROKEN)
@pytest.mark.parametrize("tool", USED)
@pytest.mark.parametrize("branch", [refused_folder, refused_later])
def test_a_tool_that_fails_lets_nothing_through(repo, tmp_path, branch, tool, how):
    branch(repo)
    args = (repo.base, repo.rev("HEAD"))
    env = broken(tmp_path / "broken", tool, how)
    rc, out, err = run(repo, *args, env=env)
    assert rc != 0 and last(out) not in ("ACCEPTANCE: pass", "ACCEPTANCE: none"), out + err


@on_linux
@pytest.mark.parametrize("how", BROKEN)
@pytest.mark.parametrize("tool", USED)
def test_a_tool_that_fails_does_not_clear_a_test_commit(repo, tmp_path, tool, how):
    """The two modes the merge gate and the push run: exit 0 would mean nothing is refused."""
    repo.add_test("tests/test_new.py")
    repo.write("lib.py", "def answer():\n    return 3\n")
    repo.g("add", "tests/test_new.py", "lib.py")
    repo.test_commit("tests/test_new.py")
    sha = repo.rev("HEAD")
    commit(repo, {".github/workflows/ci.yml": "name: other\n"})
    env = broken(tmp_path / "broken", tool, how)
    rc, out, err = run(repo, "--test-commit", sha, env=env)
    assert rc != 0, out + err
    rc, out, err = run(repo, "--after-test-commit", repo.base, repo.rev("HEAD"), env=env)
    assert rc != 0, out + err


# ---- a test that reads its input ---------------------------------------------------------------

READS_INPUT = """#[test]
fn answer_is_two() {
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).unwrap();
    assert_eq!(makiba::answer(), 2);
}
"""
ALWAYS = "#[test]\nfn always() {}\n"
# A python3 whose pytest reads all of its standard input first (pytest itself hides it from a test).
DRAINS = {"python3": 'case " $* " in *" -m pytest "*) cat >/dev/null ;; esac'}


def two_declared(repo):
    """Two declared Python tests; the second passes at the test commit already."""
    repo.add_test("tests/test_a.py")
    repo.write("tests/test_b.py", "def test_b():\n    pass\n")
    repo.g("add", "tests")
    repo.test_commit("tests/test_a.py", "tests/test_b.py")
    repo.fix()


def test_a_cargo_test_that_reads_its_input_does_not_hide_the_next(repo):
    repo.write("tests/a.rs", READS_INPUT)
    repo.write("tests/b.rs", ALWAYS)
    repo.g("add", "tests")
    repo.test_commit("tests/a.rs", "tests/b.rs")
    repo.fix()
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"))
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out + err
    assert "tests/b.rs passes at the test commit" in out


def test_a_kept_cargo_test_that_reads_its_input_does_not_hide_the_next(repo):
    """The second kept test fails at the test commit, so it must be refused."""
    repo.g("checkout", "-q", "main")
    for rel in ("tests/k1.rs", "tests/k2.rs"):
        repo.main_commit(rel, ALWAYS)
    repo.g("checkout", "-q", "-B", "feat/x", "main")
    repo.write("tests/k1.rs", READS_INPUT.replace("makiba::answer(), 2", "1, 1"))
    repo.write("tests/k2.rs", ALWAYS.replace("{}", "{ assert_eq!(makiba::answer(), 2); }"))
    repo.add_test("tests/test_new.py")
    repo.g("add", "tests")
    repo.g(
        "commit", "-q", "-m",
        "test: declare\n\nAcceptance-Test: tests/test_new.py\n"
        "Acceptance-Kept: tests/k1.rs\nAcceptance-Kept: tests/k2.rs",
    )
    repo.fix()
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"))
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out + err
    assert "tests/k2.rs is declared Acceptance-Kept but fails" in out


def test_a_pytest_that_reads_its_input_does_not_hide_the_next(repo, tmp_path):
    two_declared(repo)
    env = stand_ins(tmp_path / "drains", DRAINS)
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"), env=env)
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out + err
    assert "tests/test_b.py passes at the test commit" in out


def test_a_list_cut_short_during_the_run_is_refused(repo, tmp_path):
    """The second holder: a copy of the checker that gives its runners its own input still refuses,
    since the tests it judged are not the ones declared."""
    two_declared(repo)
    text = SCRIPT.read_text(encoding="utf-8")
    assert text.count(" </dev/null") > 5
    copy = tmp_path / "checker.sh"
    copy.write_text(text.replace(" </dev/null", ""), encoding="utf-8")
    env = stand_ins(tmp_path / "drains", DRAINS)
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"), env=env, script=copy)
    assert "tests/test_b.py passes" not in out, "the copy judged the second test after all"
    assert (rc, last(out)) == (1, "ACCEPTANCE: fail"), out + err
    assert "not every declared or kept test was judged" in out


@pytest.mark.parametrize(
    "runner",
    ["cargo test --locked", "python3 -m pytest", "go build", "go test -json", "npm ci)", '"$bin" '],
)
def test_every_runner_gets_an_empty_input(runner):
    text = SCRIPT.read_text(encoding="utf-8")
    calls = [line for _, line in shell_lines(text) if runner in line]
    assert calls and all("</dev/null" in line for line in calls), calls


# ---- macOS itself ------------------------------------------------------------------------------


@pytest.mark.skipif(not MAC, reason="the bash of macOS is only there")
def test_the_checker_runs_with_the_bash_of_macos(repo):
    said = subprocess.run(["/bin/bash", "--version"], capture_output=True, text=True).stdout
    # pytest prints a warning also of a test that passed: the job's log names the version.
    warnings.warn(f"the acceptance checker ran with /bin/bash: {said.splitlines()[0]}", stacklevel=1)
    if os.environ.get("GITHUB_ACTIONS"):
        # Every other test of the checker runs the `bash` on PATH: in the CI job the same one.
        assert shutil.which("bash") == "/bin/bash"
    repo.declare("tests/test_new.py")
    repo.fix()
    octopus(repo)
    rc, out, err = run(repo, repo.base, repo.rev("HEAD"), bash="/bin/bash")
    assert (rc, last(out)) == (0, "ACCEPTANCE: pass"), out + err
