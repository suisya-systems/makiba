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
#     test_*.py under it), run as `python3 -m pytest <path>`. Issue 2308: a Go test (*_test.go) in
#     a module (the nearest go.mod in the tree) runs as `go test -json` of its own test functions;
#     a JS/TS test (a <stem>.test.<ext> or <stem>.spec.<ext>, or a JS/TS file under __tests__) in a
#     package (the nearest package.json) runs with the Vitest or Jest its package names; each is
#     judged on the runner's JSON result for that file alone. Any other path the gate's rule takes
#     for a test (is_test) is a test this checker cannot run: refused, not approvably, in this mode,
#     left to CI under --side. A declared path with a `..` segment,
#     or one that leads outside the tree through a symbolic link (at the test commit or at HEAD; at
#     HEAD also a Python test that is no longer a file), fails, not approvably, and is not run
#     (Issue 995). See docs/acceptance-check.md;
#   - it may also declare "Acceptance-Kept: <path>" (Issue 1794): an approved edit of an existing
#     test (a target file its parent holds) that must pass at that commit and at HEAD; it counts as
#     declared for rules 2 and 4 but never as the target that must fail, so a commit that declares
#     only kept tests fails;
#   - it may also declare "Acceptance-Build: <path>" (Issue 2401): a build or dependency manifest
#     or lock file (by file name, BUILD_NAMES) that it adds or modifies as a regular file, such as
#     a new test library in Cargo.toml and Cargo.lock. Rule 2 lets it change that path; the value
#     is never a test and never run. A value that is not valid, or one in a commit that declares no
#     Acceptance-Test, fails rule 2, and so does one on a later commit. After the test commit the
#     path is protected as every path the test commit changed is;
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
# prints only the paths the test commit SHA may not change (rule 2), and each Acceptance-Build
# value rule 2 refuses, one per line, sorted: exit 0 none, 1 some, 2 usage. The merge gate in makibad runs this mode, so both judge by one rule.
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
# in a place this checker cannot classify (Issue 2272): no test target it can run (since Issue 2308
# a Go or Vitest/Jest test runs; a Ruby spec/a_spec.rb does not), or a file under tests/ outside
# tests/common/ and tests/fixtures/ that is no target, left to CI and named on the line before the
# last; helpers by place alone are still refused, and so (Issue 2379) is a declared path that is
# no test at all (not a test by the gate's rule, outside tests/), as in the main mode. A Go or JS run that could not start (no go or
# node on PATH, no runner installed) is unjudged too. makibad runs this mode before it pushes a
# head of a branch with a test commit; the main mode is unchanged.
#   bash scripts/acceptance-check.sh --classify
# reads NUL-delimited paths on stdin and prints, for each, "<path>\t<class>\t<run>\t<native>"
# (Issue 2293): the class setup (is_infra), helper (is_helper), test (is_test, the gate's rule:
# Issue 2308) or plain; the run cargo (rs_name), pytest (is_py) or no; native yes or no
# (is_native). It reads no git. tests/fixtures/test_classes.tsv is the table it and the merge gate are both checked against.
# Exit 0, 2 on usage.
#
# Names (Issue 2563, docs/acceptance-check.md, Names on a volume that ignores case): a declared path
# counts only as the tree spells it (spelled), on every volume; on a volume that ignores case, a
# tree with two paths equal but for case, or with a file found there under the name of a build file
# or of test infrastructure, is an environment failure (unlike_tree).
#
# The bash and the tools this runs with (Issue 2549, docs/acceptance-check.md, The bash it runs
# with): bash 3.2, which macOS ships, and the bash of Linux; the sed, sort, find and so on of either.
# So: no mapfile, no associative array, no case inside $( ) or <( ); "${a[@]}" only as
# ${a[@]+"${a[@]}"} (3.2 calls an empty array unbound under set -u); only options both sets of tools
# have; sort under LC_ALL=C; mktemp with its template. A tool that fails refuses: its status is
# read, and no list it cut short is taken for a whole one. tests/test_acceptance_bash32_2549.py
# holds this on Linux.
set -u
NL=$'\n'
TAB=$'\t'
tmp_file() { mktemp "${TMPDIR:-/tmp}/acceptance-check.XXXXXXXXXX"; }
# after_first: the commits of $commits (one per line) after its first.
after_first() { case $commits in *"$NL"*) printf '%s\n' "${commits#*$NL}" ;; esac; }
# with_parents <commit>: sets ids to the commit and its parents; fails when git does.
with_parents() { local l; ids=(); l=$(git rev-list --parents -n 1 "$1") && read -r -a ids <<<"$l"; }
# The declared paths, each trimmed and with empty and "." segments dropped, as the merge gate reads
# them (src/daemon/gate.rs, find_manifest): "./tests/a.rs" and "tests//a.rs" declare tests/a.rs.
# A declaration that is nothing but such segments ("." or "./") stays declared, as ".", and fails
# as no test target; it does not vanish into "nothing declared".
#   declared <sha> [key]: the values of the trailer key (Acceptance-Test when none is given).
# Fails when git or sed does, so that a declaration that cannot be read is not read as none.
# Acceptance-Kept (Issue 1794) declares an approved edit of an existing test that still passes at
# the test commit: protected like a declared test, run at the test commit and at head, never the
# proof.
declared() (
  set -o pipefail
  git log -1 --format="%(trailers:key=${2:-Acceptance-Test},valueonly)" "$1" |
    sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' -e '/^$/d' -e 's#//*#/#g' \
      -e ':a' -e 's#^\./##' -e 'ta' -e 's#/\./#/#' -e 'ta' -e 's#/\.$##' -e 's#^$#.#'
)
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
# Whether a path is a test file, the merge gate's one rule (src/daemon/gate.rs is_test, Issues 2259,
# 2278; Issue 2308 made it the checker's too): a file under a folder `tests` or `__tests__`
# anywhere; a source file (TEST_SOURCE_EXTS) under the top-level folder `test`; a `*_spec.rb` under
# a folder `spec`; or a language-native test name. tests/fixtures/test_classes.tsv holds both.
TEST_SOURCE_EXTS='js jsx ts tsx mjs cjs mts cts py go rb'
is_test() {
  case $1 in tests/* | */tests/* | __tests__/* | */__tests__/*) return 0 ;; esac
  local name=${1##*/}
  case $name in
    *.*)
      case " $TEST_SOURCE_EXTS " in *" ${name##*.} "*) case $1 in test/*) return 0 ;; esac ;; esac ;;
  esac
  case $name in *_spec.rb) case /${1%/*}/ in */spec/*) [ "${1%/*}" != "$1" ] && return 0 ;; esac ;; esac
  is_native "$1"
}
# A JavaScript or TypeScript file by its extension (NATIVE_TEST_EXTS of gate.rs).
is_js_ext() {
  case ${1##*/} in *.*) ;; *) return 1 ;; esac
  case ${1##*.} in js | jsx | ts | tsx | mjs | cjs | mts | cts) true ;; *) false ;; esac
}
dir_of() { case $1 in */*) printf '%s\n' "${1%/*}" ;; *) echo . ;; esac; }
# nearest <root> <dir> <name>: the nearest folder, <dir> or one above it inside the tree <root>,
# that holds a regular file <name> (not a link); printed relative to <root> ("." for the root).
nearest() {
  local d=$2
  while :; do
    if [ -f "$1/$d/$3" ] && [ ! -L "$1/$d/$3" ]; then printf '%s\n' "$d"; return 0; fi
    [ "$d" != . ] || return 1
    d=$(dir_of "$d")
  done
}
NO_RUNNER='no runner of this checker takes it (Cargo tests/<name>.rs or tests/<name>/main.rs, pytest tests/**/test_*.py, go test *_test.go in a module, Vitest or Jest *.test.<ext>, *.spec.<ext> or __tests__/ in a package)'
# run_class <root> <file>: how rule 3 runs a test file that is no Cargo or pytest target (Issue
# 2308), as one line: "go <module dir>" (a *_test.go in a module: the nearest go.mod),
# "js <package dir>" (a native JS/TS test name, or a JS/TS file under __tests__, in a package: the
# nearest package.json), "cannot <why>" (a test the gate's rule takes that this checker cannot
# run: a native name of another kind, or any test outside tests/), or nothing (no test of its own:
# a helper or data file under tests/, or no test at all).
run_class() {
  local d m
  d=$(dir_of "$2")
  case ${2##*/} in
    *_test.go)
      if m=$(nearest "$1" "$d" go.mod); then echo "go $m"; else echo "cannot no go.mod holds it in the tree"; fi
      return 0 ;;
  esac
  if is_js_ext "$2" && { is_native "$2" || case /$2 in */__tests__/*) true ;; *) false ;; esac; }; then
    if m=$(nearest "$1" "$d" package.json); then echo "js $m"; else echo "cannot no package.json holds it in the tree"; fi
    return 0
  fi
  if is_test "$2" && { is_native "$2" || case $2 in tests/*) false ;; *) true ;; esac; }; then
    echo "cannot $NO_RUNNER"
  fi
}
is_declared() { local p; while IFS= read -r p; do under "$1" "$p" && return 0; done <<<"$paths"; return 1; }
# The build and dependency manifests and lock files by file name (Issue 2401): the names of
# src/daemon/push.rs MANIFESTS, which a unit test there holds equal to this line.
BUILD_NAMES='Cargo.toml Cargo.lock rust-toolchain rust-toolchain.toml package.json package-lock.json yarn.lock pnpm-lock.yaml pyproject.toml requirements.txt poetry.lock uv.lock go.mod go.sum'
is_build() { case " $BUILD_NAMES " in *" ${1##*/} "*) true ;; *) false ;; esac; }
# valid_build <sha> <value> (Issue 2401): an Acceptance-Build value of the commit <sha> is valid
# when it is a plain file path (no "." or ".." segment, not absolute, no backslash, no leading
# "-"), its file name is a build manifest (is_build), and the commit leaves a regular file there
# that differs from its parent's entry (added or modified; a deletion is not).
valid_build() {
  local at before
  case /$2/ in */../* | */./* | //*) return 1 ;; esac
  case $2 in -* | *\\*) return 1 ;; esac
  is_build "$2" || return 1
  at=$(git --literal-pathspecs ls-tree --full-tree "$1" -- "$2") || return 1
  case $at in 100644\ blob\ * | 100755\ blob\ *) ;; *) return 1 ;; esac
  [ "${at#*$'\t'}" = "$2" ] || return 1
  before=$(git --literal-pathspecs ls-tree --full-tree "$1^" -- "$2") || return 1
  [ "$at" != "$before" ]
}
# A path declared Acceptance-Kept ($kept, Issue 1794): rule 4 protects it whether or not the test
# commit changed it.
is_kept() { local p; while IFS= read -r p; do [ -n "$p" ] && under "$1" "$p" && return 0; done <<<"${kept:-}"; return 1; }
# A path that is exactly one of the Acceptance-Build values ($build, Issue 2401). Rule 2 lets it
# through here; refused_in_test_commit names the value itself when it is not valid. A name git
# would quote (a tab, a newline, a quote) matches ls-tree's quoted output in valid_build nowhere,
# so such a value is refused.
is_build_value() { local p; while IFS= read -r p; do [ -n "$p" ] && [ "$1" = "$p" ] && return 0; done <<<"${build:-}"; return 1; }
# The one rule of what a test commit may change (Issue 361): a path under a path the commit
# declares, a test helper, or a build manifest it declares with Acceptance-Build (Issue 2401).
# Prints every other path the commit changes, one per line, and every Acceptance-Build value that
# is not valid (valid_build) or that stands in a commit declaring no Acceptance-Test. The merge
# gate (src/daemon/gate.rs, test_commit_refusals) runs it through --test-commit, and so do
# makibad's push and the commit-msg hook.
refused_in_test_commit() { # refused_in_test_commit <sha>; fails when git cannot list the changes
  local paths f list build b proof
  # A kept path (Acceptance-Kept, Issue 1794) is declared too.
  paths=$(declared "$1" && declared "$1" Acceptance-Kept) || return 2
  build=$(declared "$1" Acceptance-Build) || return 2
  proof=$(declared "$1") || return 2
  if [ -n "$build" ]; then
    while IFS= read -r b; do
      [ -n "$b" ] || continue
      { [ -n "$proof" ] && valid_build "$1" "$b"; } || printf '%s\n' "$b"
    done <<<"$build"
  fi
  # NUL-delimited: git would quote a name with non-ASCII bytes, a tab or a quote, and the quoted
  # form would match no declared path and no helper. Listed into a file first, so that a failed
  # git diff fails this function instead of reading as "nothing changed".
  list=$(tmp_file) || return 2
  git diff --no-renames --name-only -z "$1^" "$1" >"$list" || { rm -f "$list"; return 2; }
  while IFS= read -r -d '' f; do
    [ -n "$f" ] || continue
    is_declared "$f" || is_helper "$f" || is_build_value "$f" || printf '%s\n' "$f"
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
    # On macOS readlink adds no newline to a target that ends in one, so what it prints for the
    # name with it and for the name without it is the same (Issue 2549). The link leads to a name
    # that exists: the one of the two that does is followed, and where both do, none is.
    if [ -e "$t$NL" ] || [ -L "$t$NL" ]; then
      if [ -e "$t" ] || [ -L "$t" ]; then return 1; fi
      t=$t$NL
    fi
  done
  if [ -d "$t" ]; then phys "$t" || return 1; d=$REPLY
  else phys "$d" || return 1; d=$REPLY/${t##*/}
  fi
  under "$d" "$r"
}
# A volume may find a file under a name the tree does not hold, such as one in another case (Issue
# 2563), while the rules compare names as git holds them. ignores_case <root>: this volume finds the
# worktree's own folder ($work/t or $work/h) in another case.
ignores_case() { case $1 in */t) [ -e "${1%t}T" ] ;; */h) [ -e "${1%h}H" ] ;; *) false ;; esac; }
# spelled <root> <path>: the commit checked out at <root> holds the path, which the volume finds
# there, under exactly this name: each part of it, and of the target of each link on the way (at most
# 40), is an entry of the commit's trees, which git finds byte for byte. A link that leaves the tree
# ends the walk with 0: `inside` judges it. (`git cat-file --follow-symlinks` would not do: it knows
# no "." in a target, such as ./test_a.py, and no submodule.)
# Returns 1 when the commit does not hold it so, 2 when git fails.
spelled() {
  local rest=$2 at= part entry n=0
  while [ -n "$rest" ]; do
    part=${rest%%/*}
    case $rest in */*) rest=${rest#*/} ;; *) rest= ;; esac
    case $part in
      '' | .) continue ;;
      ..)
        [ -n "$at" ] || return 0
        case $at in */*) at=${at%/*} ;; *) at= ;; esac
        continue ;;
    esac
    entry=$(git -C "$1" --literal-pathspecs ls-tree --full-tree HEAD -- "${at:+$at/}$part") || return 2
    case $entry in
      '') return 1 ;;
      "120000 "*)
        n=$((n + 1)); [ "$n" -le 40 ] || return 1
        entry=${entry#* blob }
        entry=$(git -C "$1" cat-file blob "${entry%%$TAB*}" && printf x) || return 2
        entry=${entry%x}
        case $entry in /*) return 0 ;; esac
        rest=$entry${rest:+/$rest} ;;
      *) at=${at:+$at/}$part ;;
    esac
  done
  return 0
}
# unlike_tree <root>: on a volume that ignores case, prints why it cannot show the tree of the
# commit checked out at <root> as it is, or nothing: two paths equal but for case are one file
# there, and a tool opens a file by a name of BUILD_NAMES, INFRA_NAMES or INFRA_PREFIXES that is not
# its own. ASCII letters only. Fails when a tool does. Its lists are in $work.
unlike_tree() {
  local f l names
  git -C "$1" ls-tree --full-tree -r -t -z --name-only HEAD >"$work/names" &&
    LC_ALL=C tr 'A-Z' 'a-z' <"$work/names" >"$work/lowered" &&
    LC_ALL=C sort -z "$work/lowered" >"$work/sorted" && in_all 2 <"$work/sorted" >"$work/twice" &&
    names=$(set -o pipefail; printf '%s' "$BUILD_NAMES" | LC_ALL=C tr 'A-Z' 'a-z') || return 1
  if IFS= read -r -d '' l <"$work/twice"; then
    printf 'two of its paths are equal but for case: %s' "$l"; return 0
  fi
  while IFS= read -r -d '' f <&3 && IFS= read -r -d '' l <&4; do
    if is_infra "$f" || is_build "$f"; then continue; fi
    case " $names " in *" ${l##*/} "*) ;; *) is_infra "$l" || continue ;; esac
    printf '%s is found there under the name of a build file or of test infrastructure' "$f"; return 0
  done 3<"$work/names" 4<"$work/lowered"
}
# folder_tests <root> <declared folder> <its files, one per line>: classify's lines for the test
# files of a declared folder, the Python tests first, then (Issue 2308) every other test file that
# rule 3 runs or cannot run (find does not follow links, so each is a regular file inside the tree).
folder_tests() {
  local f r
  while IFS= read -r f; do if is_py "$f"; then echo "py $f"; fi; done <<<"$3"
  while IFS= read -r f; do
    if [ -z "$f" ] || rs_name "$f" >/dev/null || is_py "$f"; then continue; fi
    r=$(run_class "$1" "$f")
    case $r in
      '') ;;
      "cannot "*) echo "cannot $2 $f: ${r#cannot }" ;;
      *) echo "${r%% *} $f ${r#* }" ;;
    esac
  done <<<"$3"
}
# Rule 3's classification of the declared paths ($paths) as they are in the tree <root>, one line
# per result: "rs <path> <target name>", "py <path>", "go <path> <module dir>", "js <path> <package
# dir>" (Issue 2308), "cannot <declared path> <why>" (a test this checker cannot run: refused in the
# main mode, left to CI under --side; for a declared folder the declared path is the folder, and
# the why names the file), "helper <path>" or "bad <reason>". The main mode (in the test commit's
# tree) and --scope (in HEAD's) both read it, so they cannot disagree on what a test target is.
classify() { # classify <root>
  local p n r found files how
  while IFS= read -r p; do
    p=${p%/}
    if case /$p/ in */../*) true ;; *) false ;; esac; then
      echo "bad declared path $p has a .. segment"
    elif [ -e "$1/$p" ] && { spelled "$1" "$p"; how=$?; [ "$how" -ne 0 ]; }; then # Issue 2563
      if [ "$how" -eq 1 ]; then echo "bad declared path $p does not exist at the test commit"
      else echo "bad cannot read the tree for declared path $p"
      fi
    elif [ -e "$1/$p" ] && ! inside "$1" "$p"; then
      echo "bad declared path $p leads outside the tree"
    elif [ -f "$1/$p" ]; then
      if n=$(rs_name "$p"); then echo "rs $p $n"
      elif is_py "$p"; then echo "py $p"
      elif r=$(run_class "$1" "$p") && [ -n "$r" ]; then
        case $r in "cannot "*) echo "cannot $p ${r#cannot }" ;; *) echo "${r%% *} $p ${r#* }" ;; esac
      elif is_test_file "$p"; then echo "helper $p"
      else echo "bad declared path $p is not a test target"
      fi
    elif [ -d "$1/$p" ]; then
      found=
      if n=$(rs_name "$p/main.rs") && [ -f "$1/$p/main.rs" ]; then
        spelled "$1" "$p/main.rs"; how=$?
        [ "$how" -le 1 ] || { echo "bad cannot read the tree for declared path $p/main.rs"; continue; }
        if [ "$how" -eq 0 ]; then
          inside "$1" "$p/main.rs" || { echo "bad declared path $p/main.rs leads outside the tree"; continue; }
          found="rs $p $n$NL"
        fi
      fi
      # Listed whole first: a find or sort that fails refuses, it does not leave a test out.
      files=$(set -o pipefail; cd "$1" && find "$p" -type f | LC_ALL=C sort) ||
        { echo "bad cannot list the files of declared path $p"; continue; }
      found+=$(folder_tests "$1" "$p" "$files")
      if [ -n "$found" ]; then printf '%s\n' "${found%$NL}"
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
  with_parents "$head" || { echo "acceptance-check: cannot read the parents of $3" >&2; exit 2; }
  [ "${#ids[@]}" -eq 2 ] || full "the head $head is a merge or has no parent"
  # 3. it declares
  paths=$(declared "$head") || { echo "acceptance-check: cannot read the declarations of $3" >&2; exit 2; }
  [ -n "$paths" ] || full "the head $head declares no Acceptance-Test path"
  # 4. rule 2: it changes only declared paths and test helpers
  read_refused "$head" || { echo "acceptance-check: cannot list the changes of commit $3" >&2; exit 2; }
  [ -z "$refused" ] || full "the head $head also changes $(printf '%s' "$refused" | LC_ALL=C sort -u | LC_ALL=C tr '\n' ' ' | LC_ALL=C sed 's/ $//'), neither declared nor a test helper"
  # 5. rule 3: every declared path is a target or a helper at HEAD, and at least one is a target
  work=$(mktemp -d "${TMPDIR:-/tmp}/acceptance-check.XXXXXXXXXX") || exit 2
  trap 'git worktree remove --force "$work/h" >/dev/null 2>&1; rm -rf "$work"' EXIT
  git worktree add -q --detach "$work/h" "$head" >/dev/null 2>&1 || { echo "acceptance-check: git worktree add failed" >&2; exit 2; }
  out=
  while IFS= read -r line; do
    kind=${line%% *} rest=${line#* }
    case $kind in
      rs) out+="rs ${rest##* }"$'\n' ;;
      py) out+="py $rest"$'\n' ;;
      bad)
        case $rest in "cannot read the tree "*) echo "acceptance-check: $rest" >&2; exit 2 ;; esac
        full "$rest" ;;
      # Issue 2308: CI's narrowed run knows only Cargo and pytest.
      go | js) full "declared path ${rest%% *} is a $kind test, which only the full run judges" ;;
      cannot) full "declared path ${rest%% *} is not a test target this checker can run" ;;
    esac
  done < <(classify "$work/h")
  [ -n "$out" ] || full "no declared path is a test target"
  out=$(set -o pipefail; printf '%s' "$out" | awk '!seen[$0]++') || { echo "acceptance-check: cannot list the declared targets" >&2; exit 2; }
  printf '%s\n' "test-commit $head" "$out"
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
    elif is_test "$p"; then c=test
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
  local tree f rc out conf=() own=()
  out=$(tmp_file) || return 2
  git merge-tree --write-tree --name-only -z "$2" "$3" >"$out"; rc=$?
  [ "$rc" -le 1 ] || { rm -f "$out"; return 2; }
  { IFS= read -r -d '' tree; while IFS= read -r -d '' f && [ -n "$f" ]; do conf+=("$f"); done; } <"$out"
  [ -n "$tree" ] && git diff --no-renames --name-only -z "$tree" "$1" >"$out" || { rm -f "$out"; return 2; }
  while IFS= read -r -d '' f; do
    [ -z "$f" ] || one_of "$f" ${conf[@]+"${conf[@]}"} || own+=("$f")
  done <"$out"
  # With no conflict nothing of the second reading can count, so a large merge is not walked.
  git diff --no-renames --name-only -z "$2" "$1" >"$out" || { rm -f "$out"; return 2; }
  [ "${#conf[@]}" -eq 0 ] || while IFS= read -r -d '' f; do
    [ -z "$f" ] || ! one_of "$f" ${conf[@]+"${conf[@]}"} || own+=("$f")
  done <"$out"
  rm -f "$out"
  # A path is in one of the two readings only, and own_changes drops what two commits both name.
  for f in ${own[@]+"${own[@]}"}; do printf '%s\0' "$f"; done
}
one_of() { # one_of <name> <name>...: the first is one of the others
  local x=$1 y
  shift
  for y in "$@"; do [ "$x" != "$y" ] || return 0; done
  return 1
}
# in_all <n>: of the sorted NUL-delimited names on stdin, each that is there at least n times, once.
in_all() {
  local f last= k=0
  while IFS= read -r -d '' f; do
    if [ "$f" = "$last" ]; then k=$((k + 1)); else k=1; last=$f; fi
    [ "$k" -ne "$1" ] || printf '%s\0' "$f"
  done
}
own_changes() ( # the paths $commits after the first changed, NUL-delimited, sorted
  set -o pipefail
  for c in $(after_first); do
    # The parents, read on their own: a failed git, or a commit with none, fails the function
    # rather than reading as an octopus merge with nothing to list (diff review of Issue 1443).
    pl=$(git rev-list --parents -n 1 "$c") || exit 2
    ps=()
    for p in $pl; do [ "$p" = "$c" ] || ps+=("$p"); done
    [ "${#ps[@]}" -ge 1 ] || exit 2
    if [ "${#ps[@]}" -eq 1 ]; then
      git diff --no-renames --name-only -z "$c^" "$c" || exit 2
    elif [ "${#ps[@]}" -eq 2 ]; then
      merge_own "$c" "${ps[0]}" "${ps[1]}" || exit 2
    else # an octopus merge: the files it leaves different from every parent
      for p in ${ps[@]+"${ps[@]}"}; do git diff --no-renames --name-only -z "$p" "$c" || exit 2; done |
        LC_ALL=C sort -z | in_all "${#ps[@]}" || exit 2
    fi
  done | LC_ALL=C sort -zu
)
# read_in_test_commit <sha>: every path the test commit changed, into the array in_test_commit.
# Fails, adding nothing, when git cannot list them.
read_in_test_commit() {
  local f l
  l=$(tmp_file) || return 2
  git diff --no-renames --name-only -z "$1^" "$1" >"$l" || { rm -f "$l"; return 2; }
  while IFS= read -r -d '' f; do [ -z "$f" ] || in_test_commit+=("$f"); done <"$l"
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
    elif is_declared "$f" || is_kept "$f" || one_of "$f" ${in_test_commit[@]+"${in_test_commit[@]}"} || [ "$f" = scripts/acceptance-check.sh ]; then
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
  first=${commits%%$NL*}
  [ -n "$first" ] || exit 0
  # A failed git log in declared() is an error here, not "nothing declared".
  paths=$(declared "$first") || { echo "acceptance-check: cannot read the declarations of $first" >&2; exit 2; }
  kept=$(declared "$first" Acceptance-Kept) || { echo "acceptance-check: cannot read the declarations of $first" >&2; exit 2; }
  [ -n "$paths" ] || [ -n "$kept" ] || exit 0
  in_test_commit=()
  read_in_test_commit "$first" || { echo "acceptance-check: cannot list the changes of the test commit $first" >&2; exit 2; }
  list=$(tmp_file) && recs=$(tmp_file) || exit 2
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
  LC_ALL=C sort -zu "$list" | LC_ALL=C tr '\0' '\n'; exit 1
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
# Issue 2777: own=1 once a failure that is not approvable is not that of a run which printed the
# system's words for a refused act. finish says it under --side, for makibad on macOS, whose sandbox
# may be what refused.
own=0
no() { echo "acceptance-check: $*"; bad=1; other=1; own=1; }
# failed <text>: no() for a test that ran and failed; one that ran nothing, or skipped, was refused
# nothing. The test's own whole output is in the file $searched, which each run sets: $work/out
# less what the runner's tools or another test file printed there. An output that cannot be read
# holds no such words. For a Cargo run it is $work/rs-ran, made here, so that a run that is no
# failure does not need it: before "running N tests" it is Cargo and the compiler that print; with
# no such line nothing was built, and that output is all there is.
searched=
failed() {
  local was=$own
  no "$@"
  if [ -n "$side" ] && [ "$searched" = "$work/rs-ran" ]; then
    if ! LC_ALL=C sed -n '/^running [0-9][0-9]* tests\{0,1\}$/,$p' "$work/out" >"$searched"; then searched=
    elif [ ! -s "$searched" ]; then searched=$work/out
    fi
  fi
  if [ -n "$side" ] && [ -n "$searched" ] && LC_ALL=C grep -q '[Oo]peration not permitted' "$searched"; then own=$was; fi
}
# Issue 2001: under --side, a failure of the environment, not of a test, is unjudged: printed as
# no() prints it, and the last line is "ACCEPTANCE: unjudged" unless another failure was found.
# In the main mode it is no().
unjudged=0
envfail() { if [ -n "$side" ]; then echo "acceptance-check: $*"; unjudged=1; else no "$@"; fi; }
# Issue 2272: under --side, a declared or kept path in a place this checker cannot classify (not a
# Cargo or pytest target, and not a test helper by place) is unjudged and left to CI, whatever its
# language; finish names them all on the line before "ACCEPTANCE: unjudged". In the main mode
# nothing is gathered here and such a path fails as before. Issue 2379: a declared path that is no
# test at all (not a test by the gate's rule, outside tests/) is refused under --side as in the
# main mode, not left to CI.
unclassified=()
WHERE='a test place this checker knows (Cargo tests/<name>.rs or tests/<name>/main.rs, Python tests/**/test_*.py, Go *_test.go in a module, Vitest or Jest *.test.<ext>, *.spec.<ext> or __tests__/ in a package); CI judges it'
left_to_ci() { # left_to_ci <what> <path> [why]: under --side only; each path is named once
  local u
  for u in ${unclassified[@]+"${unclassified[@]}"}; do [ "$u" != "$2" ] || { unjudged=1; return 0; }; done
  unclassified+=("$2"); envfail "$1 $2 is not $WHERE${3:+ ($3)}"
}
# cannot_run <declared path> <why> (Issue 2308): a declared test this checker cannot run is
# refused in the main mode, not approvably, and left to CI under --side.
cannot_run() {
  if [ -n "$side" ]; then left_to_ci "declared path" "$1" "$2"
  else no "declared path $1 is not a test target this checker can run: $2"
  fi
}
# by_place <path>: the path is a test helper by place, or a folder at the test commit ($work/t)
# whose every file is one (tests/common, or tests holding only tests/fixtures/...): such a path is
# never left to CI, so a declaration of helpers alone is still refused.
by_place() {
  local f
  if [ -d "$work/t/$1" ] && [ ! -L "$work/t/$1" ]; then
    (cd "$work/t" && find "$1" -type f -print0) >"$work/place" || return 1
    while IFS= read -r -d '' f; do is_helper "$f" || return 1; done <"$work/place"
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
  [ "$2" -ne 0 ] && [ -z "$count" ] && ! grep -q '^error: could not compile' "$work/out"
}
approvable() { # approvable <record> <path> <text>: a failure the owner may approve for this head
  echo "acceptance-check: $3"; bad=1
  if plain "$2"; then records+=("$1"); else other=1; own=1; fi
}
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }
# carries <signed>: 0 when the head carries the approval signed at the earlier head <signed>
# (Issue 1801): walking the head's first parents down to <signed>, at most 64 steps, every commit
# is a merge whose second parent the base holds and whose tree is git's clean merge of its two
# parents, and every path of the failure set and this script has the same tree entry (mode, type,
# object) at <signed> and at the head. The same rule as the merge gate's `acceptance_carries`.
# Prints why not.
carries() {
  local signed=$1 c=$head n=0 ids merged tree r path was is
  git merge-base --is-ancestor "$signed" "$head" 2>/dev/null || { echo "it is not an ancestor of the head"; return 1; }
  while [ "$c" != "$signed" ]; do
    n=$((n + 1))
    [ "$n" -le 64 ] || { echo "more than 64 merges follow it"; return 1; }
    with_parents "$c" || { echo "the parents of $c cannot be read"; return 1; }
    [ "${#ids[@]}" -eq 3 ] || { echo "$c is not a merge"; return 1; }
    git merge-base --is-ancestor "${ids[2]}" "$base" 2>/dev/null || { echo "$c merges ${ids[2]}, which the base does not hold"; return 1; }
    merged=$(git merge-tree --write-tree "${ids[1]}" "${ids[2]}" 2>/dev/null) || { echo "$c is not a clean merge"; return 1; }
    tree=$(git rev-parse "$c^{tree}") || { echo "the tree of $c cannot be read"; return 1; }
    [ "${merged%%$NL*}" = "$tree" ] || { echo "$c is not git's clean merge of its parents"; return 1; }
    c=${ids[1]}
  done
  for r in ${records[@]+"${records[@]}"} "changed scripts/acceptance-check.sh"; do
    read -r _ path _ <<<"$r"
    was=$(git ls-tree --full-tree "$signed" -- "$path") && is=$(git ls-tree --full-tree "$head" -- "$path") \
      || { echo "$path cannot be read"; return 1; }
    [ "${was%%$TAB*}" = "${is%%$TAB*}" ] || { echo "$path differs from it"; return 1; }
  done
}
# approved: 0 when a file of $approvals holds the owner's signed approval of this run's failure set
# (4.3). The signers come from the base only. Prints why each file is not accepted.
approved() {
  local repo=${GITHUB_REPOSITORY:-} ref=${GITHUB_REF:-} pr set names r digest signers files f name text sig p expect at why
  if [ "$other" -ne 0 ] || [ "${#records[@]}" -eq 0 ]; then
    echo "acceptance-check: approvals not read: a failure is not approvable"; return 1
  fi
  plain "$repo" || { echo "acceptance-check: approvals not read: GITHUB_REPOSITORY is not set"; return 1; }
  pr=${ref#refs/pull/}; pr=${pr%/merge}
  case $ref in "refs/pull/$pr/merge") ;; *) pr= ;; esac
  case $pr in '' | *[!0-9]*) pr= ;; esac
  [ -n "$pr" ] || { echo "acceptance-check: approvals not read: GITHUB_REF is not refs/pull/<n>/merge"; return 1; }
  signers=$(tmp_file) || return 1
  if ! git show "$base:.github/acceptance-approvers" >"$signers" 2>/dev/null || [ ! -s "$signers" ]; then
    echo "acceptance-check: approvals not read: the base $base holds no .github/acceptance-approvers"; rm -f "$signers"; return 1
  fi
  set=
  names=
  for r in ${records[@]+"${records[@]}"}; do set+=$r$NL; names+="${names:+;}$r"; done
  names=${names//;/; }
  digest=$(set -o pipefail; printf '%s' "$set" | sha256) && files=$(tmp_file) && text=$(tmp_file) && sig=$(tmp_file) &&
    (set -o pipefail; find "$approvals" -mindepth 1 -maxdepth 1 -print0 | LC_ALL=C sort -z) >"$files" ||
    { echo "acceptance-check: approvals not read: a tool failed"; rm -f "$signers" "${files:-}" "${text:-}" "${sig:-}"; return 1; }
  while IFS= read -r -d '' f; do
    name=${f##*/}
    [ -f "$f" ] && [ ! -L "$f" ] || continue
    # The approval text: the lines before the first line "---"; the signature: the lines after it.
    # Issue 1801: a text that names an earlier head ($at) is judged as signed there, and accepted
    # only when the head carries it.
    if ! awk -v t="$text" -v s="$sig" 'f { print > s; next } $0 == "---" { f = 1; next } { print > t }' "$f" </dev/null ||
      ! p=$(sed -n '6s/^pending \([0-9][0-9]*\)$/\1/p' "$text") ||
      ! at=$(sed -n '4s/^head \([0-9a-f]\{40\}\)$/\1/p' "$text"); then
      echo "acceptance-check: approval $name not accepted: it cannot be read"
      : >"$text"; : >"$sig"; continue
    fi
    [ -n "$at" ] || at=$head
    expect="makiba-acceptance-approval v1${NL}repo $repo${NL}pr $pr${NL}head $at${NL}failures $digest${NL}pending $p$NL$set"
    if [ -z "$p" ]; then
      echo "acceptance-check: approval $name not accepted: not of the form makiba-acceptance-approval v1"
    elif ! printf '%s' "$expect" | cmp -s - "$text"; then
      echo "acceptance-check: approval $name not accepted: it names another repository, pull request, head or failure set"
    elif ! ssh-keygen -Y verify -f "$signers" -I makiba-owner -n makiba-acceptance-approval -s "$sig" <"$text" >/dev/null 2>&1; then
      echo "acceptance-check: approval $name not accepted: no valid signature by a key of the base's .github/acceptance-approvers"
    elif [ "$at" != "$head" ] && ! why=$(carries "$at"); then
      echo "acceptance-check: approval $name not accepted: signed at $at, which $head does not carry ($why)"
    elif [ "$at" != "$head" ]; then
      echo "acceptance-check: approved by the owner (pending $p, signed at $at, carried over clean merges of the base): $names"
      rm -f "$signers" "$files" "$text" "$sig"; return 0
    else
      echo "acceptance-check: approved by the owner (pending $p): $names"
      rm -f "$signers" "$files" "$text" "$sig"; return 0
    fi
    : >"$text"; : >"$sig"
  done <"$files"
  rm -f "$signers" "$files" "$text" "$sig"
  return 1
}
# finish: the canonical lines (4.1), the approval when asked (4.3), and the last line.
finish() {
  local r sorted left=
  if [ "$bad" -eq 0 ] && [ "$unjudged" -ne 0 ]; then
    for r in ${unclassified[@]+"${unclassified[@]}"}; do left+=" $r"; done
    [ -z "$left" ] ||
      echo "acceptance-check: not a test place this checker knows, left to CI:$left"
    echo "ACCEPTANCE: unjudged"; exit 3
  fi
  [ "$bad" -ne 0 ] || { echo "ACCEPTANCE: pass"; exit 0; }
  if [ "${#records[@]}" -gt 0 ]; then
    # Records that cannot be sorted are not approvable: the approval binds to their sorted form.
    if sorted=$(set -o pipefail; printf '%s\n' ${records[@]+"${records[@]}"} | LC_ALL=C sort -u); then
      records=()
      while IFS= read -r r; do records+=("$r"); done <<<"$sorted"
    else other=1 own=1
    fi
    for r in ${records[@]+"${records[@]}"}; do echo "acceptance-check: approvable $r"; done
  fi
  [ "$other" -eq 0 ] || echo "acceptance-check: not approvable"
  if [ -n "$side" ] && [ "$other" -ne 0 ]; then
    if [ "$own" -eq 0 ]; then echo "acceptance-check: each failure met a refused operation"
    else echo "acceptance-check: a failure met no refused operation"
    fi
  fi
  if [ -n "$approvals" ] && approved; then echo "ACCEPTANCE: pass"; exit 0; fi
  echo "ACCEPTANCE: fail"; exit 1
}
base=$(git rev-parse --verify "$1^{commit}" 2>/dev/null) || { echo "acceptance-check: unknown base $1" >&2; exit 2; }

commits=$(git rev-list --reverse --first-parent "$head" --not "$1") || { echo "acceptance-check: cannot list the commits of $2" >&2; exit 2; }
first=${commits%%$NL*}
# read_declared <sha> [key]: declared's answer in $got. What cannot be read is not "nothing
# declared", which would end in ACCEPTANCE: none: the check stops with an error instead.
read_declared() { got=$(declared "$@") || { echo "acceptance-check: cannot read the declarations of $1" >&2; exit 2; }; }
paths= kept= builds=
if [ -n "$first" ]; then
  read_declared "$first"; paths=$got
  read_declared "$first" Acceptance-Kept; kept=$got
  # Issue 2401: the build manifests the test commit declares it may change.
  read_declared "$first" Acceptance-Build; builds=$got
fi
for c in $(after_first); do
  for key in Acceptance-Test Acceptance-Kept Acceptance-Build; do
    read_declared "$c" "$key"
    [ -z "$got" ] || no "commit $c declares $key but is not the first commit of the branch"
  done
done
# A kept test is never the proof (Issue 1794): with no Acceptance-Test path, nothing proves the change.
if [ -z "$paths" ] && [ -n "$kept" ]; then
  no "test commit $first declares only Acceptance-Kept ($(echo $kept)); at least one Acceptance-Test must fail at the test commit"
  finish
fi
# Issue 2401: a build manifest is declared only beside the test it is for.
if [ -z "$paths" ] && [ -n "$builds" ]; then
  no "commit $first declares Acceptance-Build ($(echo $builds)) and no Acceptance-Test; a build manifest is declared only in the test commit, beside its Acceptance-Test"
  finish
fi
if [ -z "$paths" ]; then
  [ "$bad" -eq 0 ] || finish
  echo "acceptance-check: no Acceptance-Test trailer on the first commit; nothing to check"
  echo "ACCEPTANCE: none"; exit 0
fi
echo "acceptance-check: test commit $first declares: $(echo $paths)"
[ -z "$kept" ] || echo "acceptance-check: test commit $first declares as kept: $(echo $kept)"
[ -z "$builds" ] || echo "acceptance-check: test commit $first declares as build: $(echo $builds)"
with_parents "$first" || no "cannot read the parents of the test commit $first"
[ "${#ids[@]}" -eq 2 ] || no "test commit $first is a merge; no join commit may come before or at the test commit"

# 1. the test commit changes only declared paths, test helpers and declared build manifests
if read_refused "$first"; then
  [ -z "$refused" ] || while IFS= read -r f; do
    build=$builds
    if is_build_value "$f"; then
      no "test commit declares Acceptance-Build $f, which is not a build manifest ($BUILD_NAMES) that it adds or modifies as a regular file"
    else
      no "test commit changes $f, which is neither declared nor a test helper"
    fi
  done < <(printf '%s' "$refused")
else
  no "cannot list the changes of the test commit $first"
fi

# 2. protected paths unchanged by the branch's own commits after the test commit (own_changes and
# rule4_records, above). A merge may bring in only the base: a side branch's own commits are off the first-parent line.
for c in $(after_first); do
  pl=$(git rev-list --parents -n 1 "$c") || no "cannot read the parents of commit $c"
  read -r _ _ pl <<<"$pl"
  for p in $pl; do
    git merge-base --is-ancestor "$p" "$1" || no "merge $c brings in $p, which is not in the base"
  done
done
# Rule 4 (Issue 514): protected are the declared paths, every path the test commit changed,
# .github/, this script, the test infrastructure by file name at any depth (Issue 576) and every
# other file under tests/ that is not a test target; a test helper by place that the test commit
# left alone may change, be added or be deleted, and is named before the last line (the person
# accepts it at the merge).
in_test_commit=()
helpers_changed=()
list=$(tmp_file) && recs=$(tmp_file) || exit 2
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
  top= # a bare repository has no checkout to compare with
  in_tree=$(git rev-parse --is-inside-work-tree 2>/dev/null) &&
    { [ "$in_tree" != true ] || { top=$(git rev-parse --show-toplevel 2>/dev/null) && top=$(cd -P "$top" && pwd -P); }; } ||
    { envfail "cannot read the checkout's folder"; finish; }
  if [ -n "$top" ] && ! tmp_root "$top" >/dev/null; then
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
  d=${d%/*}; [ -n "$d" ] || d=/
  [ -n "$cargo_home" ] && [ "$d/.cargo" = "$cargo_home" ] && continue
  for f in "$d/.cargo/config" "$d/.cargo/config.toml"; do
    [ -e "$f" ] || continue
    envfail "$f lies above the work folder $work; Cargo would read it in the builds of both the test commit and head, so a config outside them could shape the test commit's build"
    finish
  done
done
git worktree add -q --detach "$work/t" "$first" && git worktree add -q --detach "$work/h" "$head" \
  || { envfail "git worktree add failed"; finish; }
# Issue 2563: where this volume ignores case and so cannot show one of the two trees as it is, a
# test's result there says nothing about it: nothing is classified or run (under --side, CI judges).
for d in t h; do
  ignores_case "$work/$d" || continue
  if [ "$d" = t ]; then f="the test commit $first"; else f="head $head"; fi
  why=$(unlike_tree "$work/$d") || why="its names cannot be read"
  [ -z "$why" ] ||
    { envfail "the tree of $f is not judged on this volume, which ignores case: $why"; finish; }
done
# Each test is "py <path>" or "rs <path> <target name>".
tests=
while IFS= read -r line; do
  kind=${line%% *} rest=${line#* }
  case $kind in
    rs | py | go | js) tests+=$line$NL ;;
    cannot) cannot_run "${rest%% *}" "${rest#* }" ;;
    helper)
      # Issue 2272: under --side, a file under tests/ that is no target and not a helper by place
      # (a Go tests/e2e_test.go) is a test this checker cannot run.
      if [ -n "$side" ] && ! by_place "$rest"; then left_to_ci "declared path" "$rest"
      else echo "acceptance-check: $rest is a declared test helper (protected, not run)"
      fi ;;
    # Issue 2379: "declared path <p> is not a test target" is a path no rule of the gate takes for
    # a test, outside tests/ (a unit-test module src/a/tests.rs). The tree alone decides it, and CI
    # refuses it, so under --side it is refused too, never left to CI.
    bad) no "$rest" ;;
  esac
done < <(classify "$work/t")
tests=${tests%$NL}
# Under --side a declaration whose paths include one left to CI is unjudged, not refused, for
# lacking a target; helpers by place alone are still refused.
[ -n "$tests" ] || [ "${#unclassified[@]}" -gt 0 ] ||
  no "no declared path is a test target; declare at least one that fails at the test commit"
# The kept tests (Issue 1794), classified after the guard above, so a kept target never stands in
# for the proof: each an existing test file (the test commit's parent holds it) that is a test
# target at the test commit, and not also declared Acceptance-Test. Lines as in $tests.
one_line() { case $1 in *"$NL"*) false ;; *) true ;; esac; }
kept_tests=
proof_paths=$paths
while IFS= read -r p; do
  [ -n "$p" ] || continue
  p=${p%/}
  both=
  while IFS= read -r q; do [ "${q%/}" != "$p" ] || both=1; done <<<"$proof_paths"
  if [ -n "$both" ]; then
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
      # Issue 2308: a test this checker cannot run (one line: a file).
      "cannot $p "*) ! one_line "$line" || other_place=1 ;;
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
  elif [ "$kind" = cannot ] && one_line "$line"; then
    no "kept path $p is not a test target this checker can run: ${rest#* }"
  elif { [ "$kind" != rs ] && [ "$kind" != py ] && [ "$kind" != go ] && [ "$kind" != js ]; } ||
    ! one_line "$line" ||
    [ ! -f "$work/t/$p" ] || [ -L "$work/t/$p" ]; then
    no "kept path $p is not a test target file at the test commit $first"
  elif ! git cat-file -e "$first^:$p" 2>/dev/null; then
    no "kept path $p is not an existing test: the parent of the test commit $first does not hold it"
  else
    kept_tests+=$line$NL
  fi
done <<<"$kept"
paths=$proof_paths
kept_tests=${kept_tests%$NL}

# Each worktree builds into its own target/, whatever the environment or a cargo config file says:
# one folder shared by the two worktrees (or by two runs) lets cargo reuse a build made from the
# other's sources (Issue #232). Python tests get no target folder from the checker at all.
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR
run_rs() { # run_rs <tree> <name> <where>: output in $work/out, Cargo's exit status returned
  echo "acceptance-check: building $2 at $3 in target folder $1/target"
  if [ -z "$side" ]; then
    (cd "$1" && export CARGO_TERM_COLOR=never CARGO_TARGET_DIR="$1/target" CARGO_BUILD_BUILD_DIR="$1/target" &&
      cargo fetch --locked && cargo test --locked --test "$2") </dev/null >"$work/out" 2>&1
  else
    # Issue 2777: what a fetch that succeeded printed is dropped: it is not what the test did. The
    # run appends, so that the test's output then starts at the file's start.
    : >"$work/out"; searched=$work/rs-ran
    (cd "$1" && export CARGO_TERM_COLOR=never CARGO_TARGET_DIR="$1/target" CARGO_BUILD_BUILD_DIR="$1/target" &&
      cargo fetch --locked && : >"$work/out" && cargo test --locked --test "$2") </dev/null >>"$work/out" 2>&1
  fi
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
  [ -n "$f" ] && f=$(cd -P "${f%/*}/" 2>/dev/null && pwd -P)/${f##*/} && under "$f" "$1"
}
run_py() { # run_py <tree> <test path> <config file or empty>: output in $work/out, pytest's exit status returned
  searched=$work/out
  if own_config "$1" "$3"; then
    (cd "$1" && python3 -m pytest -q -p no:cacheprovider --confcutdir="$1" "$2") </dev/null >"$work/out" 2>&1
  else
    (cd "$1" && python3 -m pytest -q -p no:cacheprovider --confcutdir="$1" -c "$work/empty-pytest.ini" --rootdir="$1" "$2") </dev/null >"$work/out" 2>&1
  fi
}
cannot_ask() { envfail "cannot ask pytest which config file $1 uses at $2: $(tail -1 "$work/py-err")"; }
# Issue 2777: under --side an empty line ends it, so that a last line with no newline does not take
# the checker's next line into itself.
tail_out() {
  LC_ALL=C sed 's/^/  /' "$work/out" | LC_ALL=C tail -20
  [ -z "$side" ] || echo
}
# Go and JS/TS tests (Issue 2308). lang_run <tree> <go|js> <path> <dir> runs the declared test
# <path> of <tree> from its module or package folder <dir> and judges it on the runner's structured
# result for that file alone, never on its exit status or on another file it ran. It sets res to
# "env <why>" (the runner could not start), "cannot <why>" (the project names no runner this
# checker knows), "absent" (none of the file's tests ran), "broken" (a demonstrated build or load
# failure), "notrun <test>" (one of its tests did not run while others did) or
# "counts <passed> <failed> <skipped>"; rc to the runner's exit status, runner to its name, and
# puts its output in $work/out.
lang_run() { if [ "$2" = go ]; then go_run "$1" "$3" "$4"; else js_run "$1" "$3" "$4"; fi; }
# The Go test lister, built once per run (go_lister): `golist tests <file>` prints the file's test
# functions by go test's own rule (cmd/go/internal/load/test.go: no receiver, a name Test or Test
# and a rune that is not lower case, no type parameters, no results, one parameter of type *T or
# *X.T), read with go/parser; `golist events <name>...` reads `go test -json` events on stdin and
# prints "build failed" (a build-fail event, a FailedBuild field, or package output saying
# "[build failed]" or "[setup failed]") or one line "<name> <pass|fail|skip|notrun>" per name
# (a test that started with no final action failed). It builds in its own module in the work
# folder, so no go.mod of the checkout above it is read; every go call has GOWORK=off.
golist=
go_lister() {
  [ -z "$golist" ] || return 0
  mkdir -p "$work/golist-src" && printf 'module golist\n\ngo 1.18\n' >"$work/golist-src/go.mod" || return 1
  cat >"$work/golist-src/main.go" <<'GO' || return 1
package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"strings"
	"unicode"
	"unicode/utf8"
)

func isTestName(name string) bool {
	if !strings.HasPrefix(name, "Test") {
		return false
	}
	if len(name) == len("Test") {
		return true
	}
	r, _ := utf8.DecodeRuneInString(name[len("Test"):])
	return !unicode.IsLower(r)
}

func isTestFunc(fn *ast.FuncDecl) bool {
	t := fn.Type
	if t.Results != nil && len(t.Results.List) > 0 {
		return false
	}
	if t.TypeParams != nil && len(t.TypeParams.List) > 0 {
		return false
	}
	if t.Params == nil || len(t.Params.List) != 1 || len(t.Params.List[0].Names) > 1 {
		return false
	}
	ptr, ok := t.Params.List[0].Type.(*ast.StarExpr)
	if !ok {
		return false
	}
	switch x := ptr.X.(type) {
	case *ast.Ident:
		return x.Name == "T"
	case *ast.SelectorExpr:
		return x.Sel.Name == "T"
	}
	return false
}

func tests(path string) int {
	f, err := parser.ParseFile(token.NewFileSet(), path, nil, parser.SkipObjectResolution)
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
	for _, d := range f.Decls {
		fn, ok := d.(*ast.FuncDecl)
		if !ok || fn.Recv != nil || !isTestName(fn.Name.Name) || !isTestFunc(fn) {
			continue
		}
		fmt.Println(fn.Name.Name)
	}
	return 0
}

type event struct {
	Action      string
	Test        string
	Output      string
	FailedBuild string
}

func events(names []string) int {
	ran := map[string]bool{}
	final := map[string]string{}
	subSkip := map[string]bool{}
	broken := false
	sc := bufio.NewScanner(os.Stdin)
	sc.Buffer(make([]byte, 1024*1024), 64*1024*1024)
	for sc.Scan() {
		var e event
		if json.Unmarshal(sc.Bytes(), &e) != nil {
			continue
		}
		if e.Action == "build-fail" || e.FailedBuild != "" {
			broken = true
		}
		if e.Test == "" && e.Action == "output" &&
			(strings.Contains(e.Output, "[build failed]") || strings.Contains(e.Output, "[setup failed]")) {
			broken = true
		}
		if e.Test == "" {
			continue
		}
		// A subtest counts under its top-level test: one skipped is a skipped test of it, even
		// when the test itself passes.
		if i := strings.Index(e.Test, "/"); i >= 0 {
			if e.Action == "skip" {
				subSkip[e.Test[:i]] = true
			}
			continue
		}
		switch e.Action {
		case "run":
			ran[e.Test] = true
		case "pass", "fail", "skip":
			final[e.Test] = e.Action
		}
	}
	if err := sc.Err(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
	if broken {
		fmt.Println("build failed")
		return 0
	}
	for _, n := range names {
		a := "notrun"
		if ran[n] {
			a = "fail"
			if f, ok := final[n]; ok {
				a = f
			}
			if a == "pass" && subSkip[n] {
				a = "skip"
			}
		}
		fmt.Println(n, a)
	}
	return 0
}

func main() {
	if len(os.Args) == 3 && os.Args[1] == "tests" {
		os.Exit(tests(os.Args[2]))
	}
	if len(os.Args) >= 2 && os.Args[1] == "events" {
		os.Exit(events(os.Args[2:]))
	}
	fmt.Fprintln(os.Stderr, "usage: golist tests FILE | golist events NAME...")
	os.Exit(2)
}
GO
  (cd "$work/golist-src" && GOWORK=off go build -o "$work/golist" .) </dev/null >"$work/golist-build" 2>&1 || return 1
  golist=$work/golist
}
notrun_failed=0 # beside a res of "notrun <name>": how many of the file's tests failed
go_run() { # go_run <tree> <path> <module dir>
  local names st n a p=0 f=0 s=0 nr=0 total=0 first_nr= rel pkg nl=() any=
  runner="go test"; rc=0; : >"$work/out"; searched=$work/out
  command -v go >/dev/null 2>&1 || { res="env go is not on PATH"; return; }
  go_lister || { res="env the checker's Go test lister did not build: $(tail -1 "$work/golist-build" 2>/dev/null)"; return; }
  # A file go/parser cannot read does not build either.
  names=$("$golist" tests "$1/$2" </dev/null 2>"$work/out") || { res=broken; return; }
  while IFS= read -r n; do
    [ -z "$n" ] || { nl+=("$n"); any+="${any:+|}$n"; }
  done <<<"$names"
  [ "${#nl[@]}" -gt 0 ] || { res="counts 0 0 0"; return; }
  rel=$(dir_of "$2")
  if [ "$rel" = "$3" ]; then pkg=.; elif [ "$3" = . ]; then pkg=./$rel; else pkg=./${rel#"$3"/}; fi
  (cd "$1/$3" && GOWORK=off go test -json -count=1 -run "^($any)\$" "$pkg") </dev/null \
    >"$work/go-events" 2>"$work/out"; rc=$?
  st=$("$golist" events ${nl[@]+"${nl[@]}"} <"$work/go-events" 2>>"$work/out") || { res="env the checker's Go test lister could not read go test's events"; return; }
  cat "$work/go-events" >>"$work/out"
  [ "$st" != "build failed" ] || { res=broken; return; }
  searched=$work/go-events # what the tests printed; the rest is the go command's own
  while read -r n a; do
    [ -n "$n" ] || continue
    total=$((total + 1))
    case $a in
      pass) p=$((p + 1)) ;;
      fail) f=$((f + 1)) ;;
      skip) s=$((s + 1)) ;;
      *) nr=$((nr + 1)); [ -n "$first_nr" ] || first_nr=$n ;;
    esac
  done <<<"$st"
  if [ "$total" -eq 0 ] || [ "$nr" -eq "$total" ]; then res=absent
  elif [ "$nr" -gt 0 ]; then res="notrun $first_nr"; notrun_failed=$f
  else res="counts $p $f $s"
  fi
}
# js_bin <tree> <dir> <runner>: node_modules/.bin/<runner> in <dir> or the nearest folder above it
# inside the tree.
js_bin() {
  local d=$2
  while :; do
    if [ -x "$1/$d/node_modules/.bin/$3" ]; then printf '%s\n' "$1/$d/node_modules/.bin/$3"; return 0; fi
    [ "$d" != . ] || return 1
    d=$(dir_of "$d")
  done
}
npm_done=() # the folders npm ci was run in
js_run() { # js_run <tree> <path> <package dir>
  local choice bin lock rel v= j= report=$work/js-report.json
  runner=js; rc=0; : >"$work/out"; searched=$work/out
  # The runner the package names among its dependencies. The JSON is read with python3, which the
  # checker needs anyway, so which runner a package names, and that it names none, is judged also
  # where node is missing; node is needed only to run the runner.
  choice=$(python3 -I -c '
import json, sys
with open(sys.argv[1], encoding="utf-8") as f:
    p = json.load(f, parse_constant=lambda c: (_ for _ in ()).throw(ValueError(c)))
d = {}
for k in ("dependencies", "devDependencies"):
    if isinstance(p.get(k), dict):
        d.update(p[k])
v, j = "vitest" in d, "jest" in d
print("both" if v and j else "vitest" if v else "jest" if j else "neither")
' "$1/$3/package.json" </dev/null 2>>"$work/out") || { res="cannot its package.json ($3/package.json) cannot be read"; return; }
  if [ "$choice" = neither ]; then
    compgen -G "$1/$3/vitest.config.*" >/dev/null && v=1
    compgen -G "$1/$3/jest.config.*" >/dev/null && j=1
    if [ -n "$v" ] && [ -n "$j" ]; then choice=both
    elif [ -n "$v" ]; then choice=vitest
    elif [ -n "$j" ]; then choice=jest
    fi
  fi
  case $choice in
    vitest | jest) runner=$choice ;;
    both) res="cannot package.json names both vitest and jest"; return ;;
    *) res="cannot package.json names neither vitest nor jest"; return ;;
  esac
  command -v node >/dev/null 2>&1 || { res="env node is not on PATH"; return; }
  if ! bin=$(js_bin "$1" "$3" "$runner"); then
    lock=$(nearest "$1" "$3" package-lock.json) ||
      { res="env no node_modules/.bin/$runner and no package-lock.json to install it from"; return; }
    if ! one_of "$1/$lock" ${npm_done[@]+"${npm_done[@]}"}; then
      npm_done+=("$1/$lock")
      (cd "$1/$lock" && npm ci) </dev/null >>"$work/out" 2>&1 || { res="env no node_modules/.bin/$runner and npm ci failed in $lock"; return; }
      # Issue 2777: what an install printed is not what the test did.
      [ -z "$side" ] || : >"$work/out"
    fi
    bin=$(js_bin "$1" "$3" "$runner") || { res="env no node_modules/.bin/$runner after npm ci in $lock"; return; }
  fi
  if [ "$3" = . ]; then rel=$2; else rel=${2#"$3"/}; fi
  rm -f "$report" "$work/js-own"
  if [ "$runner" = vitest ]; then
    (cd "$1/$3" && CI=1 NO_COLOR=1 FORCE_COLOR=0 "$bin" run --reporter=json --outputFile="$report" "$rel") </dev/null >>"$work/out" 2>&1; rc=$?
  else
    (cd "$1/$3" && CI=1 NO_COLOR=1 FORCE_COLOR=0 "$bin" --ci --json --outputFile="$report" --runTestsByPath "$rel") </dev/null >>"$work/out" 2>&1; rc=$?
  fi
  [ -f "$report" ] || { res=absent; return; }
  # Only the report's entries for the declared file count, every one of them (a runner of several
  # projects reports a file once per project that takes it); any other entry is ignored.
  res=$(python3 -I -c '
import json, os, sys
want = os.path.realpath(sys.argv[2])
try:
    with open(sys.argv[1], encoding="utf-8") as f:
        r = json.load(f, parse_constant=lambda c: (_ for _ in ()).throw(ValueError(c)))
except (OSError, ValueError):
    print("absent")
    sys.exit(0)
results = r.get("testResults") if isinstance(r, dict) else None
results = results if isinstance(results, list) else []
mine = [e for e in results
        if isinstance(e, dict) and isinstance(e.get("name"), str) and os.path.realpath(e["name"]) == want]
if not mine:
    print("absent")
    sys.exit(0)
p = f = s = 0
broken = False
for e in mine:
    a = e.get("assertionResults")
    ef = 0
    for x in a if isinstance(a, list) else []:
        st = x.get("status") if isinstance(x, dict) else None
        if st == "passed":
            p += 1
        elif st == "failed":
            f += 1
            ef += 1
        else:
            s += 1
    if e.get("status") == "failed" and ef == 0:
        broken = True
print("broken" if broken else "counts %d %d %d" % (p, f, s))
# Issue 2777: the error of a failed test may be in the report alone. The words are those of failed().
# When the runner took another file too, no line it printed says which file it is of: then what the
# report says of the declared file is all that is searched (js-own).
if sys.argv[3]:
    met = any(w + "peration not permitted" in json.dumps(mine) for w in "Oo")
    said = "Operation not permitted (in the JSON report of the runner)\n" if met else ""
    sys.stderr.write(said)
    if len(mine) != len(results):
        with open(sys.argv[4], "w", encoding="utf-8") as f:
            f.write(said)
' "$report" "$1/$2" "$side" "$work/js-own" </dev/null 2>>"$work/out") || res=absent
  [ ! -f "$work/js-own" ] || searched=$work/js-own
}
# judge_tc <path>: judges $res at the test commit; returns 1 when the path cannot be run here at
# all (nothing is then run at head).
judge_tc() {
  local t=$1 w="the test commit $first" p f s
  case $res in
    "env "*) envfail "could not run $t at $w: ${res#env }"; tail_out ;;
    "cannot "*) cannot_run "$t" "${res#cannot }"; return 1 ;;
    absent)
      if [ -n "$side" ] && [ "$rc" -ne 0 ]; then
        envfail "could not run $t at $w: $runner exited $rc and reported nothing for it"; tail_out
      else
        no "$t was not run by $runner at $w; it must fail before the fix"; tail_out
      fi ;;
    "notrun "*) lang_no "${res#notrun } of $t was not run by $runner at $w" ;;
    broken) echo "acceptance-check: $t fails at the test commit (expected)" ;;
    *)
      read -r _ p f s <<<"$res"
      if [ "$f" -gt 0 ]; then echo "acceptance-check: $t fails at the test commit (expected)"
      elif [ $((p + s)) -eq 0 ]; then no "$t runs no test at $w; it must fail before the fix"
      elif [ "$s" -gt 0 ]; then no "$t skips a test at $w; it must fail before the fix"
      else no "$t passes at $w; it must fail before the fix"
      fi ;;
  esac
  return 0
}
# judge_head <path>: judges $res at head.
judge_head() {
  local t=$1 w="head $head" p f s
  case $res in
    "env "*) envfail "could not run $t at $w: ${res#env }"; tail_out ;;
    "cannot "*) cannot_run "$t" "${res#cannot }" ;;
    absent)
      if [ -n "$side" ] && [ "$rc" -ne 0 ]; then
        envfail "could not run $t at $w: $runner exited $rc and reported nothing for it"; tail_out
      else
        no "$t was not run by $runner at $w"; tail_out
      fi ;;
    "notrun "*) lang_no "${res#notrun } of $t was not run by $runner at $w" ;;
    broken) failed "$t fails at $w: it does not build or load:"; tail_out ;;
    *)
      read -r _ p f s <<<"$res"
      if [ "$f" -gt 0 ]; then failed "$t fails at $w:"; tail_out
      elif [ $((p + s)) -eq 0 ]; then no "$t runs no test at $w"
      elif [ "$s" -gt 0 ]; then no "$t skips a test at $w"
      else echo "acceptance-check: $t passes at head"
      fi ;;
  esac
}
# lang_no <text>: failed() when $res holds a test that ran and failed, or that did not build or
# load; no() when no test failed.
lang_no() {
  local f=0
  case $res in
    broken) f=1 ;;
    "notrun "*) f=$notrun_failed ;;
    "counts "*) read -r _ _ f _ <<<"$res" ;;
  esac
  if [ "$f" -gt 0 ]; then failed "$@"; else no "$@"; fi
}
# kept_passes: $res is a kept test's pass at the test commit (at least one test, all passed).
kept_passes() {
  local p f s
  case $res in "counts "*) ;; *) return 1 ;; esac
  read -r _ p f s <<<"$res"
  [ "$p" -gt 0 ] && [ "$f" -eq 0 ] && [ "$s" -eq 0 ]
}
# leaves <tree>: each declared test of $tests (classified at the test commit) that, in <tree>, is
# handed to its runner from outside the tree, one line "<path> <reason>": a Python test that leads
# outside it or is no longer a regular file (pytest would collect a folder through its links), a
# Cargo target whose source (tests/<name>.rs or tests/<name>/main.rs, whichever exists) leads
# outside it; and (Issue 2563) either that the volume finds there, but the commit does not hold
# under that name. Nothing is run in a tree where one does.
leaves() {
  local kind t n f found held
  while read -r kind t n; do
    [ -n "$kind" ] || continue
    if [ "$kind" = py ] || [ "$kind" = go ] || [ "$kind" = js ]; then
      if [ -e "$1/$t" ] && ! spelled "$1" "$t"; then echo "$t is not spelled so in the tree"
      elif [ -e "$1/$t" ] && ! inside "$1" "$t"; then echo "$t leads outside the tree"
      elif [ -e "$1/$t" ] && [ ! -f "$1/$t" ]; then echo "$t is not a file"
      fi
      continue
    fi
    found= held=
    for f in "tests/$n.rs" "tests/$n/main.rs"; do
      [ -e "$1/$f" ] || continue
      found=1
      if spelled "$1" "$f"; then held=1; else continue; fi
      inside "$1" "$f" || echo "$f leads outside the tree"
    done
    if [ -n "$found" ] && [ -z "$held" ]; then echo "$t is not spelled so in the tree"; fi
  done <<<"$tests$NL$kept_tests" # the kept tests too (Issue 1794)
}
# Under --side test-commit nothing is run at head, which is the test commit itself (Issue 2001).
if [ "$side" != test-commit ]; then
  left=$(leaves "$work/h")
  if [ -n "$left" ]; then
    while IFS= read -r f; do no "declared path $f at head $head"; done <<<"$left"
    finish
  fi
fi
# read_rs <path> <where>: sets count and res to the first `running N tests` count and the first
# `test result:` line of Cargo's output, each empty when there is none. A tool that fails makes the
# run unreadable, whatever it printed: the check fails and so does this.
count=
read_rs() {
  res=
  if count=$(LC_ALL=C sed -n 's/^running \([0-9][0-9]*\) tests\{0,1\}$/\1/p' "$work/out") &&
    { res=$(grep '^test result: ' "$work/out") || [ $? -eq 1 ]; }; then
    count=${count%%"$NL"*} res=${res%%"$NL"*}
    return 0
  fi
  envfail "could not read what Cargo printed for $1 at $2:"; tail_out
  return 1
}
# at_head <kind> <path> <target name>: a declared or kept test must pass at head.
at_head() {
  local kind=$1 t=$2 n=$3 rc res
  [ "$side" != test-commit ] || return 0
  if [ "$kind" = go ] || [ "$kind" = js ]; then # Issue 2308
    lang_run "$work/h" "$kind" "$t" "$n"
    judge_head "$t"
    return 0
  fi
  if [ "$kind" = py ]; then
    if ! cfg_h=$(py_found "$work/h" "$t"); then
      cannot_ask "$t" "head $head"
      return 0
    fi
    run_py "$work/h" "$t" "$cfg_h"; rc=$?
    if [ "$rc" -eq 0 ]; then
      echo "acceptance-check: $t passes at head"
    elif env_failed py "$rc"; then
      envfail "could not run $t at head $head:"; tail_out
    elif [ "$rc" -eq 5 ]; then # it collected no test
      no "$t fails at head $head:"; tail_out
    else
      failed "$t fails at head $head:"; tail_out
    fi
    return 0
  fi
  run_rs "$work/h" "$n" head; rc=$?
  read_rs "$t" "head $head" || return 0
  if [ "$rc" -ne 0 ] && env_failed rs "$rc"; then
    envfail "could not run $t at head $head:"; tail_out
  elif [ "$rc" -ne 0 ]; then
    failed "$t fails at head $head:"; tail_out
  elif [ "$count" = 0 ] || [ -z "$res" ]; then
    no "$t runs no test at head $head"
  elif [ "${res#*; 0 ignored;}" = "$res" ]; then
    # Approvable only when at least one test passed: a target whose every test is ignored runs no
    # test at head, which keeps the lift.
    if printf '%s\n' "$res" | grep -qE '^test result: ok\. [1-9][0-9]* passed; 0 failed; [1-9][0-9]* ignored;'; then
      ignored=${res%% ignored;*}
      approvable "ignored $t ${ignored##* }" "$t" "$t ignores a test at head $head: $res"
    else
      no "$t ignores a test at head $head: $res"
    fi
  elif printf '%s\n' "$res" | grep -qE '^test result: ok\. [1-9][0-9]* passed; 0 failed; 0 ignored;'; then
    echo "acceptance-check: $t passes at head"
  else
    no "$t does not pass at head $head: $res"
  fi
}
# The two loops below read the tests from their standard input. Each program they start gets an empty
# one: a test that reads its input would take the tests after it off the list. $judged holds the
# lines the loops took, and is held against the list after them.
judged=
while IFS= read -r line; do
  [ -n "$line" ] || continue
  judged+=$line$NL
  read -r kind t n <<<"$line"
  # Under --side head nothing is run at the test commit (Issue 2001).
  if [ "$side" = head ]; then
    at_head "$kind" "$t" "$n"
    continue
  fi
  if [ "$kind" = go ] || [ "$kind" = js ]; then # Issue 2308
    lang_run "$work/t" "$kind" "$t" "$n"
    judge_tc "$t" && at_head "$kind" "$t" "$n"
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
            envfail "could not run $t at the test commit $first:"; tail_out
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
  read_rs "$t" "the test commit $first" || { at_head "$kind" "$t" "$n"; continue; }
  grep -qF "error: could not compile \`makiba\` (test \"$n\")" "$work/out"; found=$?
  if [ "$found" -gt 1 ]; then
    envfail "could not read what Cargo printed for $t at the test commit $first:"; tail_out
  elif [ "$found" -eq 0 ]; then
    echo "acceptance-check: $t does not compile at the test commit (expected: counts as failing)"
  elif [ "$count" = 0 ]; then
    no "$t runs no test at the test commit $first; it must fail before the fix"
  elif [ "$rc" -eq 0 ]; then
    no "$t passes at the test commit $first; it must fail before the fix"
  elif [ -n "$count" ]; then
    echo "acceptance-check: $t fails at the test commit (expected)"
  elif env_failed rs "$rc"; then
    envfail "could not run $t at the test commit $first:"; tail_out
  else
    failed "could not run $t at the test commit $first:"; tail_out
  fi
  at_head "$kind" "$t" "$n"
done <<<"$tests"
# The kept tests (Issue 1794): each passes at the test commit and is judged at head as above.
while IFS= read -r line; do
  [ -n "$line" ] || continue
  judged+=$line$NL
  read -r kind t n <<<"$line"
  if [ "$side" = head ]; then
    at_head "$kind" "$t" "$n"
    continue
  fi
  passed=
  if [ "$kind" = go ] || [ "$kind" = js ]; then # Issue 2308
    lang_run "$work/t" "$kind" "$t" "$n"
    case $res in
      "env "*) envfail "could not run $t (kept) at the test commit $first: ${res#env }"; tail_out ;;
      "cannot "*) cannot_run "$t" "${res#cannot }"; continue ;;
      *)
        if kept_passes; then
          echo "acceptance-check: $t (kept) passes at the test commit (expected)"
        else
          lang_no "$t is declared Acceptance-Kept but does not pass at the test commit $first ($res); a kept test must pass there (one that proves the change is declared Acceptance-Test):"
          tail_out
        fi ;;
    esac
    at_head "$kind" "$t" "$n"
    continue
  fi
  if [ "$kind" = py ]; then
    if ! cfg_t=$(py_found "$work/t" "$t"); then
      cannot_ask "$t" "the test commit $first"; at_head "$kind" "$t" "$n"; continue
    fi
    run_py "$work/t" "$t" "$cfg_t"; rc=$?
    [ "$rc" -ne 0 ] || passed=1
  else
    # At least one test passed: `running N tests` counts ignored tests too.
    run_rs "$work/t" "$n" "the test commit"; rc=$?
    read_rs "$t (kept)" "the test commit $first" || { at_head "$kind" "$t" "$n"; continue; }
    [ "$rc" -eq 0 ] && grep -qE '^test result: ok\. [1-9][0-9]* passed; 0 failed;' "$work/out" && passed=1
  fi
  if [ -n "$passed" ]; then
    echo "acceptance-check: $t (kept) passes at the test commit (expected)"
  elif env_failed "$kind" "$rc"; then
    envfail "could not run $t (kept) at the test commit $first:"; tail_out
  else
    # Cargo that exits 0 failed no test, and pytest that exits 5 collected none.
    say=failed
    if [ "$rc" -eq 0 ] || { [ "$kind" = py ] && [ "$rc" -eq 5 ]; }; then say=no; fi
    "$say" "$t is declared Acceptance-Kept but fails at the test commit $first; a kept test must pass there (one that proves the change is declared Acceptance-Test):"
    tail_out
  fi
  at_head "$kind" "$t" "$n"
done <<<"$kept_tests"
[ "$judged" = "${tests:+$tests$NL}${kept_tests:+$kept_tests$NL}" ] ||
  no "not every declared or kept test was judged: the list of them was cut short during the run"

for f in ${helpers_changed[@]+"${helpers_changed[@]}"}; do
  echo "acceptance-check: test helper $f changed after the test commit; the person accepts it at the merge"
done
finish
