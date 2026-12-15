//! Issue 2202: the no-replace rename of `src/daemon/transfer.rs` builds on macOS.
//!
//! Limit, stated plainly: this runs on Linux and reads the source as text. It shows the shape
//! (`renameat2` / `RENAME_NOREPLACE` only behind `cfg(target_os = "linux")`, a
//! `cfg(target_os = "macos")` arm with `renameatx_np` / `RENAME_EXCL`), not that macOS compiles.
//! The macOS build itself is proved by the release workflow's macOS builds.

use std::fs;

/// The code lines of `src/daemon/transfer.rs` (comment lines left out), with their text.
fn code_lines() -> Vec<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/daemon/transfer.rs");
    let src = fs::read_to_string(path).expect("read transfer.rs");
    src.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.starts_with("//"))
        .collect()
}

/// The nearest `#[cfg(...)]` line above line `i`.
fn cfg_above(lines: &[String], i: usize) -> Option<&str> {
    lines[..i]
        .iter()
        .rev()
        .find(|l| l.starts_with("#[cfg("))
        .map(|l| l.as_str())
}

/// Every line that names `needle` has `cfg` as the nearest attribute above it, and there is one.
fn only_under(needle: &str, cfg: &str) {
    let lines = code_lines();
    let hits: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].contains(needle))
        .collect();
    assert!(!hits.is_empty(), "{needle} is not used at all");
    for i in hits {
        assert_eq!(
            cfg_above(&lines, i),
            Some(cfg),
            "{needle} on `{}` is not under {cfg}",
            lines[i]
        );
    }
}

#[test]
fn renameat2_stays_on_linux_only() {
    only_under("libc::renameat2", r#"#[cfg(target_os = "linux")]"#);
    only_under("libc::RENAME_NOREPLACE", r#"#[cfg(target_os = "linux")]"#);
}

#[test]
fn macos_has_its_own_no_replace_rename() {
    only_under("libc::renameatx_np", r#"#[cfg(target_os = "macos")]"#);
    only_under("libc::RENAME_EXCL", r#"#[cfg(target_os = "macos")]"#);
}
