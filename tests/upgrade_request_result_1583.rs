//! Issue 1583: the form `upgrade --request <id>`, which `makibad` starts, touches no result before
//! it may run. A refused call (an agent, the base's variables, a held lock) leaves the result of
//! that id as it was, and an id that is not a plain name writes nothing anywhere.

mod common;

use makiba::spec::ErrorKind;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const KEPT: &str = "{\"state\":\"running\",\"kind\":null,\"line\":\"\"}\n";

fn request(root: &Path, id: &str, extra: &[(&str, &str)], stdin: Stdio) -> Output {
    let mut c = Command::new(root.join("prefix/bin/makiba"));
    c.args(["upgrade", "--request", id])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env(
            "MAKIBA_RELEASES_URL",
            format!("file://{}", root.join("rel").display()),
        )
        .envs(extra.iter().copied())
        .stdin(stdin);
    c.output().unwrap()
}

#[test]
fn a_refused_run_leaves_the_results_as_they_were() {
    let dir = tempfile::tempdir().unwrap();
    let root: PathBuf = fs::canonicalize(dir.path()).unwrap();
    let results = root.join("state/makiba/upgrade");
    fs::create_dir_all(&results).unwrap();
    fs::create_dir_all(root.join("prefix/bin")).unwrap();
    common::exe::copy(Path::new(MAKIBA), &root.join("prefix/bin/makiba"));
    let record = results.join("r1.json");
    fs::write(&record, KEPT).unwrap();

    let given = |id: &str, extra: &[(&str, &str)], kind: ErrorKind, stdin: Stdio| {
        let out = request(&root, id, extra, stdin);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(kind.exit_code()), "{id}: {said}");
        assert_eq!(fs::read_to_string(&record).unwrap(), KEPT, "{id}: {said}");
        let names: Vec<_> = fs::read_dir(&results)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["r1.json"], "{id}: {said}");
    };
    let refused =
        |id: &str, extra: &[(&str, &str)], kind: ErrorKind| given(id, extra, kind, Stdio::null());
    refused("r1", &[("CLAUDECODE", "1")], ErrorKind::Denied);
    refused("r1", &[("HC_SESSION", "makiba")], ErrorKind::Denied);
    refused("r1", &[("MAKIBA_ACTOR", "operator")], ErrorKind::Denied);

    // Another upgrade of this file holds the lock, as the run of `r1` would.
    let held = fs::File::open(root.join("prefix/bin")).unwrap();
    held.try_lock().unwrap();
    refused("r1", &[], ErrorKind::Conflict);
    // The folder on stdin, opened apart from the holder's, is not the lock.
    let other = fs::File::open(root.join("prefix/bin")).unwrap();
    given("r1", &[], ErrorKind::Conflict, other.into());
    drop(held);

    for id in ["../escaped", "a/b", "", "a.b"] {
        refused(id, &[], ErrorKind::Usage);
    }
    assert!(!root.join("state/makiba/escaped.json").exists());
}
