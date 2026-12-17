//! Issue 2278: the merge gate counts as a test, besides what it counted before (a file under a
//! folder `tests` or `__tests__` anywhere, or a language-native test name), a source file (js,
//! jsx, ts, tsx, mjs, cjs, mts, cts, py, go, rb) under the top-level folder `test`, and a file
//! named `*_spec.rb` under a folder `spec` anywhere. Everything else under a folder `test` or
//! `spec` stays plain: product code in a nested `test` folder (`cmd/test/main.go`), data and
//! config files, and a `spec` file that is not RSpec's.
//!
//! A scratch repository stands in for a JavaScript project (with a Ruby, Go and Python corner);
//! each case branches from its base and calls the gate's readers `edited_tests` and `test_only`.

use makiba::daemon::gate;
use std::path::Path;
use std::process::Command;

/// The tests of the stand-in project, as the base holds them.
const TESTS: &[&str] = &[
    "test/a.js",
    "spec/models/user_spec.rb",
    "engines/billing/spec/a_spec.rb",
    "root_test.go",
];

/// Files of the stand-in project that are no test, as the base holds them.
const PLAIN: &[&str] = &[
    "package.json",
    "README.md",
    "index.js",
    "lib/a.js",
    // Product code in a nested folder named test, with no manifest beside it.
    "cmd/test/main.go",
    "internal/test/x.go",
    "pkg/test/__init__.py",
    "web/test/a.js",
    // Data, config and files that are not RSpec's, under test/ or spec/.
    "test/fixtures/data.toml",
    "spec/a.js",
    "spec/helper.rb",
    "spec/schema.json",
    "api/spec/openapi.yaml",
    "lib/a_spec.rb",
    // Look-alikes.
    "lib/test.js",
    "lib/spec.js",
    "lib/testing/a.js",
    "lib/specs/a.js",
];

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

/// Write each file under `dir` and commit; the commit's id.
fn commit_at(dir: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, content).unwrap();
    }
    git_at(dir, &["add", "--all"]);
    git_at(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
    git_at(dir, &["rev-parse", "HEAD"])
}

/// A scratch repository whose `main` holds every file of `TESTS` and `PLAIN`; the folder and the
/// base's id.
fn scratch() -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    git_at(tmp.path(), &["init", "-q", "-b", "main"]);
    let files: Vec<(&str, &str)> = TESTS.iter().chain(PLAIN).map(|p| (*p, "first\n")).collect();
    let base = commit_at(tmp.path(), "base", &files);
    (tmp, base)
}

/// A branch `name` from `base` with one commit that writes `paths` (an existing one changed, a
/// new one added); its head.
fn branch(dir: &Path, base: &str, name: &str, paths: &[&str]) -> String {
    git_at(dir, &["checkout", "-q", "-b", name, base]);
    let files: Vec<(&str, &str)> = paths.iter().map(|p| (*p, "changed\n")).collect();
    commit_at(dir, name, &files)
}

/// What `edited_tests` names for a pull request that changes `paths`, with no test commit and an
/// empty manifest.
fn edited(dir: &Path, base: &str, name: &str, paths: &[&str]) -> Vec<String> {
    let head = branch(dir, base, name, paths);
    gate::edited_tests(dir, base, &head, None, &[]).unwrap()
}

fn test_only(dir: &Path, base: &str, name: &str, paths: &[&str]) -> bool {
    let head = branch(dir, base, name, paths);
    gate::test_only(dir, base, &head)
}

/// 1. A pull request with no test commit that changes the existing `test/a.js` beside `lib/a.js`
///    is reported as editing `test/a.js`.
#[test]
fn an_edit_of_a_test_under_the_top_level_test_folder_is_an_edited_test() {
    let (tmp, base) = scratch();
    let edited = edited(tmp.path(), &base, "edit", &["test/a.js", "lib/a.js"]);
    assert_eq!(edited, vec!["test/a.js".to_string()]);
}

/// 2. A `*_spec.rb` under a folder `spec`, at the root or nested, is a test.
#[test]
fn an_edit_of_an_rspec_file_under_spec_is_an_edited_test() {
    let (tmp, base) = scratch();
    let edited = edited(
        tmp.path(),
        &base,
        "edit",
        &[
            "spec/models/user_spec.rb",
            "engines/billing/spec/a_spec.rb",
            "lib/a.js",
        ],
    );
    assert_eq!(
        edited,
        vec![
            "engines/billing/spec/a_spec.rb".to_string(),
            "spec/models/user_spec.rb".to_string(),
        ]
    );
}

/// 3. A pull request that changes only `test/b.js` (or only `spec/b_spec.rb`) is test-only; with
///    code, or with test setup, it is not.
#[test]
fn a_change_of_only_tests_under_test_or_spec_is_test_only() {
    let (tmp, base) = scratch();
    let dir = tmp.path();
    assert!(test_only(dir, &base, "test-b", &["test/b.js"]), "test/b.js");
    assert!(
        test_only(dir, &base, "spec-b", &["spec/b_spec.rb"]),
        "spec/b_spec.rb"
    );
    assert!(
        !test_only(dir, &base, "with-code", &["test/b.js", "lib/a.js"]),
        "test/b.js with lib/a.js"
    );
    assert!(
        !test_only(
            dir,
            &base,
            "with-setup",
            &["test/b.js", "test/package.json"]
        ),
        "test/b.js with test/package.json"
    );
}

/// 4. Product code in a nested folder named `test` stays plain: no edited test, not test-only.
#[test]
fn product_code_in_a_nested_test_folder_is_plain() {
    let (tmp, base) = scratch();
    let dir = tmp.path();
    let code = [
        "cmd/test/main.go",
        "internal/test/x.go",
        "pkg/test/__init__.py",
        "web/test/a.js",
    ];
    let edited = edited(dir, &base, "all", &code);
    assert!(edited.is_empty(), "{edited:?}");
    for (i, p) in code.iter().enumerate() {
        assert!(!test_only(dir, &base, &format!("only-{i}"), &[p]), "{p}");
    }
}

/// 5. Data, config and files that are not RSpec's, under `test/` or `spec/`, stay plain.
#[test]
fn data_config_and_other_files_under_test_or_spec_are_plain() {
    let (tmp, base) = scratch();
    let dir = tmp.path();
    let edited = edited(
        dir,
        &base,
        "all",
        &[
            "api/spec/openapi.yaml",
            "spec/schema.json",
            "test/fixtures/data.toml",
            "spec/a.js",
            "spec/helper.rb",
            "lib/a_spec.rb",
        ],
    );
    assert!(edited.is_empty(), "{edited:?}");
    assert!(
        !test_only(dir, &base, "openapi", &["api/spec/openapi.yaml"]),
        "api/spec/openapi.yaml"
    );
    assert!(
        !test_only(dir, &base, "schema", &["spec/schema.json"]),
        "spec/schema.json"
    );
    assert!(
        !test_only(dir, &base, "spec-js", &["spec/a.js"]),
        "spec/a.js"
    );
}

/// 6. Names that only look close stay plain.
#[test]
fn look_alikes_are_plain() {
    let (tmp, base) = scratch();
    let dir = tmp.path();
    let edited = edited(
        dir,
        &base,
        "all",
        &[
            "lib/test.js",
            "lib/spec.js",
            "lib/testing/a.js",
            "lib/specs/a.js",
        ],
    );
    assert!(edited.is_empty(), "{edited:?}");
    assert!(
        !test_only(dir, &base, "testing", &["lib/testing/a.js"]),
        "lib/testing/a.js"
    );
}

/// 7. Files at the root (no folder) are read without fault: only a native test name is a test.
#[test]
fn root_level_files_are_read_by_their_names() {
    let (tmp, base) = scratch();
    let dir = tmp.path();
    let edited = edited(
        dir,
        &base,
        "all",
        &["package.json", "README.md", "index.js", "root_test.go"],
    );
    assert_eq!(edited, vec!["root_test.go".to_string()]);
    assert!(!test_only(dir, &base, "index", &["index.js"]), "index.js");
    assert!(
        test_only(dir, &base, "root-test", &["root_test.go"]),
        "root_test.go"
    );
}
