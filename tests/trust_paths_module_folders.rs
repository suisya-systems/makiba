//! Issue 2240: a module's code split out of a listed file stays inside the trust boundary. When
//! `.github/trust-paths` lists `src/.../foo.rs` and a folder `foo/` sits beside it (the module's
//! own files, such as its unit tests), that folder is listed too; and the folders the coming splits
//! of `door.rs` and `belt.rs` will fill are listed before the moves land.

use std::path::Path;

const LIST: &str = ".github/trust-paths";

/// The list's path lines, as `design_approval::trust_list` reads them: blank and `#` lines skipped.
fn lines() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join(LIST)).expect("the trust list is readable");
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Whether `path` is a line of the list, or lies under a listed folder.
fn covered(list: &[String], path: &str) -> bool {
    list.iter()
        .any(|l| l == path || (l.ends_with('/') && path.starts_with(l.as_str())))
}

#[test]
fn module_folders_of_split_files_are_listed() {
    let list = lines();
    for folder in [
        "src/daemon/prwatch/",
        "src/daemon/door/",
        "src/daemon/belt/",
    ] {
        assert!(
            list.iter().any(|l| l == folder),
            "{LIST} does not list {folder}"
        );
    }
}

#[test]
fn every_listed_module_has_its_folder_listed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let list = lines();
    let mut missing = Vec::new();
    for line in &list {
        let Some(stem) = line.strip_suffix(".rs") else {
            continue;
        };
        if !line.starts_with("src/") {
            continue;
        }
        // A `mod.rs`, `main.rs` or `lib.rs` owns the folder it sits in, not one beside it.
        let name = stem.rsplit('/').next().unwrap_or(stem);
        if matches!(name, "mod" | "main" | "lib") {
            continue;
        }
        let folder = format!("{stem}/");
        if root.join(&folder).is_dir() && !covered(&list, &folder) {
            missing.push(folder);
        }
    }
    assert!(
        missing.is_empty(),
        "{LIST} lists a module file but not its folder: {missing:?}"
    );
}
