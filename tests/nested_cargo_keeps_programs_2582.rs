//! Issue 2582: a nested `cargo test --no-run` run for a test target takes no built program away
//! from the tests beside it.
//!
//! On macOS the program under `target/debug/` is a copy of the one under `deps/`, not a hard link
//! of it, and cargo removes and writes such a copy again at the end of every build, fresh or not
//! (tests/common/nested_cargo.rs has the source). This test makes that state on any system: a
//! package of its own, built once in a target folder of its own, whose program under `debug/` is
//! then made a copy. A nested call through the helper must leave that file as it is: the same
//! inode, the same change time (a removed and written file has another), and never absent while
//! the call runs.

#[allow(dead_code)]
#[path = "common/exe.rs"]
mod exe;
#[path = "common/nested_cargo.rs"]
mod nested_cargo;

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const MANIFEST: &str = "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
const MAIN: &str = "fn main() {}\n";
const TEST: &str = "#[test]\nfn it() { assert!(!env!(\"CARGO_BIN_EXE_fixture\").is_empty()); }\n";

/// Sets the flag when dropped.
struct Stops<'a>(&'a AtomicBool);

impl Drop for Stops<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Run cargo with `args` in `dir`, its target folder `target`; it must succeed.
fn cargo(dir: &Path, target: &Path, args: &[&str]) {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(args)
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", target)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cargo {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_nested_build_leaves_the_program_under_debug_as_it_is() {
    let root = tempfile::tempdir().unwrap();
    let pkg = root.path().join("fixture");
    let target = root.path().join("target");
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    std::fs::create_dir_all(pkg.join("tests")).unwrap();
    std::fs::write(pkg.join("Cargo.toml"), MANIFEST).unwrap();
    std::fs::write(pkg.join("src/main.rs"), MAIN).unwrap();
    std::fs::write(pkg.join("tests/it.rs"), TEST).unwrap();
    cargo(&pkg, &target, &["generate-lockfile", "--offline"]);
    // The suite's own build.
    cargo(&pkg, &target, &["test", "--locked", "--no-run"]);

    // What the suite's build leaves on macOS: a copy, which cargo's own check for the same file
    // does not take for the program under `deps/`.
    let program = target.join("debug/fixture");
    exe::copy(&program, &program);
    let before = std::fs::metadata(&program).unwrap();

    let stop = AtomicBool::new(false);
    let (executable, missing) = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let mut missing = 0u64;
            while !stop.load(Ordering::Relaxed) {
                if std::fs::symlink_metadata(&program).is_err() {
                    missing += 1;
                }
            }
            missing
        });
        // Stops the reader also when the call panics, or the scope would wait for it for ever.
        let _stops = Stops(&stop);
        let executable = nested_cargo::test_executable(&pkg, "it", Some(&target));
        stop.store(true, Ordering::Relaxed);
        (executable, reader.join().unwrap())
    });

    let after = std::fs::metadata(&program).unwrap();
    assert_eq!(
        (before.ino(), before.ctime(), before.ctime_nsec()),
        (after.ino(), after.ctime(), after.ctime_nsec()),
        "the nested call took the program under debug/ away and made it again"
    );
    assert_eq!(
        missing, 0,
        "the program was absent while the nested call ran"
    );
    assert!(
        executable.is_file() && executable.starts_with(target.join("debug/deps")),
        "the nested call named {} as the test's executable, not a file the suite built",
        executable.display()
    );
}
