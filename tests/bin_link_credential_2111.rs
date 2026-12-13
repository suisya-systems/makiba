//! Issue 2111: a bin folder whose entry leads to a credential-named path is split, closing that
//! target. `~/.cargo/bin` holds a plain `cargo` and a `helper` linked to
//! `~/.claude/plans/credentials.toml`: the launch no longer reopens `~/.cargo/bin` whole but as
//! its plain regular files, leaves `helper` out, and closes its resolved target (`Reach.closed`,
//! written as a specific `denyRead` entry by `read_scope::write`); `cargo` is still read.
//!
//! Each case builds a fixture home of its own and writes the read scope through the public entry
//! points makibad's curator and worker launches call (`read_scope::tool_reach`,
//! `read_scope::worker_reach` with the rust group, then `read_scope::write`), and runs
//! `makiba hook worker-boundary` itself on a Read. No network and no socket.

use makiba::agents::PRIVATE_PLACES;
use makiba::agents::read_scope::{self, Reach};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"x").unwrap();
}

/// A new folder, by its real path.
fn new_dir() -> PathBuf {
    std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap()
}

/// A fixture home: `~/.cargo/bin/cargo`, and `~/.cargo/bin/helper` linked to
/// `~/.claude/plans/credentials.toml`. Returns the home and the link's target.
fn fixture() -> (PathBuf, PathBuf) {
    let home = new_dir();
    touch(&home.join(".cargo/bin/cargo"));
    let target = home.join(".claude/plans/credentials.toml");
    touch(&target);
    std::os::unix::fs::symlink(&target, home.join(".cargo/bin/helper")).unwrap();
    (home, target)
}

/// A settings file holding the `denyRead` entries a launch's settings hold before its read scope
/// is set, in a folder of its own.
fn settings_file() -> PathBuf {
    let mut deny: Vec<String> = vec!["~".into()];
    deny.extend(PRIVATE_PLACES.iter().map(|p| p.to_string()));
    deny.extend([
        "~/.git-credentials".into(),
        "~/.config/git/credentials".into(),
    ]);
    let file = new_dir().join("settings.json");
    let settings = json!({"sandbox": {"filesystem": {"denyRead": deny}}});
    std::fs::write(&file, settings.to_string()).unwrap();
    file
}

/// The entries of the list `key` of the settings file `file`, expanded in `home`.
fn list(file: &Path, home: &Path, key: &str) -> Vec<PathBuf> {
    let v: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    v.pointer(&format!("/sandbox/filesystem/{key}"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| read_scope::expand(s, home, Path::new("/")))
        .collect()
}

/// The exit code and standard error of `makiba hook worker-boundary` on a Read of `path`, with
/// the read scope file `file` and `HOME` set to `home`.
fn hook_read(home: &Path, file: &Path, path: &Path) -> (i32, String) {
    let dir = new_dir();
    let project = dir.join("work");
    std::fs::create_dir_all(&project).unwrap();
    let payload = json!({"tool_name": "Read", "tool_input": {"file_path": path}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("CLAUDE_PROJECT_DIR", &project)
        .env("MAKIBA_WORKERS_DIR", dir.join("workers"))
        .env("MAKIBA_DOCS_DIR", dir.join("docs"))
        .env(read_scope::VAR, file)
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// For the reach `reach` of the fixture home `home`: the link's target `target` is closed, the
/// written `allowRead` holds `~/.cargo/bin/cargo` but not `~/.cargo/bin` whole, a specific
/// `denyRead` entry holds the target, and the hook still reads `~/.cargo/bin/cargo`.
fn assert_split(who: &str, home: &Path, target: &Path, reach: &Reach) {
    assert!(
        reach.closed.iter().any(|c| c == target),
        "{who}: {} is not closed: {reach:?}",
        target.display()
    );
    let file = settings_file();
    read_scope::write(&file, home, Path::new(read_scope::MOUNT_ROOT), &[], reach)
        .unwrap_or_else(|e| panic!("{who}: the read scope was not written: {e}"));
    let allow = list(&file, home, "allowRead");
    let denies = list(&file, home, "denyRead");
    let shown = std::fs::read_to_string(&file).unwrap();
    let bin = home.join(".cargo/bin");
    let cargo = bin.join("cargo");
    assert!(
        !allow.contains(&bin),
        "{who}: allowRead holds {} whole: {shown}",
        bin.display()
    );
    assert!(
        allow.contains(&cargo),
        "{who}: allowRead does not hold {}: {shown}",
        cargo.display()
    );
    assert!(
        denies
            .iter()
            .any(|d| target.starts_with(d) && d != home && d != Path::new("/mnt")),
        "{who}: no specific denyRead entry holds {}: {shown}",
        target.display()
    );
    let (code, err) = hook_read(home, &file, &cargo);
    assert_eq!(
        code,
        0,
        "{who}: the hook refused {}: {err} {shown}",
        cargo.display()
    );
}

/// A fixture home whose `~/.cargo/bin` holds another tool location (`~/.local/bin` is a link to
/// `~/.cargo/bin/sub`) and a `helper` linked to a credential-named file outside home. Returns the
/// home and the link's target.
fn holding_fixture() -> (PathBuf, PathBuf) {
    let home = new_dir();
    touch(&home.join(".cargo/bin/sub/tool"));
    std::fs::create_dir_all(home.join(".local")).unwrap();
    std::os::unix::fs::symlink(home.join(".cargo/bin/sub"), home.join(".local/bin")).unwrap();
    let target = new_dir().join("credentials.toml");
    touch(&target);
    std::os::unix::fs::symlink(&target, home.join(".cargo/bin/helper")).unwrap();
    (home, target)
}

/// For the reach `reach` of the holding fixture: `~/.cargo/bin` is left out whole, and the link's
/// target `target` is still closed and written as a specific `denyRead` entry.
fn assert_held_closed(who: &str, home: &Path, target: &Path, reach: &Reach) {
    assert!(
        reach.closed.iter().any(|c| c == target),
        "{who}: {} is not closed: {reach:?}",
        target.display()
    );
    let file = settings_file();
    read_scope::write(&file, home, Path::new(read_scope::MOUNT_ROOT), &[], reach)
        .unwrap_or_else(|e| panic!("{who}: the read scope was not written: {e}"));
    let allow = list(&file, home, "allowRead");
    let denies = list(&file, home, "denyRead");
    let shown = std::fs::read_to_string(&file).unwrap();
    let bin = home.join(".cargo/bin");
    assert!(
        !allow.contains(&bin),
        "{who}: allowRead holds {} whole: {shown}",
        bin.display()
    );
    assert!(
        denies
            .iter()
            .any(|d| target.starts_with(d) && d != home && d != Path::new("/mnt")),
        "{who}: no specific denyRead entry holds {}: {shown}",
        target.display()
    );
}

#[test]
fn a_bin_folder_holding_another_location_still_closes_the_target() {
    let (home, target) = holding_fixture();
    assert_held_closed(
        "the curator",
        &home,
        &target,
        &read_scope::tool_reach(&home),
    );
    assert_held_closed(
        "a worker",
        &home,
        &target,
        &read_scope::worker_reach(&home, &["rust"], &[]),
    );
}

#[test]
fn the_curators_bin_folder_is_split_and_the_target_closed() {
    let (home, target) = fixture();
    assert_split(
        "the curator",
        &home,
        &target,
        &read_scope::tool_reach(&home),
    );
}

#[test]
fn a_workers_bin_folder_is_split_and_the_target_closed() {
    let (home, target) = fixture();
    assert_split(
        "a worker",
        &home,
        &target,
        &read_scope::worker_reach(&home, &["rust"], &[]),
    );
}
