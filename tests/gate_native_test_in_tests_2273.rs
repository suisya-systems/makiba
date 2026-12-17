//! Issue 2273: a file under `tests/` whose name is a language-native test name (`*_test.go`,
//! `*.test.ts`, `*.spec.js`, `*_test.py`, `test_*.py`; the one rule of `gate::is_test`, Issue 2259)
//! is a test, not a helper or a protected non-target, in the acceptance checker and in the merge
//! gate. Its edit after the test commit is an edited test the person may accept.
//!
//! - A stand-in TypeScript repository (`package.json`, `tests/a.test.ts`, `tests/b.test.ts`): a
//!   test commit declares `tests/a.test.ts`, a later commit edits the existing `tests/b.test.ts`.
//!   `scripts/acceptance-check.sh --after-test-commit` prints `approvable tests/b.test.ts` and no
//!   `not-approvable`; `gate::edited_tests` names `tests/b.test.ts`; `gate::helper_changes` does
//!   not.
//! - The other native names under `tests/` are approvable too, while a helper by place
//!   (`tests/common/util.ts`) is still not printed and a data file (`tests/data.json`) is still
//!   not approvable.
//!
//! Scratch repositories; the checker is the one in this tree, run with git hooks off.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

fn git_at(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write each file under `dir` and commit with `msg`; the commit's id.
fn commit_at(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, content).unwrap();
        git_at(dir, &["add", "--", path]);
    }
    git_at(dir, &["commit", "-q", "-m", msg]);
    git_at(dir, &["rev-parse", "HEAD"])
}

/// `scripts/acceptance-check.sh --after-test-commit base head` in `dir`: exit code and stdout.
fn after(dir: &Path, base: &str, head: &str) -> (i32, String) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/acceptance-check.sh");
    let out = Command::new("bash")
        .arg(&script)
        .args(["--after-test-commit", base, head])
        .current_dir(dir)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

const PACKAGE: &str = "{ \"name\": \"calc\", \"scripts\": { \"test\": \"vitest run\" } }\n";
const CALC_BUGGY: &str = "export const add = (a: number, b: number) => a - b;\n";
const CALC_FIXED: &str = "export const add = (a: number, b: number) => a + b;\n";
const TEST_A: &str = "import { add } from '../src/calc';\n\ntest('add', () => {\n  expect(add(2, 2)).toBe(4);\n});\n";
const TEST_A_NEW: &str = "import { add } from '../src/calc';\n\ntest('add', () => {\n  expect(add(2, 3)).toBe(5);\n});\n";
const TEST_B: &str = "import { add } from '../src/calc';\n\ntest('zero', () => {\n  expect(add(0, 0)).toBe(0);\n});\n";
const TEST_B_EDITED: &str = "import { add } from '../src/calc';\n\ntest('zero', () => {\n  expect(add(0, 1)).toBe(1);\n});\n";

/// A stand-in TypeScript repository on `main` with `extra` files beside it; the folder and the
/// base's id. The branch `feat` then starts at the base.
fn typescript_repo(extra: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    git_at(tmp.path(), &["init", "-q", "-b", "main"]);
    let mut files = vec![
        ("package.json", PACKAGE),
        ("src/calc.ts", CALC_BUGGY),
        ("tests/a.test.ts", TEST_A),
        ("tests/b.test.ts", TEST_B),
    ];
    files.extend_from_slice(extra);
    let base = commit_at(tmp.path(), "base", &files);
    git_at(tmp.path(), &["checkout", "-q", "-b", "feat"]);
    (tmp, base)
}

/// The test commit declaring `tests/a.test.ts`; its id.
fn test_commit(dir: &Path) -> String {
    commit_at(
        dir,
        "test: add\n\nAcceptance-Test: tests/a.test.ts",
        &[("tests/a.test.ts", TEST_A_NEW)],
    )
}

/// The Issue's case: an existing `tests/b.test.ts` edited after the test commit.
#[test]
fn an_existing_typescript_test_edited_after_the_test_commit_is_an_edited_test() {
    let (tmp, base) = typescript_repo(&[]);
    let dir = tmp.path();
    let msha = test_commit(dir);
    let head = commit_at(
        dir,
        "fix",
        &[
            ("src/calc.ts", CALC_FIXED),
            ("tests/b.test.ts", TEST_B_EDITED),
        ],
    );

    let (code, out) = after(dir, &base, &head);
    assert_eq!(
        (code, out.as_str()),
        (1, "approvable tests/b.test.ts\n"),
        "the checker's --after-test-commit"
    );
    assert!(!out.contains("not-approvable"), "{out}");

    let manifest = vec!["tests/a.test.ts".to_string()];
    let edited = gate::edited_tests(dir, &base, &head, Some(&msha), &manifest).unwrap();
    assert!(
        edited.iter().any(|p| p == "tests/b.test.ts"),
        "edited_tests: {edited:?}"
    );
    let (changed, based) = gate::helper_changes(dir, &base, &head, &msha, &manifest).unwrap();
    assert!(
        !changed
            .iter()
            .chain(&based)
            .any(|c| c.path == "tests/b.test.ts"),
        "helper_changes: {changed:?} {based:?}"
    );

    assert!(!gate::is_support_file("tests/b.test.ts"));
    assert!(gate::is_support_file("tests/common/util.ts"));
}

/// Every native name under `tests/` is approvable after the test commit; a helper by place is
/// still not printed, and a data file under `tests/` is still not approvable.
#[test]
fn every_native_test_name_under_tests_is_approvable_and_the_rest_is_as_before() {
    let natives = [
        "tests/c_test.go",
        "tests/d_test.py",
        "tests/e.spec.js",
        "tests/common/f.test.tsx",
        "tests/sub/g.spec.cts",
    ];
    let mut extra: Vec<(&str, &str)> = natives.iter().map(|p| (*p, "first\n")).collect();
    extra.push(("tests/common/util.ts", "export const one = 1;\n"));
    extra.push(("tests/data.json", "{}\n"));
    let (tmp, base) = typescript_repo(&extra);
    let dir = tmp.path();
    let msha = test_commit(dir);
    let mut edits: Vec<(&str, &str)> = natives.iter().map(|p| (*p, "edited\n")).collect();
    edits.push(("tests/common/util.ts", "export const one = 2 - 1;\n"));
    edits.push(("tests/data.json", "{ \"a\": 1 }\n"));
    let head = commit_at(dir, "fix", &edits);

    let (code, out) = after(dir, &base, &head);
    let mut want: Vec<String> = natives.iter().map(|p| format!("approvable {p}")).collect();
    want.push("not-approvable tests/data.json".to_string());
    want.sort();
    let mut got: Vec<String> = out.lines().map(String::from).collect();
    got.sort();
    assert_eq!((code, got), (1, want), "{out}");

    let manifest = vec!["tests/a.test.ts".to_string()];
    let edited = gate::edited_tests(dir, &base, &head, Some(&msha), &manifest).unwrap();
    for p in natives {
        assert!(
            edited.iter().any(|e| e == p),
            "{p} in edited_tests: {edited:?}"
        );
        assert!(!gate::is_support_file(p), "{p}");
    }
    let (changed, _) = gate::helper_changes(dir, &base, &head, &msha, &manifest).unwrap();
    let helpers: Vec<&str> = changed.iter().map(|c| c.path.as_str()).collect();
    assert!(helpers.contains(&"tests/common/util.ts"), "{helpers:?}");
    for p in natives {
        assert!(!helpers.contains(&p), "{p} not a helper: {helpers:?}");
    }
}
