//! A nested `cargo test --no-run` that leaves the suite's built programs where they are (Issue 2582).
//!
//! Cargo ends every build, fresh or not, by putting each binary of the package in the target
//! folder's `debug/` (`cargo_util::paths::link_or_copy`, read in the source of cargo 1.95 /
//! cargo-util 0.2.28). Where that file is already a hard link of the one under `deps/`, as after a
//! build on Linux, it does nothing. On macOS the file is a copy (that source says so: hard links
//! of a binary on APFS risk a kill by Gatekeeper), so it is never the same file, and each such
//! call removes `debug/makiba` and writes it again. For that moment a test beside this one finds
//! the program missing (seen on a macOS runner in two tests, Issue 2582). That the removal is the
//! cause rests on reading the source, not on a run on macOS.
//!
//! So the nested call gets a `--target-dir` of its own, which takes the copy, and the suite's
//! target folder as its `build-dir`, which holds the intermediate files (`deps/`, `.fingerprint/`):
//! what the suite built is found fresh, and nothing is written to the suite's `debug/`. Both are
//! stable cargo settings; the toolchain is pinned in `rust-toolchain.toml`.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The executable of test target `target` of the package at `manifest_dir`, built by a nested
/// `cargo test --no-run`. `target_dir` is the suite's target folder when the caller sets one for
/// the cargo it runs; None leaves it to the environment, as the suite's own cargo had it.
pub fn test_executable(manifest_dir: &Path, target: &str, target_dir: Option<&Path>) -> PathBuf {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let command = || {
        let mut c = Command::new(&cargo);
        c.current_dir(manifest_dir).stdin(Stdio::null());
        if let Some(dir) = target_dir {
            c.env("CARGO_TARGET_DIR", dir);
        }
        c
    };
    let meta = command()
        .args(["metadata", "--format-version=1", "--no-deps"])
        .output()
        .unwrap();
    assert!(
        meta.status.success(),
        "cargo metadata failed:\n{}",
        String::from_utf8_lossy(&meta.stderr)
    );
    let meta: Value = serde_json::from_slice(&meta.stdout).unwrap();
    let build_dir = meta["build_directory"]
        .as_str()
        .or_else(|| meta["target_directory"].as_str())
        .expect("cargo metadata names no build directory");
    // Where this call's copies of the programs go; gone with it.
    let own = tempfile::tempdir().unwrap();
    let mut build = command();
    build
        .args([
            "test",
            "--locked",
            "--no-run",
            "--message-format=json",
            "--test",
            target,
        ])
        .arg("--target-dir")
        .arg(own.path())
        .env("CARGO_BUILD_BUILD_DIR", build_dir);
    let out = build.output().unwrap();
    assert!(
        out.status.success(),
        "building {target} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|m| {
            m["reason"] == "compiler-artifact"
                && m["target"]["name"] == target
                && m["target"]["kind"] == serde_json::json!(["test"])
        })
        .and_then(|m| m["executable"].as_str().map(PathBuf::from))
        .unwrap_or_else(|| panic!("cargo named no executable for {target}"))
}
