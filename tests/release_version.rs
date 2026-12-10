//! Issues 1421, 1450, 1518, 1624 and 1715 (goal G10, "It installs as one binary"): the release is v0.5.3
//! (the first was v0.1.0). The release workflow publishes only for a pushed tag that `scripts/check-tag.sh`
//! finds equal to Cargo.toml's version, so Cargo.toml must say 0.5.3 before the tag v0.5.3 can release
//! anything. This pins that version: the crate's, the one the built binary prints, and the tag check's
//! answer for v0.5.3 and for the v0.5.2 released before. The next release moves the two constants below
//! with Cargo.toml.

use std::path::PathBuf;
use std::process::Command;

const RELEASE: &str = "0.5.3";
const PREVIOUS: &str = "0.5.2";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn the_crate_and_the_built_binary_say_the_release_version() {
    assert_eq!(env!("CARGO_PKG_VERSION"), RELEASE);
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .arg("--version")
        .output()
        .expect("makiba runs");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("makiba {RELEASE}\n")
    );
}

#[test]
fn the_tag_check_accepts_the_release_and_refuses_the_previous_one() {
    let check = |tag: &str| {
        Command::new("sh")
            .args(["scripts/check-tag.sh", tag])
            .current_dir(root())
            .output()
            .expect("sh runs")
    };
    let ok = check(&format!("v{RELEASE}"));
    assert_eq!(ok.status.code(), Some(0), "{ok:?}");
    let old = check(&format!("v{PREVIOUS}"));
    assert_eq!(old.status.code(), Some(1), "{old:?}");
}
