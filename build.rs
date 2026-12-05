//! Carries the files of `skills/` in the binary (Issue 182): writes `$OUT_DIR/skills.rs`, a list of
//! (path under `skills/`, content) that `src/agents/mod.rs` includes.
//! Also names the commit the package is built from (Issue 735): `MAKIBA_BUILD_COMMIT`.

use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("a directory entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else if p.is_file() {
            out.push(p);
        }
    }
}

fn main() {
    // Read when the script runs, not when it is compiled: a compiled build script is reused by
    // another checkout built with the same target folder (Issue 197).
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("skills");
    // Absolute, so that a build in another checkout sees a recorded path that is not its own.
    println!("cargo:rerun-if-changed={}", root.display());
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut code = String::from("pub const SKILLS: &[(&str, &[u8])] = &[\n");
    for f in files {
        let rel = f.strip_prefix(&root).expect("under skills/");
        code.push_str(&format!(
            "    ({:?}, include_bytes!({:?})),\n",
            rel.to_str().expect("a UTF-8 path"),
            f.to_str().expect("a UTF-8 path")
        ));
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("skills.rs");
    std::fs::write(out, code).expect("write skills.rs");
    build_commit(root.parent().expect("the manifest's folder"));
}

/// The output of `git -C <dir> <args>`, trimmed; `None` when git fails or is not there.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The commit the checkout's HEAD names (Issue 735), as `MAKIBA_BUILD_COMMIT` for
/// `crate::build::commit`; empty when the package is not built from a git checkout. The script runs
/// again when HEAD, its reflog, the branch it names (or, when the branch is packed, the folder its
/// file would be written in) or the packed refs change (those that exist), so a new commit is a
/// new value.
fn build_commit(dir: &Path) {
    let commit = git(dir, &["rev-parse", "--verify", "HEAD^{commit}"]).unwrap_or_default();
    println!("cargo:rustc-env=MAKIBA_BUILD_COMMIT={commit}");
    let abs = |p: String| {
        let p = PathBuf::from(p);
        if p.is_absolute() { p } else { dir.join(p) }
    };
    if let Some(git_dir) = git(dir, &["rev-parse", "--git-dir"]).map(abs) {
        watch(&git_dir.join("HEAD"));
        watch(&git_dir.join("logs/HEAD"));
    }
    if let Some(common) = git(dir, &["rev-parse", "--git-common-dir"]).map(abs) {
        watch(&common.join("packed-refs"));
        if let Some(r) = git(dir, &["symbolic-ref", "-q", "HEAD"]) {
            // A branch only in the packed refs has no file: a commit writes one, so the nearest
            // folder above it that is there is watched instead (Issue 807). Not the whole of
            // `refs/heads`, which every other worktree's commit changes.
            let f = common.join(r);
            if let Some(there) = f.ancestors().find(|p| p.exists()) {
                watch(there);
            }
        }
    }
}

/// Run the script again when `f` changes; a file that is not there is not named, since Cargo
/// would then run the script on every build.
fn watch(f: &Path) {
    if f.exists() {
        println!("cargo:rerun-if-changed={}", f.display());
    }
}
