//! Issue 807, item 1: the build script names the commit the package is built from
//! (`MAKIBA_BUILD_COMMIT`, Issue 735) and must run again after a new commit. With the checkout's
//! branch only in the packed refs and the reflogs off, a commit writes a loose ref file that was
//! not there when the script ran; none of the files it watched changed, so the build kept the
//! previous commit id.
//!
//! Here a package of its own, in a folder of its own, is built with makiba's `build.rs` as its
//! build script and a `main` that prints `MAKIBA_BUILD_COMMIT`; the binary must print the new
//! commit after a commit and a second build. No wall clock: the check is the printed commit id.

use std::path::Path;
use std::process::Command;

const CARGO: &str = env!("CARGO");
const BUILD_RS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/build.rs");

fn git(dir: &Path, args: &[&str]) -> String {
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

fn commit(dir: &Path, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", file]);
    git(dir, &["rev-parse", "HEAD"])
}

/// Build the package in `pkg` into `target` and run its binary: the commit it was built at.
fn built_commit(pkg: &Path, target: &Path) -> String {
    let out = Command::new(CARGO)
        .current_dir(pkg)
        .args(["build", "--offline", "--quiet", "--target-dir"])
        .arg(target)
        .output()
        .expect("cargo runs");
    assert!(
        out.status.success(),
        "cargo build: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(target.join("debug").join("probe807"))
        .output()
        .expect("the built binary runs");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_commit_on_a_packed_branch_without_reflogs_is_the_next_builds_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("pkg");
    let target = tmp.path().join("target");
    // build.rs walks `skills/` of the package it builds.
    std::fs::create_dir_all(pkg.join("skills")).unwrap();
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    std::fs::write(
        pkg.join("Cargo.toml"),
        format!(
            "[package]\nname = \"probe807\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
             build = {BUILD_RS:?}\n\n[workspace]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        pkg.join("src").join("main.rs"),
        "fn main() {\n    print!(\"{}\", env!(\"MAKIBA_BUILD_COMMIT\"));\n}\n",
    )
    .unwrap();
    git(&pkg, &["init", "-q", "-b", "main"]);
    git(&pkg, &["config", "core.logAllRefUpdates", "false"]);
    git(&pkg, &["add", "Cargo.toml", "src/main.rs"]);
    git(&pkg, &["commit", "-q", "-m", "a"]);
    let a = git(&pkg, &["rev-parse", "HEAD"]);
    git(&pkg, &["pack-refs", "--all"]);
    // The Issue's case: the branch is in the packed refs alone, and there is no reflog.
    assert!(!pkg.join(".git/refs/heads/main").exists());
    assert!(!pkg.join(".git/logs/HEAD").exists());

    assert_eq!(built_commit(&pkg, &target), a);

    // The commit writes `refs/heads/main`, a file that was not there at the first build.
    let b = commit(&pkg, "f", "b\n");
    assert!(pkg.join(".git/refs/heads/main").exists());
    assert_eq!(built_commit(&pkg, &target), b, "the build kept commit {a}");
}
