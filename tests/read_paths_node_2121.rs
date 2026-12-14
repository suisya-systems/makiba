//! Issue 2121: a project that runs on node without a `package.json` gets the `node` tool group.
//! The sign is a `*.test.js`, `*.test.mjs` or `*.test.cjs` file directly in a folder `tests`; it
//! shows `node` alone, not pnpm, yarn or bun.
//!
//! Each case tracks its files in a repository of its own and reads them with `git ls-files -z`, as
//! the launch does, through `read_scope::recognise` and `read_scope::reads`.

use makiba::agents::read_scope;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        // The person's own ignore lines would leave `node_modules` out of the index.
        .args(["-c", "core.excludesFile=/dev/null"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// What a repository that tracks exactly `files` shows.
fn shown(files: &[&str]) -> BTreeMap<&'static str, Vec<String>> {
    let repo = tempfile::tempdir().unwrap();
    for f in files {
        touch(&repo.path().join(f));
    }
    git(repo.path(), &["init", "-q"]);
    git(repo.path(), &["add", "-A"]);
    let list = git(repo.path(), &["ls-files", "-z"]);
    let tracked: Vec<&str> = list.split('\0').filter(|f| !f.is_empty()).collect();
    assert_eq!(tracked.len(), files.len(), "not all tracked: {tracked:?}");
    read_scope::recognise(&tracked)
}

fn groups(found: &BTreeMap<&'static str, Vec<String>>) -> Vec<&'static str> {
    found.keys().copied().collect()
}

#[test]
fn a_clone_of_js_files_and_their_tests_gets_the_node_group() {
    for test in [
        "tests/model.test.js",
        "tests/model.test.mjs",
        "tests/model.test.cjs",
        "web/tests/model.test.js",
    ] {
        let found = shown(&["main.js", "lib/util.mjs", "README.md", test]);
        assert_eq!(groups(&found), ["node"], "{test}");
        assert_eq!(found["node"], [test]);
    }

    let found = shown(&["main.js", "tests/model.test.js"]);
    let home: PathBuf = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let node = home.join(".nvm/versions/node/v24.0.0/bin/node");
    touch(&node);
    touch(&home.join(".nvm/versions/node/v24.0.0/lib/node_modules/npm/index.js"));
    let (kept, left) = read_scope::reads(&home, &groups(&found), &[]);
    assert!(
        kept.iter().any(|k| node.starts_with(k)),
        "node is not reopened: {kept:?} {left:?}"
    );
}

#[test]
fn a_clone_with_no_node_sign_gets_no_node_group() {
    let found = shown(&[
        "main.js",
        "web/app.mjs",
        "tests/helper.js",
        "src/model.test.js",
        "model.test.js",
        "tests/fixtures/model.test.js",
        "tests/model.test.ts",
        "node_modules/pkg/tests/model.test.js",
        "README.md",
    ]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn the_test_files_do_not_open_another_package_managers_group() {
    let found = shown(&[
        "tests/model.test.js",
        "pnpm-lock.yaml",
        "yarn.lock",
        "bun.lock",
    ]);
    assert_eq!(groups(&found), ["node"]);
}
