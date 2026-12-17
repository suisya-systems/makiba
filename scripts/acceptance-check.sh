#!/usr/bin/env bash
# acceptance-check: says whether the tests a branch declares failed at its test commit and pass at
# head. Carried from paddock (scripts/acceptance-check.sh); declared tests run with pytest.
# Run from the repository root on full history:
#   bash scripts/acceptance-check.sh BASE_SHA HEAD_SHA
# The branch's own commits are HEAD's first-parent line not reachable from BASE; the oldest of
# them (whose parent is then in BASE) may declare tests with "Acceptance-Test: <path>" trailers.
# The base may be merged in after it (no force push). When it declares:
#   - it is the only commit that declares, and it changes only declared paths and test helpers
#     (files under tests/common/ or tests/fixtures/ that are not test targets and have no
#     language-native test name such as a.test.ts or a_test.go: helpers by place, Issues 372 and
#     2273; any other file under tests/, a test of another language included, is refused unless
#     declared);
#   - every declared path is a test target or a declared test file (a file under tests/ that is
#     not a target: protected, not run); at least one is a test target; every target fails at that commit and passes at HEAD. A Cargo
#     target is tests/<name>.rs or tests/<name>/ holding main.rs (or that main.rs), run as
#     `cargo test --locked --test <name>`; a Python test is tests/**/test_*.py (a directory: every
#     test_*.py under it), run as `python3 -m pytest <path>`. A declared path with a `..` segment,
#     or one that leads outside the tree through a symbolic link (at the test commit or at HEAD; at
#     HEAD also a Python test that is no longer a file), fails, not approvably, and is not run
#     (Issue 995). See docs/acceptance-check.md;
#   - it may also declare "Acceptance-Kept: <path>" (Issue 1794): an approved edit of an existing
#     test (a target file its parent holds) that must pass at that commit and at HEAD; it counts as
#     declared for rules 2 and 4 but never as the target that must fail, so a commit that declares
#     only kept tests fails;
#   - the test commit is not a merge, and the branch's own commits after it leave the declared
#     paths, every path the test commit changed, the test infrastructure by file name wherever it
#     is (gate.rs INFRA_NAMES, INFRA_PREFIXES; Issue 576), every file under tests/ that is not a
#     test target and not a test helper, .github/ and this script unchanged. A test helper the test commit left alone may change, be
#     added or be deleted; each is named before the last line, and the person accepts it at the
#     merge (Issue 514). A base merge counts only for its own resolution: what differs from the
#     clean merge of its parents, or a conflict not resolved as the branch's own version.
# The two worktrees are made under the repository's git folder (<git common dir>/acceptance-check/),
# not under the system's temporary folder, and removed at exit (Issue 558). It fails at once when
# that git folder is in a temporary folder while the checkout is not, or when a folder above the
# work folder, other than CARGO_HOME, holds a Cargo config. A declared Python test runs with no
# conftest.py and no pytest config from above its worktree (--confcutdir; -c, --rootdir).
# Last line: ACCEPTANCE: pass | none | fail. Exit 0 pass or none (nothing declared), 1 fail, 2 usage.
# On a fail, each failure is printed once more in canonical form before the last line (Issue 589,
# docs/design/acceptance-approval.md 4.1): "acceptance-check: approvable changed <path>",
# "acceptance-check: approvable ignored <path> <n>", and "acceptance-check: not approvable" once
# when any other failure was found.
#   bash scripts/acceptance-check.sh --approvals DIR BASE_SHA HEAD_SHA
# judges as above and, when it would fail with only approvable failures, passes on a file of DIR
# that holds the owner's approval of exactly that repository ($GITHUB_REPOSITORY), pull request
# ($GITHUB_REF refs/pull/<n>/merge), head and failure set, signed by a key of the base's
# .github/acceptance-approvers (4.3). See docs/acceptance-check.md.
#   bash scripts/acceptance-check.sh --test-commit SHA
# prints only the paths the test commit SHA may not change (rule 2), one per line, sorted: exit 0
# none, 1 some, 2 usage. The merge gate in makibad runs this mode, so both judge by one rule.
#   bash scripts/acceptance-check.sh --scope BASE HEAD
# says whether HEAD is its test commit alone (docs/design/test-commit-scoped-ci.md, 3.1): it prints
# "test-commit <sha>" and one line per declared test ("rs <cargo target name>" or "py <path>") when
# HEAD's own commits are HEAD alone, not a merge, declaring, changing nothing rule 2 refuses, and
# its declared paths are test targets and helpers with at least one target (rule 3's
# classification, at HEAD); otherwise "full: <reason>". Exit 0 either way, 2 on usage or git error.
# It runs no test. CI runs the base's copy to decide whether a head runs only its declared tests.
#   bash scripts/acceptance-check.sh --after-test-commit BASE HEAD
# prints rule 4's failures for HEAD's own commits after their test commit, as the main mode judges
# them, one line per path, sorted: "not-approvable <path>" or "approvable <path>" (a test helper is
# not a failure and is not printed). Exit 0 none (also when nothing is declared), 1 some, 2 on
# usage or git error. It runs no test. makibad's push runs it before CI (Issues 1436, 1443).
#   bash scripts/acceptance-check.sh --side test-commit|head BASE_SHA HEAD_SHA
# judges as the main mode with only one side of rule 3 run (Issue 2001): "test-commit", every
# Acceptance-Test target fails at the test commit and every Acceptance-Kept target passes there
# (nothing is built at HEAD); "head", every declared and kept target passes at HEAD (nothing is
# built at the test commit, which is only read for rule 3's classification). A failure that is the
# environment's, not the test's (a Cargo run that exited non-zero with no "running N tests" line and
# no "error: could not compile", a pytest run that exited 3 or 4, a work folder, worktree or pytest
# question that fails) is printed as the main mode prints it and makes the last line
# "ACCEPTANCE: unjudged", exit 3, unless another failure was found. So does a declared or kept path
# in a place this checker cannot classify (Issue 2272): not a Cargo or pytest target, or a file under
# tests/ outside tests/common/ and tests/fixtures/ that is no target (a Go pkg/a_test.go or
# tests/e2e_test.go), left to CI and named on the line before the last; helpers by place alone are
# still refused. makibad runs this mode before it pushes a head of a branch with a test commit; the
# main mode is unchanged.
#   bash scripts/acceptance-check.sh --classify
# reads NUL-delimited paths on stdin and prints, for each, "<path>\t<class>\t<run>\t<native>"
# (Issue 2293): the class setup (is_infra), helper (is_helper), test (any other file under tests/)
# or plain; the run cargo (rs_name), pytest (is_py) or no; native yes or no (is_native). It classes
# only test setup by name, anywhere, and files under tests/: any other path is plain. It reads no
# git. tests/fixtures/test_classes.tsv is the table it and the merge gate are both checked against.
# Exit 0, 2 on usage.
set -u
# The declared paths, each trimmed and with empty and "." segments dropped, as the merge gate reads
# them (src/daemon/gate.rs, find_manifest): "./tests/a.rs" and "tests//a.rs" declare tests/a.rs.
# A declaration that is nothing but such segments ("." or "./") stays declared, as ".", and fails
# as no test target; it does not vanish into "nothing declared".
#   declared <sha> [key]: the values of the trailer key (Acceptance-Test when none is given).
# Acceptance-Kept (Issue 1794) declares an approved edit of an existing test that still passes at
# the test commit: protected like a declared test, run at the test commit and at head, never the
# proof.
declared() {
  git log -1 --format="%(trailers:key=${2:-Acceptance-Test},valueonly)" "$1" |
    sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' -e '/^$/d' -e 's#//*#/#g' -e ':a' -e 's#\(^\|/\)\./#\1#' -e 'ta' \
      -e 's#/\.$##' -e 's#^$#.#'
}
under() { # under <file> <path>: the file is the path or inside it
  local p=${2%/}; [ "$1" = "$p" ] || case $1 in "$p"/*) true ;; *) false ;; esac
}
rs_name() { # rs_name <file>: the Cargo target name of tests/<name>.rs or tests/<name>/main.rs
  local r=${1#tests/}
  [ "$r" != "$1" ] || return 1
  case $r in */*/*) return 1 ;; */main.rs) echo "${r%/main.rs}" ;; */*) return 1 ;; *.rs) echo "${r%.rs}" ;; *) return 1 ;; esac
}
is_py() { case $1 in tests/*) case ${1##*/} in test_*.py) true ;; *) false ;; esac ;; *) false ;; esac; }
# A file under tests/ that is not a test target: what rule 4 protects and what a declared path that
# is not a target is ("helper": protected, not run).
is_test_file() { case $1 in tests/*) ! is_py "$1" && ! rs_name "$1" >/dev/null ;; *) false ;; esac; }
# A language-native test name, by the file name alone (Issue 2273): the rule of gate.rs
# is_native_test_name (Issue 2259), *_test.go, <stem>.test.<ext> or <stem>.spec.<ext> (ext one of
# NATIVE_TEST_EXTS), test_*.py or *_test.py. Under tests/ such a file is a test, never a helper.
is_native() {
  case ${1##*/} in
    *_test.go | test_*.py | *_test.py) true ;;
    *.test.js | *.test.jsx | *.test.ts | *.test.tsx | *.test.mjs | *.test.cjs | *.test.mts | *.test.cts) true ;;
    *.spec.js | *.spec.jsx | *.spec.ts | *.spec.tsx | *.spec.mjs | *.spec.cjs | *.spec.mts | *.spec.cts) true ;;
    *) false ;;
  esac
}
# A test helper by place (Issue 372), which a test commit may change without declaring it; a
# language-native test there is none (Issue 2273).
is_helper() { case $1 in tests/common/* | tests/fixtures/*) is_test_file "$1" && ! is_native "$1" ;; *) false ;; esac; }
is_declared() { local p; while IFS= read -r p; do under "$1" "$p" && return 0; done <<<"$paths"; return 1; }
# A path declared Acceptance-Kept ($kept, Issue 1794): rule 4 protects it whether or not the test
# commit changed it.
is_kept() { local p; while IFS= read -r p; do [ -n "$p" ] && under "$1" "$p" && return 0; done <<<"${kept:-}"; return 1; }
# The one rule of what a test commit may change (Issue 361): a path under a path the commit
# declares, or a test helper. Prints every other path the commit changes, one per line. The merge
# gate (src/daemon/gate.rs, test_commit_refusals) runs it through --test-commit.
refused_in_test_commit() { # refused_in_test_commit <sha>; fails when git cannot list the changes
  local paths f list
  # A kept path (Acceptance-Kept, Issue 1794) is declared too.
  paths=$(declared "$1"; declared "$1" Acceptance-Kept)
  # NUL-delimited: git would quote a name with non-ASCII bytes, a tab or a quote, and the quoted
  # form would match no declared path and no helper. Listed into a file first, so that a failed
  # git diff fails this function instead of reading as "nothing changed".
  list=$(mktemp) || return 2
  git diff --no-renames --name-only -z "$1^" "$1" >"$list" || { rm -f "$list"; return 2; }
  while IFS= read -r -d '' f; do
    [ -n "$f" ] || continue
    is_declared "$f" || is_helper "$f" || printf '%s\n' "$f"
  done <"$list"
  rm -f "$list"
}
# The refused paths of <sha> in $refused, kept whole: the trailing "x" stops the command
# substitution from dropping a name made only of newlines. Fails as refused_in_test_commit does.
read_refused() { refused=$(refused_in_test_commit "$1" && printf x) || return 2; refused=${refused%x}; }
# phys <dir>: the physical path of the folder <dir> in $REPLY, every byte kept: a command
# substitution alone would drop the trailing newlines of a name (diff review of Issue 995).
phys() { REPLY=$(cd -P "$1" && pwd -P && printf x) || return 1; REPLY=${REPLY%x}; REPLY=${REPLY%$'\n'}; }
# inside <root> <path>: the existing path <root>/<path>, its symbolic links followed (at most 40),
# lies in <root>'s physical folder. Link targets and folder names are read with every byte (no
# dirname, no bare command substitution), so a name ending in a newline is the name followed.
inside() {
  local r t d n i=0
  phys "$1" || return 1; r=$REPLY
  t=$1/$2
  while :; do
    while [ "$t" != / ] && [ "${t%/}" != "$t" ]; do t=${t%/}; done
    d=${t%/*}; [ -n "$d" ] || d=/
    [ -L "$t" ] || break
    i=$((i + 1)); [ "$i" -le 40 ] || return 1
    phys "$d" || return 1; d=$REPLY
    n=$(readlink "$t" && printf x) || return 1; n=${n%x}; n=${n%$'\n'}
    case $n in /*) t=$n ;; *) t=$d/$n ;; esac
  done
  if [ -d "$t" ]; then phys "$t" || return 1; d=$REPLY
  else phys "$d" || return 1; d=$REPLY/${t##*/}
  fi
  under "$d" "$r"
}
# Rule 3's classification of the declared paths ($paths) as they are in the tree <root>, one line
# per result: "rs <path> <target name>", "py <path>", "helper <path>" or "bad <reason>". The main
# mode (in the test commit's tree) and --scope (in HEAD's) both read it, so they cannot disagree on
# what a test target is.
classify() { # classify <root>
  local p n found
  while IFS= read -r p; do
    p=${p%/}
    if case /$p/ in */../*) true ;; *) false ;; esac; then
      echo "bad declared path $p has a .. segment"
    elif [ -e "$1/$p" ] && ! inside "$1" "$p"; then
      echo "bad declared path $p leads outside the tree"
    elif [ -f "$1/$p" ]; then
      if n=$(rs_name "$p"); then echo "rs $p $n"
      elif is_py "$p"; then echo "py $p"
      elif is_test_file "$p"; then echo "helper $p"
      else echo "bad declared path $p is not a test target"
      fi
    elif [ -d "$1/$p" ]; then
      found=
      if n=$(rs_name "$p/main.rs") && [ -f "$1/$p/main.rs" ]; then
        inside "$1" "$p/main.rs" || { echo "bad declared path $p/main.rs leads outside the tree"; continue; }
        found+="rs $p $n"$'\n'
      fi
      found+=$(cd "$1" && find "$p" -type f -name 'test_*.py' | sort | while IFS= read -r f; do is_py "$f" && echo "py $f"; done)
      if [ -n "$(printf '%s' "$found" | sed '/^$/d')" ]; then printf '%s\n' "$found" | sed '/^$/d'
      elif is_test_file "$p"; then echo "helper $p"
      else echo "bad declared path $p is not a test target"
      fi
    else
      echo "bad declared path $p does not exist at the test commit"
    fi
  done <<<"$paths"
}
if [ "${1:-}" = --scope ]; then
  [ $# -eq 3 ] || { echo "usage: acceptance-check.sh --scope BASE_SHA HEAD_SHA" >&2; exit 2; }
  git rev-parse --git-dir >/dev/null 2>&1 || { echo "acceptance-check: not in a git repository" >&2; exit 2; }
  base=$(git rev-parse --verify "$2^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown base $2" >&2; exit 2; }
  head=$(git rev-parse --verify "$3^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown head $3" >&2; exit 2; }
  full() { echo "full: $*"; exit 0; }
  # 1. the head's own commits, read as the main mode reads them, are exactly one: HEAD
  commits=$(git rev-list --first-parent "$head" --not "$base") || { echo "acceptance-check: cannot list the commits of $3" >&2; exit 2; }
  [ "$commits" = "$head" ] || full "the head has $(printf '%s\n' "$commits" | sed '/^$/d' | wc -l | tr -d ' ') own commits, not one"
  # 2. not a merge (nor a commit without a parent)
  [ "$(git rev-list --parents -n 1 "$head" | wc -w)" -eq 2 ] || full "the head $head is a merge or has no parent"
  # 3. it declares
  paths=$(declared "$head")
  [ -n "$paths" ] || full "the head $head declares no Acceptance-Test path"
  # 4. rule 2: it changes only declared paths and test helpers
  read_refused "$head" || { echo "acceptance-check: cannot list the changes of commit $3" >&2; exit 2; }
  [ -z "$refused" ] || full "the head $head also changes $(printf '%s' "$refused" | LC_ALL=C sort -u | tr '\n' ' ' | sed 's/ $//'), neither declared nor a test helper"
  # 5. rule 3: every declared path is a target or a helper at HEAD, and at least one is a target
  work=$(mktemp -d) || exit 2
  trap 'git worktree remove --force "$work/h" >/dev/null 2>&1; rm -rf "$work"' EXIT
  git worktree add -q --detach "$work/h" "$head" >/dev/null 2>&1 || { echo "acceptance-check: git worktree add failed" >&2; exit 2; }
  out=
  while IFS= read -r line; do
    kind=${line%% *} rest=${line#* }
    case $kind in
      rs) out+="rs ${rest##* }"$'\n' ;;
      py) out+="py $rest"$'\n' ;;
      bad) full "$rest" ;;
    esac
  done < <(classify "$work/h")
  [ -n "$out" ] || full "no declared path is a test target"
  echo "test-commit $head"
  printf '%s' "$out" | awk '!seen[$0]++'
  exit 0
fi
if [ "${1:-}" = --test-commit ]; then
  [ $# -eq 2 ] || { echo "usage: acceptance-check.sh --test-commit SHA" >&2; exit 2; }
  sha=$(git rev-parse --verify "$2^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown commit $2" >&2; exit 2; }
  git rev-parse --verify -q "$sha^" >/dev/null || { echo "acceptance-check: commit $2 has no parent" >&2; exit 2; }
  read_refused "$sha" || { echo "acceptance-check: cannot list the changes of commit $2" >&2; exit 2; }
  [ -n "$refused" ] || exit 0
  printf '%s' "$refused" | LC_ALL=C sort -u; exit 1
fi
# Rule 4's reading of the branch's own commits after the test commit, shared by the main mode and
# --after-test-commit (Issue 1443). A merge (of the base) counts only for its own resolution
# (merge_own). Names are read unquoted and kept NUL-delimited to the end (-z), so a non-ASCII
# helper is still seen and a name holding a newline stays one name. A failed git fails the
# function (pipefail), so it is not read as "nothing changed".
# The gate's test-infrastructure names (src/daemon/gate.rs INFRA_NAMES, INFRA_PREFIXES): a file
# whose name is one of them stays protected wherever it is (a root pytest.ini, a helper
# tests/common/conftest.py; Issue 576). tests/test_acceptance_helper_change.py checks
# that the two lists are equal.
INFRA_NAMES='conftest.py pytest.ini .pytest.ini pytest.toml .pytest.toml pyproject.toml setup.cfg tox.ini package.json'
INFRA_PREFIXES='vitest.config. vitest.workspace. vite.config.'
is_infra() { # by file name at any depth, as gate.rs is_infra
  local n=${1##*/} x
  for x in $INFRA_NAMES; do [ "$n" = "$x" ] && return 0; done
  for x in $INFRA_PREFIXES; do case $n in "$x"*) return 0 ;; esac; done
  return 1
}
if [ "${1:-}" = --classify ]; then
  [ $# -eq 1 ] || { echo "usage: acceptance-check.sh --classify < NUL-delimited paths" >&2; exit 2; }
  while IFS= read -r -d '' p; do
    if is_infra "$p"; then c=setup
    elif is_helper "$p"; then c=helper
    elif case $p in tests/*) true ;; *) false ;; esac; then c=test
    else c=plain
    fi
    if rs_name "$p" >/dev/null; then r=cargo; elif is_py "$p"; then r=pytest; else r=no; fi
    if is_native "$p"; then n=yes; else n=no; fi
    printf '%s\t%s\t%s\t%s\n' "$p" "$c" "$r" "$n"
  done
  exit 0
fi
# merge_own <commit> <p1> <p2>: the paths a two-parent merge made itself, NUL-delimited. Against T,
# the tree `git merge-tree --write-tree` makes of the parents (as the gate's clean merge, Issue
# 344): a path it merged cleanly counts when the commit holds it otherwise than T (an own edit, or
# a file set back to either parent); a conflicted path counts unless the commit holds it as p1
# (the branch's own version kept). Returns 2 when git fails.
merge_own() {
  local tree f rc out
  local -A conf=() own=()
  out=$(mktemp) || return 2
  git merge-tree --write-tree --name-only -z "$2" "$3" >"$out"; rc=$?
  [ "$rc" -le 1 ] || { rm -f "$out"; return 2; }
  { IFS= read -r -d '' tree; while IFS= read -r -d '' f && [ -n "$f" ]; do conf[$f]=1; done; } <"$out"
  [ -n "$tree" ] && git diff --no-renames --name-only -z "$tree" "$1" >"$out" || { rm -f "$out"; return 2; }
  while IFS= read -r -d '' f; do [ -z "$f" ] || [ -n "${conf[$f]+x}" ] || own[$f]=1; done <"$out"
  git diff --no-renames --name-only -z "$2" "$1" >"$out" || { rm -f "$out"; return 2; }
  while IFS= read -r -d '' f; do [ -z "$f" ] || [ -z "${conf[$f]+x}" ] || own[$f]=1; done <"$out"
  rm -f "$out"
  for f in "${!own[@]}"; do printf '%s\0' "$f"; done
}
own_changes() ( # the paths $commits after the first changed, NUL-delimited, sorted
  set -o pipefail
  for c in $(printf '%s\n' "$commits" | tail -n +2); do
    # The parents, read on their own: a failed git, or a commit with none, fails the function
    # rather than reading as an octopus merge with nothing to list (diff review of Issue 1443).
    pl=$(git rev-list --parents -n 1 "$c") || exit 2
    read -r -a ps <<<"$pl"
    ps=("${ps[@]:1}")
    [ "${#ps[@]}" -ge 1 ] || exit 2
    if [ "${#ps[@]}" -eq 1 ]; then
      git diff --no-renames --name-only -z "$c^" "$c" || exit 2
    elif [ "${#ps[@]}" -eq 2 ]; then
      merge_own "$c" "${ps[0]}" "${ps[1]}" || exit 2
    else # an octopus merge: the files it leaves different from every parent
      for p in "${ps[@]}"; do git diff --no-renames --name-only -z "$p" "$c" || exit 2; done | sort -z | uniq -zc |
        while IFS= read -r -d '' l; do
          l=${l#"${l%%[![:space:]]*}"}
          [ "${l%% *}" -lt "${#ps[@]}" ] || printf '%s\0' "${l#* }"
        done || exit 2
    fi
  done | sort -zu
)
# read_in_test_commit <sha>: every path the test commit changed, as keys of in_test_commit. Fails,
# adding nothing, when git cannot list them.
read_in_test_commit() {
  local f l
  l=$(mktemp) || return 2
  git diff --no-renames --name-only -z "$1^" "$1" >"$l" || { rm -f "$l"; return 2; }
  while IFS= read -r -d '' f; do [ -z "$f" ] || in_test_commit[$f]=1; done <"$l"
  rm -f "$l"
}
# Rule 4 (Issue 514): protected are the declared paths ($paths), every path the test commit changed
# (in_test_commit), .github/, this script, the test infrastructure by file name at any depth (Issue
# 576) and every other file under tests/ that is not a test target; a test helper by place that the
# test commit left alone may change, be added or be deleted, and is named before the last line
# (the person accepts it at the merge). rule4_records reads own_changes' NUL-delimited paths on
# stdin and writes one NUL-delimited pair "<tag>\0<path>\0" for each path rule 4 names, every byte
# of the name kept: tag no (never approvable), approvable or helper. The precedence of
# docs/design/acceptance-approval.md section 5: a path under .github/ or test infrastructure is
# never approvable; a declared path, a path the test commit changed or this script is, and so
# (Issue 2273) is a file under tests/ with a language-native test name (is_native) that is no test
# target, an existing test the person may accept; any other protected file under tests/ is not.
rule4_records() {
  local f
  while IFS= read -r -d '' f; do
    [ -n "$f" ] || continue
    if under "$f" .github || is_infra "$f"; then
      printf 'no\0%s\0' "$f"
    elif is_declared "$f" || is_kept "$f" || [ -n "${in_test_commit[$f]+x}" ] || [ "$f" = scripts/acceptance-check.sh ]; then
      printf 'approvable\0%s\0' "$f"
    elif is_test_file "$f" && is_native "$f"; then
      # Issue 2273: an existing language-native test under tests/ (tests/b.test.ts) is an edited
      # test the person may accept, not a protected non-target.
      printf 'approvable\0%s\0' "$f"
    elif is_test_file "$f" && ! is_helper "$f"; then
      printf 'no\0%s\0' "$f"
    elif is_helper "$f"; then
      printf 'helper\0%s\0' "$f"
    fi
  done
}
plain() ( LC_ALL=C; case $1 in '' | *[!!-~]*) exit 1 ;; esac ) # every byte is 0x21..0x7e
if [ "${1:-}" = --after-test-commit ]; then
  [ $# -eq 3 ] || { echo "usage: acceptance-check.sh --after-test-commit BASE_SHA HEAD_SHA" >&2; exit 2; }
  git rev-parse --git-dir >/dev/null 2>&1 || { echo "acceptance-check: not in a git repository" >&2; exit 2; }
  base=$(git rev-parse --verify "$2^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown base $2" >&2; exit 2; }
  head=$(git rev-parse --verify "$3^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown head $3" >&2; exit 2; }
  commits=$(git rev-list --reverse --first-parent "$head" --not "$base") || { echo "acceptance-check: cannot list the commits of $3" >&2; exit 2; }
  first=$(printf '%s\n' "$commits" | head -1)
  [ -n "$first" ] || exit 0
  # pipefail: a failed git log in declared() is an error here, not "nothing declared".
  paths=$(set -o pipefail; declared "$first") || { echo "acceptance-check: cannot read the declarations of $first" >&2; exit 2; }
  kept=$(set -o pipefail; declared "$first" Acceptance-Kept) || { echo "acceptance-check: cannot read the declarations of $first" >&2; exit 2; }
  [ -n "$paths" ] || [ -n "$kept" ] || exit 0
  declare -A in_test_commit=()
  read_in_test_commit "$first" || { echo "acceptance-check: cannot list the changes of the test commit $first" >&2; exit 2; }
  list=$(mktemp) && recs=$(mktemp) || exit 2
  trap 'rm -f "$list" "$recs"' EXIT
  own_changes >"$list" || { echo "acceptance-check: cannot list the changes of the commits after the test commit" >&2; exit 2; }
  rule4_records <"$list" >"$recs"
  # Sorted as whole records (NUL-delimited), so a name holding a newline prints whole.
  : >"$list"
  while IFS= read -r -d '' tag && IFS= read -r -d '' f; do
    # The main mode's judgement: an approvable path whose name is not plain is not approvable.
    case $tag in
      no) printf 'not-approvable %s\0' "$f" ;;
      approvable) if plain "$f"; then printf 'approvable %s\0' "$f"; else printf 'not-approvable %s\0' "$f"; fi ;;
    esac
  done <"$recs" >"$list"
  [ -s "$list" ] || exit 0
  LC_ALL=C sort -zu "$list" | tr '\0' '\n'; exit 1
fi
approvals=
# --side (Issue 2001): which side of rule 3 runs; empty in the main mode.
side=
if [ "${1:-}" = --side ]; then
  case ${2:-} in
    test-commit | head) side=$2 ;;
    *) echo "usage: acceptance-check.sh --side test-commit|head BASE_SHA HEAD_SHA" >&2; exit 2 ;;
  esac
  shift 2
  [ $# -eq 2 ] || { echo "usage: acceptance-check.sh --side test-commit|head BASE_SHA HEAD_SHA" >&2; exit 2; }
fi
if [ -z "$side" ] && [ "${1:-}" = --approvals ]; then
  [ $# -ge 2 ] && [ -d "$2" ] || { echo "usage: acceptance-check.sh --approvals DIR BASE_SHA HEAD_SHA (DIR a directory)" >&2; exit 2; }
  approvals=$(cd -P "$2" && pwd -P) || exit 2
  shift 2
fi
[ $# -eq 2 ] || { echo "usage: acceptance-check.sh [--approvals DIR] BASE_SHA HEAD_SHA | --side test-commit|head BASE_SHA HEAD_SHA | --test-commit SHA | --scope BASE_SHA HEAD_SHA | --after-test-commit BASE_SHA HEAD_SHA | --classify" >&2; exit 2; }
git rev-parse --git-dir >/dev/null 2>&1 || { echo "acceptance-check: not in a git repository" >&2; exit 2; }
head=$(git rev-parse --verify "$2^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown head $2" >&2; exit 2; }
mb=$(git merge-base "$1" "$head" 2>/dev/null) || { echo "acceptance-check: no merge base of $1 and $2" >&2; exit 2; }

bad=0
# The failure set (4.1): the approvable records, and other=1 when any failure is not approvable.
# Every failure goes through no() (not approvable) unless its site calls approvable().
other=0
records=()
no() { echo "acceptance-check: $*"; bad=1; other=1; }
# Issue 2001: under --side, a failure of the environment, not of a test, is unjudged: printed as
# no() prints it, and the last line is "ACCEPTANCE: unjudged" unless another failure was found.
# In the main mode it is no().
unjudged=0
envfail() { if [ -n "$side" ]; then echo "acceptance-check: $*"; unjudged=1; else no "$@"; fi; }
# Issue 2272: under --side, a declared or kept path in a place this checker cannot classify (not a
# Cargo or pytest target, and not a test helper by place) is unjudged and left to CI, whatever its
# language; finish names them all on the line before "ACCEPTANCE: unjudged". In the main mode
# nothing is gathered here and such a path fails as before.
unclassified=()
WHERE='a test place this checker knows (Cargo tests/<name>.rs or tests/<name>/main.rs, Python tests/**/test_*.py); CI judges it'
left_to_ci() { # left_to_ci <what> <path>: under --side only
  unclassified+=("$2"); envfail "$1 $2 is not $WHERE"
}
# by_place <path>: the path is a test helper by place, or a folder at the test commit ($work/t)
# whose every file is one (tests/common, or tests holding only tests/fixtures/...): such a path is
# never left to CI, so a declaration of helpers alone is still refused.
by_place() {
  local f
  if [ -d "$work/t/$1" ] && [ ! -L "$work/t/$1" ]; then
    while IFS= read -r -d '' f; do is_helper "$f" || return 1; done < <(cd "$work/t" && find "$1" -type f -print0)
    return 0
  fi
  is_helper "$1"
}
# env_failed <kind> <rc>: under --side, whether the run whose output is in $work/out stopped for
# the environment: Cargo exited non-zero with no "running N tests" line and no "error: could not
# compile"; pytest exited 3 (internal error) or 4 (usage error). Never in the main mode.
env_failed() {
  [ -n "$side" ] || return 1
  if [ "$1" = py ]; then [ "$2" -eq 3 ] || [ "$2" -eq 4 ]; return; fi
  [ "$2" -ne 0 ] && [ -z "$(ran)" ] && ! grep -q '^error: could not compile' "$work/out"
}
approvable() { # approvable <record> <path> <text>: a failure the owner may approve for this head
  echo "acceptance-check: $3"; bad=1
  if plain "$2"; then records+=("$1"); else other=1; fi
}
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }
# carries <signed>: 0 when the head carries the approval signed at the earlier head <signed>
# (Issue 1801): walking the head's first parents down to <signed>, at most 64 steps, every commit
# is a merge whose second parent the base holds and whose tree is git's clean merge of its two
# parents, and every path of the failure set and this script has the same tree entry (mode, type,
# object) at <signed> and at the head. The same rule as the merge gate's `acceptance_carries`.
# Prints why not.
carries() {
  local signed=$1 c=$head n=0 ids merged r path
  git merge-base --is-ancestor "$signed" "$head" 2>/dev/null || { echo "it is not an ancestor of the head"; return 1; }
  while [ "$c" != "$signed" ]; do
    n=$((n + 1))
    [ "$n" -le 64 ] || { echo "more than 64 merges follow it"; return 1; }
    read -r -a ids < <(git rev-list --parents -n 1 "$c")
    [ "${#ids[@]}" -eq 3 ] || { echo "$c is not a merge"; return 1; }
    git merge-base --is-ancestor "${ids[2]}" "$base" 2>/dev/null || { echo "$c merges ${ids[2]}, which the base does not hold"; return 1; }
    merged=$(git merge-tree --write-tree "${ids[1]}" "${ids[2]}" 2>/dev/null) || { echo "$c is not a clean merge"; return 1; }
    [ "${merged%%$'\n'*}" = "$(git rev-parse "$c^{tree}")" ] || { echo "$c is not git's clean merge of its parents"; return 1; }
    c=${ids[1]}
  done
  for r in "${records[@]}" "changed scripts/acceptance-check.sh"; do
    read -r _ path _ <<<"$r"
    [ "$(git ls-tree --full-tree "$signed" -- "$path" | cut -f1)" = "$(git ls-tree --full-tree "$head" -- "$path" | cut -f1)" ] \
      || { echo "$path differs from it"; return 1; }
  done
}
# approved: 0 when a file of $approvals holds the owner's signed approval of this run's failure set
# (4.3). The signers come from the base only. Prints why each file is not accepted.
approved() {
  local repo=${GITHUB_REPOSITORY:-} ref=${GITHUB_REF:-} pr set digest signers f name text sig p expect at why
  if [ "$other" -ne 0 ] || [ "${#records[@]}" -eq 0 ]; then
    echo "acceptance-check: approvals not read: a failure is not approvable"; return 1
  fi
  plain "$repo" || { echo "acceptance-check: approvals not read: GITHUB_REPOSITORY is not set"; return 1; }
  pr=${ref#refs/pull/}; pr=${pr%/merge}
  case $ref in "refs/pull/$pr/merge") ;; *) pr= ;; esac
  case $pr in '' | *[!0-9]*) pr= ;; esac
  [ -n "$pr" ] || { echo "acceptance-check: approvals not read: GITHUB_REF is not refs/pull/<n>/merge"; return 1; }
  signers=$(mktemp) || return 1
  if ! git show "$base:.github/acceptance-approvers" >"$signers" 2>/dev/null || [ ! -s "$signers" ]; then
    echo "acceptance-check: approvals not read: the base $base holds no .github/acceptance-approvers"; rm -f "$signers"; return 1
  fi
  set=$(printf '%s\n' "${records[@]}")$'\n'
  digest=$(printf '%s' "$set" | sha256)
  text=$(mktemp) && sig=$(mktemp) || { rm -f "$signers"; return 1; }
  while IFS= read -r -d '' f; do
    name=${f##*/}
    [ -f "$f" ] && [ ! -L "$f" ] || continue
    # The approval text: the lines before the first line "---"; the signature: the lines after it.
    awk -v t="$text" -v s="$sig" 'f { print > s; next } $0 == "---" { f = 1; next } { print > t }' "$f" </dev/null
    p=$(sed -n '6s/^pending \([0-9][0-9]*\)$/\1/p' "$text")
    # Issue 1801: a text that names an earlier head is judged as signed there, and accepted only
    # when the head carries it.
    at=$(sed -n '4s/^head \([0-9a-f]\{40\}\)$/\1/p' "$text")
    [ -n "$at" ] || at=$head
    expect="makiba-acceptance-approval v1"$'\n'"repo $repo"$'\n'"pr $pr"$'\n'"head $at"$'\n'"failures $digest"$'\n'"pending $p"$'\n'"$set"
    if [ -z "$p" ]; then
      echo "acceptance-check: approval $name not accepted: not of the form makiba-acceptance-approval v1"
    elif ! printf '%s' "$expect" | cmp -s - "$text"; then
      echo "acceptance-check: approval $name not accepted: it names another repository, pull request, head or failure set"
    elif ! ssh-keygen -Y verify -f "$signers" -I makiba-owner -n makiba-acceptance-approval -s "$sig" <"$text" >/dev/null 2>&1; then
      echo "acceptance-check: approval $name not accepted: no valid signature by a key of the base's .github/acceptance-approvers"
    elif [ "$at" != "$head" ] && ! why=$(carries "$at"); then
      echo "acceptance-check: approval $name not accepted: signed at $at, which $head does not carry ($why)"
    elif [ "$at" != "$head" ]; then
      echo "acceptance-check: approved by the owner (pending $p, signed at $at, carried over clean merges of the base): $(printf '%s\n' "${records[@]}" | paste -sd ';' - | sed 's/;/; /g')"
      rm -f "$signers" "$text" "$sig"; return 0
    else
      echo "acceptance-check: approved by the owner (pending $p): $(printf '%s\n' "${records[@]}" | paste -sd ';' - | sed 's/;/; /g')"
      rm -f "$signers" "$text" "$sig"; return 0
    fi
    : >"$text"; : >"$sig"
  done < <(find "$approvals" -mindepth 1 -maxdepth 1 -print0 | LC_ALL=C sort -z)
  rm -f "$signers" "$text" "$sig"
  return 1
}
# finish: the canonical lines (4.1), the approval when asked (4.3), and the last line.
finish() {
  if [ "$bad" -eq 0 ] && [ "$unjudged" -ne 0 ]; then
    [ "${#unclassified[@]}" -eq 0 ] ||
      echo "acceptance-check: not a test place this checker knows, left to CI: ${unclassified[*]}"
    echo "ACCEPTANCE: unjudged"; exit 3
  fi
  [ "$bad" -ne 0 ] || { echo "ACCEPTANCE: pass"; exit 0; }
  local r
  if [ "${#records[@]}" -gt 0 ]; then
    mapfile -t records < <(printf '%s\n' "${records[@]}" | LC_ALL=C sort -u)
    for r in "${records[@]}"; do echo "acceptance-check: approvable $r"; done
  fi
  [ "$other" -eq 0 ] || echo "acceptance-check: not approvable"
  if [ -n "$approvals" ] && approved; then echo "ACCEPTANCE: pass"; exit 0; fi
  echo "ACCEPTANCE: fail"; exit 1
}
base=$(git rev-parse --verify "$1^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown base $1" >&2; exit 2; }

commits=$(git rev-list --reverse --first-parent "$head" --not "$1")
first=$(printf '%s\n' "$commits" | head -1)
[ -n "$first" ] && paths=$(declared "$first") || paths=
[ -n "$first" ] && kept=$(declared "$first" Acceptance-Kept) || kept=
for c in $(printf '%s\n' "$commits" | tail -n +2); do
  [ -z "$(declared "$c")" ] || no "commit $c declares Acceptance-Test but is not the first commit of the branch"
  [ -z "$(declared "$c" Acceptance-Kept)" ] || no "commit $c declares Acceptance-Kept but is not the first commit of the branch"
done
# A kept test is never the proof (Issue 1794): with no Acceptance-Test path, nothing proves the change.
if [ -z "$paths" ] && [ -n "$kept" ]; then
  no "test commit $first declares only Acceptance-Kept ($(echo $kept)); at least one Acceptance-Test must fail at the test commit"
  finish
fi
if [ -z "$paths" ]; then
  [ "$bad" -eq 0 ] || finish
  echo "acceptance-check: no Acceptance-Test trailer on the first commit; nothing to check"
  echo "ACCEPTANCE: none"; exit 0
fi
echo "acceptance-check: test commit $first declares: $(echo $paths)"
[ -z "$kept" ] || echo "acceptance-check: test commit $first declares as kept: $(echo $kept)"
[ "$(git rev-list --parents -n 1 "$first" | wc -w)" -eq 2 ] || no "test commit $first is a merge; no join commit may come before or at the test commit"

# 1. the test commit changes only declared paths and test helpers
if read_refused "$first"; then
  [ -z "$refused" ] || while IFS= read -r f; do
    no "test commit changes $f, which is neither declared nor a test helper"
  done < <(printf '%s' "$refused")
else
  no "cannot list the changes of the test commit $first"
fi

# 2. protected paths unchanged by the branch's own commits after the test commit (own_changes and
# rule4_records, above). A merge may bring in only the base: a side branch's own commits are off the first-parent line.
for c in $(printf '%s\n' "$commits" | tail -n +2); do
  for p in $(git rev-list --parents -n 1 "$c" | cut -d' ' -f3-); do
    git merge-base --is-ancestor "$p" "$1" || no "merge $c brings in $p, which is not in the base"
  done
done
# Rule 4 (Issue 514): protected are the declared paths, every path the test commit changed,
# .github/, this script, the test infrastructure by file name at any depth (Issue 576) and every
# other file under tests/ that is not a test target; a test helper by place that the test commit
# left alone may change, be added or be deleted, and is named before the last line (the person
# accepts it at the merge).
declare -A in_test_commit=()
helpers_changed=()
list=$(mktemp) && recs=$(mktemp) || exit 2
read_in_test_commit "$first" || no "cannot list the changes of the test commit $first"
own_changes >"$list" || no "cannot list the changes of the commits after the test commit"
rule4_records <"$list" >"$recs"
while IFS= read -r -d '' tag && IFS= read -r -d '' f; do
  why="$f changed after the test commit (declared tests, paths the test commit changed, test infrastructure by file name anywhere, test files outside tests/common/ and tests/fixtures/, .github/ and this script are protected)"
  case $tag in
    no) no "$why" ;;
    approvable) approvable "changed $f" "$f" "$why" ;;
    helper) helpers_changed+=("$f") ;;
  esac
done <"$recs"
rm -f "$list" "$recs"

# 3. declared tests fail at the test commit and pass at head
# The work folder is under the repository's git folder, not the system's temporary folder: a
# declared test then sees in the acceptance job the kind of path it sees in the tests job, also
# when the code under test treats a temporary folder otherwise (Issue 558). A git folder in a
# temporary folder while the checkout is not would bring that back, so it fails the check.
tmp_root() { # tmp_root <resolved dir>: prints the temporary folder that holds it, if any
  local r
  for r in /tmp /private/tmp /var/tmp ${TMPDIR:+"$TMPDIR"}; do
    r=$(cd -P "$r" 2>/dev/null && pwd -P) || continue
    under "$1" "$r" && { echo "$r"; return 0; }
  done
  return 1
}
gitdir=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null) && gitdir=$(cd -P "$gitdir" && pwd -P) &&
  mkdir -p "$gitdir/acceptance-check" && work=$(mktemp -d "$gitdir/acceptance-check/run.XXXXXX") ||
  { envfail "cannot make a work folder under the repository's git folder"; finish; }
trap 'git worktree remove --force "$work/t" >/dev/null 2>&1; git worktree remove --force "$work/h" >/dev/null 2>&1; rm -rf "$work"; rmdir "$gitdir/acceptance-check" 2>/dev/null' EXIT
if root=$(tmp_root "$work"); then
  if top=$(git rev-parse --show-toplevel 2>/dev/null) && top=$(cd -P "$top" && pwd -P) && ! tmp_root "$top" >/dev/null; then
    envfail "the git folder $gitdir is under a temporary folder ($root) while the checkout $top is not; declared tests would see a path the tests job does not"
    finish
  fi
fi
# Cargo reads .cargo/config.toml (or .cargo/config) in every folder above the one it builds in. A
# folder above the work folder is outside both worktrees (in CI, the checkout, which is the head),
# so its config would shape the test commit's build too: the check fails instead. CARGO_HOME's
# config is read by every build anyway and is left out.
cargo_home=$(cd -P "${CARGO_HOME:-$HOME/.cargo}" 2>/dev/null && pwd -P) || cargo_home=
d=$work
while [ "$d" != / ]; do
  d=$(dirname "$d")
  [ -n "$cargo_home" ] && [ "$d/.cargo" = "$cargo_home" ] && continue
  for f in "$d/.cargo/config" "$d/.cargo/config.toml"; do
    [ -e "$f" ] || continue
    envfail "$f lies above the work folder $work; Cargo would read it in the builds of both the test commit and head, so a config outside them could shape the test commit's build"
    finish
  done
done
git worktree add -q --detach "$work/t" "$first" && git worktree add -q --detach "$work/h" "$head" \
  || { envfail "git worktree add failed"; finish; }
# Each test is "py <path>" or "rs <path> <target name>".
tests=
while IFS= read -r line; do
  kind=${line%% *} rest=${line#* }
  case $kind in
    rs | py) tests+="$line"$'\n' ;;
    helper)
      # Issue 2272: under --side, a file under tests/ that is no target and not a helper by place
      # (a Go tests/e2e_test.go) is a test this checker cannot run.
      if [ -n "$side" ] && ! by_place "$rest"; then left_to_ci "declared path" "$rest"
      else echo "acceptance-check: $rest is a declared test helper (protected, not run)"
      fi ;;
    bad)
      case $rest in
        "declared path "*" is not a test target")
          dp=${rest#declared path }; dp=${dp% is not a test target}
          if [ -n "$side" ] && ! by_place "$dp"; then left_to_ci "declared path" "$dp"
          else no "$rest"
          fi ;;
        *) no "$rest" ;;
      esac ;;
  esac
done < <(classify "$work/t")
tests=$(printf '%s' "$tests" | sed '/^$/d')
# Under --side a declaration whose paths include one left to CI is unjudged, not refused, for
# lacking a target; helpers by place alone are still refused.
[ -n "$tests" ] || [ "${#unclassified[@]}" -gt 0 ] ||
  no "no declared path is a test target; declare at least one that fails at the test commit"
# The kept tests (Issue 1794), classified after the guard above, so a kept target never stands in
# for the proof: each an existing test file (the test commit's parent holds it) that is a test
# target at the test commit, and not also declared Acceptance-Test. Lines as in $tests.
kept_tests=
proof_paths=$paths
while IFS= read -r p; do
  [ -n "$p" ] || continue
  p=${p%/}
  if printf '%s\n' "$proof_paths" | sed 's#/$##' | grep -qxF -- "$p"; then
    no "$p is declared both Acceptance-Test and Acceptance-Kept"; continue
  fi
  paths=$p
  line=$(classify "$work/t")
  kind=${line%% *} rest=${line#* }
  # Issue 2272: under --side, a kept path this checker cannot classify is left to CI, once it is
  # an existing regular file, as any kept path must be.
  other_place=
  if [ -n "$side" ]; then
    case $line in
      "bad declared path $p is not a test target" | "helper $p") by_place "$p" || other_place=1 ;;
    esac
  fi
  if [ -n "$other_place" ]; then
    if [ ! -f "$work/t/$p" ] || [ -L "$work/t/$p" ]; then
      no "kept path $p is not a test target file at the test commit $first"
    elif ! git cat-file -e "$first^:$p" 2>/dev/null; then
      no "kept path $p is not an existing test: the parent of the test commit $first does not hold it"
    else
      left_to_ci "kept path" "$p"
    fi
  elif [ "$kind" = bad ]; then
    no "kept $rest"
  elif { [ "$kind" != rs ] && [ "$kind" != py ]; } || [ "$(printf '%s\n' "$line" | wc -l)" -ne 1 ] ||
    [ ! -f "$work/t/$p" ] || [ -L "$work/t/$p" ]; then
    no "kept path $p is not a test target file at the test commit $first"
  elif ! git cat-file -e "$first^:$p" 2>/dev/null; then
    no "kept path $p is not an existing test: the parent of the test commit $first does not hold it"
  else
    kept_tests+="$line"$'\n'
  fi
done <<<"$kept"
paths=$proof_paths
kept_tests=$(printf '%s' "$kept_tests" | sed '/^$/d')

# Each worktree builds into its own target/, whatever the environment or a cargo config file says:
# one folder shared by the two worktrees (or by two runs) lets cargo reuse a build made from the
# other's sources (Issue #232). Python tests get no target folder from the checker at all.
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR
run_rs() { # run_rs <tree> <name> <where>: output in $work/out, Cargo's exit status returned
  echo "acceptance-check: building $2 at $3 in target folder $1/target"
  (cd "$1" && export CARGO_TERM_COLOR=never CARGO_TARGET_DIR="$1/target" CARGO_BUILD_BUILD_DIR="$1/target" &&
    cargo fetch --locked && cargo test --locked --test "$2") >"$work/out" 2>&1
}
# pytest looks above the worktree too: for a config file (whose folder then becomes the rootdir,
# and conftest.py files up to it are loaded) when the worktree has none. Above the worktree is the
# checkout, in CI the head, which would then shape the test commit's run (Issue 558). So no
# conftest.py above the worktree is loaded (--confcutdir), and unless the config file pytest's
# discovery picks lies inside the worktree, the run gets an empty one (-c, --rootdir) instead.
# Which file that is, is asked of pytest's own discovery function (locate_config), which reads
# files and starts nothing: no plugin, no pythonpath, no conftest. Its rules (empty tables, quoted
# TOML keys, the version's file names) are not copied here. It runs from the work folder, so no
# module of a worktree can shadow what it imports; when it cannot be asked, the check fails.
: >"$work/empty-pytest.ini" # a name pytest's own search never takes
py_found() { # py_found <tree> <test path>: prints the config file pytest's discovery picks, or nothing
  (cd "$work" && python3 - "$1" "$1/$2" 2>"$work/py-err" <<'PY'
import inspect
import sys
from pathlib import Path

from _pytest.config.findpaths import locate_config

tree, test = Path(sys.argv[1]), [Path(sys.argv[2])]
n = len(inspect.signature(locate_config).parameters)
if n == 2:
    found = locate_config(tree, test)
elif n == 1:
    found = locate_config(test)
else:
    raise SystemExit(f"locate_config takes {n} parameters")
print(found[1] or "")
PY
  )
}
own_config() { # own_config <tree> <config file or empty>: the file lies inside <tree>
  local f=$2
  [ -n "$f" ] && f=$(cd -P "$(dirname "$f")" 2>/dev/null && pwd -P)/${f##*/} && under "$f" "$1"
}
run_py() { # run_py <tree> <test path> <config file or empty>: output in $work/out, pytest's exit status returned
  if own_config "$1" "$3"; then
    (cd "$1" && python3 -m pytest -q -p no:cacheprovider --confcutdir="$1" "$2") >"$work/out" 2>&1
  else
    (cd "$1" && python3 -m pytest -q -p no:cacheprovider --confcutdir="$1" -c "$work/empty-pytest.ini" --rootdir="$1" "$2") >"$work/out" 2>&1
  fi
}
cannot_ask() { envfail "cannot ask pytest which config file $1 uses at $2: $(tail -1 "$work/py-err")"; }
# leaves <tree>: each declared test of $tests (classified at the test commit) that, in <tree>, is
# handed to its runner from outside the tree, one line "<path> <reason>": a Python test that leads
# outside it or is no longer a regular file (pytest would collect a folder through its links), a
# Cargo target whose source (tests/<name>.rs or tests/<name>/main.rs, whichever exists) leads
# outside it. Nothing is run in a tree where one does.
leaves() {
  local kind t n f
  while read -r kind t n; do
    [ -n "$kind" ] || continue
    if [ "$kind" = py ]; then
      if [ -e "$1/$t" ] && ! inside "$1" "$t"; then echo "$t leads outside the tree"
      elif [ -e "$1/$t" ] && [ ! -f "$1/$t" ]; then echo "$t is not a file"
      fi
      continue
    fi
    for f in "tests/$n.rs" "tests/$n/main.rs"; do
      if [ -e "$1/$f" ] && ! inside "$1" "$f"; then echo "$f leads outside the tree"; fi
    done
  done <<<"$tests"$'\n'"$kept_tests" # the kept tests too (Issue 1794)
}
# Under --side test-commit nothing is run at head, which is the test commit itself (Issue 2001).
if [ "$side" != test-commit ]; then
  left=$(leaves "$work/h")
  if [ -n "$left" ]; then
    while IFS= read -r f; do no "declared path $f at head $head"; done <<<"$left"
    finish
  fi
fi
ran() { sed -n 's/^running \([0-9][0-9]*\) tests\{0,1\}$/\1/p' "$work/out" | head -1; }
# at_head <kind> <path> <target name>: a declared or kept test must pass at head.
at_head() {
  local kind=$1 t=$2 n=$3 rc res
  [ "$side" != test-commit ] || return 0
  if [ "$kind" = py ]; then
    if ! cfg_h=$(py_found "$work/h" "$t"); then
      cannot_ask "$t" "head $head"
      return 0
    fi
    run_py "$work/h" "$t" "$cfg_h"; rc=$?
    if [ "$rc" -eq 0 ]; then
      echo "acceptance-check: $t passes at head"
    elif env_failed py "$rc"; then
      envfail "could not run $t at head $head:"; sed 's/^/  /' "$work/out" | tail -20
    else
      no "$t fails at head $head:"; sed 's/^/  /' "$work/out" | tail -20
    fi
    return 0
  fi
  run_rs "$work/h" "$n" head; rc=$?
  res=$(grep '^test result: ' "$work/out" | head -1)
  if [ "$rc" -ne 0 ] && env_failed rs "$rc"; then
    envfail "could not run $t at head $head:"; sed 's/^/  /' "$work/out" | tail -20
  elif [ "$rc" -ne 0 ]; then
    no "$t fails at head $head:"; sed 's/^/  /' "$work/out" | tail -20
  elif [ "$(ran)" = 0 ] || [ -z "$res" ]; then
    no "$t runs no test at head $head"
  elif ! printf '%s\n' "$res" | grep -q '; 0 ignored;'; then
    # Approvable only when at least one test passed: a target whose every test is ignored runs no
    # test at head, which keeps the lift.
    if printf '%s\n' "$res" | grep -qE '^test result: ok\. [1-9][0-9]* passed; 0 failed; [1-9][0-9]* ignored;'; then
      approvable "ignored $t $(printf '%s\n' "$res" | sed -n 's/.*; \([0-9][0-9]*\) ignored;.*/\1/p')" "$t" "$t ignores a test at head $head: $res"
    else
      no "$t ignores a test at head $head: $res"
    fi
  elif printf '%s\n' "$res" | grep -qE '^test result: ok\. [1-9][0-9]* passed; 0 failed; 0 ignored;'; then
    echo "acceptance-check: $t passes at head"
  else
    no "$t does not pass at head $head: $res"
  fi
}
while read -r kind t n; do
  [ -n "$kind" ] || continue
  # Under --side head nothing is run at the test commit (Issue 2001).
  if [ "$side" = head ]; then
    at_head "$kind" "$t" "$n"
    continue
  fi
  if [ "$kind" = py ]; then
    if ! cfg_t=$(py_found "$work/t" "$t"); then
      cannot_ask "$t" "the test commit $first"
    else
      run_py "$work/t" "$t" "$cfg_t"; rc=$?
      case $rc in
        0) no "$t passes at the test commit $first; it must fail before the fix" ;;
        5) no "$t collects no test at the test commit $first; it must fail before the fix" ;;
        *)
          if env_failed py "$rc"; then
            envfail "could not run $t at the test commit $first:"; sed 's/^/  /' "$work/out" | tail -20
          else
            echo "acceptance-check: $t fails at the test commit (expected)"
          fi
          ;;
      esac
    fi
    at_head "$kind" "$t" "$n"
    continue
  fi
  run_rs "$work/t" "$n" "the test commit"; rc=$?
  if grep -qF "error: could not compile \`makiba\` (test \"$n\")" "$work/out"; then
    echo "acceptance-check: $t does not compile at the test commit (expected: counts as failing)"
  elif [ "$(ran)" = 0 ]; then
    no "$t runs no test at the test commit $first; it must fail before the fix"
  elif [ "$rc" -eq 0 ]; then
    no "$t passes at the test commit $first; it must fail before the fix"
  elif [ -n "$(ran)" ]; then
    echo "acceptance-check: $t fails at the test commit (expected)"
  elif env_failed rs "$rc"; then
    envfail "could not run $t at the test commit $first:"; sed 's/^/  /' "$work/out" | tail -20
  else
    no "could not run $t at the test commit $first:"; sed 's/^/  /' "$work/out" | tail -20
  fi
  at_head "$kind" "$t" "$n"
done <<<"$tests"
# The kept tests (Issue 1794): each passes at the test commit and is judged at head as above.
while read -r kind t n; do
  [ -n "$kind" ] || continue
  if [ "$side" = head ]; then
    at_head "$kind" "$t" "$n"
    continue
  fi
  passed=
  if [ "$kind" = py ]; then
    if ! cfg_t=$(py_found "$work/t" "$t"); then
      cannot_ask "$t" "the test commit $first"; at_head "$kind" "$t" "$n"; continue
    fi
    run_py "$work/t" "$t" "$cfg_t"; rc=$?
    [ "$rc" -ne 0 ] || passed=1
  else
    # At least one test passed: `running N tests` counts ignored tests too.
    run_rs "$work/t" "$n" "the test commit"; rc=$?
    [ "$rc" -eq 0 ] && grep -qE '^test result: ok\. [1-9][0-9]* passed; 0 failed;' "$work/out" && passed=1
  fi
  if [ -n "$passed" ]; then
    echo "acceptance-check: $t (kept) passes at the test commit (expected)"
  elif env_failed "$kind" "$rc"; then
    envfail "could not run $t (kept) at the test commit $first:"; sed 's/^/  /' "$work/out" | tail -20
  else
    no "$t is declared Acceptance-Kept but fails at the test commit $first; a kept test must pass there (one that proves the change is declared Acceptance-Test):"
    sed 's/^/  /' "$work/out" | tail -20
  fi
  at_head "$kind" "$t" "$n"
done <<<"$kept_tests"

for f in "${helpers_changed[@]}"; do
  echo "acceptance-check: test helper $f changed after the test commit; the person accepts it at the merge"
done
finish
