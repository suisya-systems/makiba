//! Issue 2275 (follow-up of Issue 2271): a project's check paths come from the project, not from
//! makiba's layout. The landing scan, queue readiness and the merge order read them at the base:
//! `.github/`, `tests/common/`, the acceptance checker and test setup by name for every project,
//! and the entries of the project's own `.github/check-paths`; makiba's `tools/` is no check path
//! of a project that does not list it.
//!
//! - A Go repository (`go.mod`, `tools/tools.go`, `internal/testutil/h.go`, `pkg/a_test.go`)
//!   that lists `internal/testutil/`: a landing that changes only `tools/tools.go` makes another
//!   open head not ready nowhere, holds no merge and is no landing the scan tells of; one that
//!   changes `internal/testutil/h.go` does each.
//! - A Python repository (`tests/conftest.py`) with no list: a landing that changes
//!   `tests/conftest.py` does each.
//!
//! Each repository is a clone with a local bare origin. Readiness is `ready::read`, the merge
//! order's check paths `gate::check_paths` with `landing::holds_open_tests`, the landing scan's
//! paths `landing::watched_changes`. Git only: no network, no socket, no makibad.

use makiba::daemon::gate;
use makiba::daemon::landing;
use makiba::daemon::ready::{self, Reading};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `files` in `dir`, commit them on the current branch and give the commit.
fn commit_in(dir: &Path, message: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(dir, &["add", path]);
    }
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A clone whose `main` holds `files`, pushed to a local bare origin, and an open head
/// `makiba/o` that changes only `code` (no check path), pushed too: (folder, clone, base, head).
fn world(
    files: &[(&str, &str)],
    code: (&str, &str),
) -> (tempfile::TempDir, PathBuf, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let clone = dir.path().join("clone");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let base = commit_in(&clone, "first", files);
    let origin = dir.path().join("origin.git");
    git(
        dir.path(),
        &["init", "-q", "--bare", &origin.to_string_lossy()],
    );
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["switch", "-q", "-c", "makiba/o"]);
    let head = commit_in(&clone, "code", &[code]);
    git(&clone, &["push", "-q", "origin", "makiba/o"]);
    git(&clone, &["switch", "-q", "main"]);
    (dir, clone, base, head)
}

/// What one landing that changes `path` does, with `main` at `before`: the pull request's branch
/// `name` (from `main`, changing `path`), then its merge into `main`, pushed.
struct Landed {
    /// The pull request's check paths at the merge (`gate::check_paths` against `before`).
    check_paths: Vec<String>,
    /// Whether it waits for the open test commits at the merge.
    holds: bool,
    /// The paths the landing scan tells of, from `before` to the new tip.
    scanned: Vec<String>,
    /// The landings that make the open head `makiba/o` at `head` not ready, read whole.
    not_ready: Vec<ready::Landing>,
}

fn land(clone: &Path, name: &str, path: &str, head: &str) -> Landed {
    let before = git(clone, &["rev-parse", "main"]);
    git(clone, &["switch", "-q", "-c", name]);
    let change = commit_in(clone, name, &[(path, "// changed\n")]);
    let check_paths = gate::check_paths(clone, &before, &change).unwrap();
    let holds = landing::holds_open_tests(&check_paths);
    git(clone, &["switch", "-q", "main"]);
    git(clone, &["merge", "-q", "--no-ff", "-m", name, name]);
    git(clone, &["push", "-q", "origin", "main"]);
    let tip = git(clone, &["rev-parse", "main"]);
    let cancel = AtomicBool::new(false);
    let scanned = landing::watched_changes(clone, &before, &tip, &cancel).unwrap();
    let not_ready = match ready::read(clone, "o", "main", "makiba/o", head, None, &cancel).unwrap()
    {
        Reading::Read { landings, .. } => landings,
        other => panic!("makiba/o: not read: {other:?}"),
    };
    Landed {
        check_paths,
        holds,
        scanned,
        not_ready,
    }
}

const GO_MOD: &str = "module example.com/a\n\ngo 1.22\n";
const TOOLS_GO: &str = "//go:build tools\n\npackage tools\n";
const HELPER: &str = "package testutil\n\nfunc H() int { return 1 }\n";
const GO_CODE: &str = "package a\n\nfunc F() int { return 1 }\n";
const GO_TEST: &str = "package a\n\nimport \"testing\"\n\nfunc TestF(t *testing.T) {}\n";

#[test]
fn a_go_project_counts_its_own_check_paths_and_not_makibas_tools() {
    let (_dir, clone, _base, head) = world(
        &[
            ("go.mod", GO_MOD),
            ("tools/tools.go", TOOLS_GO),
            ("internal/testutil/h.go", HELPER),
            ("pkg/a.go", GO_CODE),
            ("pkg/a_test.go", GO_TEST),
            (
                ".github/check-paths",
                "# this project's own\ninternal/testutil/\n",
            ),
        ],
        ("pkg/a.go", "package a\n\nfunc F() int { return 2 }\n"),
    );

    // A landing that changes only tools/tools.go: no check path of this project.
    let tools = land(&clone, "tools", "tools/tools.go", &head);
    assert_eq!(
        tools.check_paths,
        Vec::<String>::new(),
        "tools/tools.go is taken as a check path"
    );
    assert!(!tools.holds, "a change of tools/tools.go holds the merge");
    assert_eq!(
        tools.scanned,
        Vec::<String>::new(),
        "the landing scan tells of tools/tools.go"
    );
    assert_eq!(
        tools.not_ready,
        vec![],
        "a landing of tools/tools.go makes another open head not ready"
    );

    // A landing that changes internal/testutil/h.go, which the project lists.
    let helper = land(&clone, "helper", "internal/testutil/h.go", &head);
    assert_eq!(
        helper.check_paths,
        vec!["internal/testutil/h.go".to_string()]
    );
    assert!(
        helper.holds,
        "a change of the project's check path holds no merge"
    );
    assert_eq!(helper.scanned, vec!["internal/testutil/h.go".to_string()]);
    assert_eq!(
        helper
            .not_ready
            .iter()
            .flat_map(|l| l.paths.clone())
            .collect::<Vec<_>>(),
        vec!["internal/testutil/h.go".to_string()],
        "a landing of the project's check path leaves another open head ready"
    );
}

#[test]
fn a_python_projects_conftest_is_a_check_path_with_no_list() {
    let (_dir, clone, _base, head) = world(
        &[
            ("pyproject.toml", "[project]\nname = \"a\"\n"),
            ("a/__init__.py", "X = 1\n"),
            ("tests/conftest.py", "import pytest\n"),
            ("tests/test_a.py", "def test_a():\n    assert True\n"),
        ],
        ("a/__init__.py", "X = 2\n"),
    );

    let conftest = land(&clone, "conftest", "tests/conftest.py", &head);
    assert_eq!(conftest.check_paths, vec!["tests/conftest.py".to_string()]);
    assert!(
        conftest.holds,
        "a change of tests/conftest.py holds no merge"
    );
    assert_eq!(conftest.scanned, vec!["tests/conftest.py".to_string()]);
    assert_eq!(
        conftest
            .not_ready
            .iter()
            .flat_map(|l| l.paths.clone())
            .collect::<Vec<_>>(),
        vec!["tests/conftest.py".to_string()],
        "a landing of tests/conftest.py leaves another open head ready"
    );
}
