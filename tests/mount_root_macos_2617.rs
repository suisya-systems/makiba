//! Issue 2617: the folder where a system mounts other disks is denied to the agents as a whole:
//! `/mnt` on Linux, `/Volumes` on macOS, from one place (`read_scope::mount_root`). Bash is held by
//! the settings' lists, the file tools by the hook `worker-boundary` and the deny rules, and a
//! launch's own place there is reopened for reading.
//!
//! The first test judges both systems' answers wherever it runs; the others judge the running
//! system. What Claude Code's sandbox makes of the lists on macOS is not shown here: a run of the
//! probe on one Intel Mac was refused the list of `/Volumes` (Issue 2643), and the last test holds
//! the table of the lines and the threat model to that.
//!
//! Paths under the mount root are only named: nothing is made or read there.
// source-scan: yes

use makiba::agents::read_scope::{self, MOUNT_ROOT, Reach, mount_root};
use makiba::agents::{PRIVATE_PLACES, deny_private_places};
use makiba::lines::MAC_GAPS;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn strings(v: &Value, pointer: &str) -> Vec<String> {
    v.pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

fn json_of(file: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

/// The exit code and standard error of `makiba hook worker-boundary` on a `tool` call with `input`,
/// in the worktree `project`, with the lists of the settings file `scope` and the home `home`.
fn hook(project: &Path, scope: &Path, home: &Path, tool: &str, input: &Value) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env("HOME", home)
        .env("CLAUDE_PROJECT_DIR", project)
        .env(read_scope::VAR, scope)
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    let payload = json!({"tool_name": tool, "tool_input": input});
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

#[test]
fn each_system_has_its_own_mount_root() {
    assert_eq!(mount_root(true), "/Volumes");
    assert_eq!(mount_root(false), "/mnt");
    assert_eq!(MOUNT_ROOT, mount_root(cfg!(target_os = "macos")));
}

#[test]
fn every_agent_is_denied_this_systems_mount_root_and_not_the_other_systems() {
    let other = mount_root(!cfg!(target_os = "macos"));
    assert!(PRIVATE_PLACES.contains(&MOUNT_ROOT));
    assert!(!PRIVATE_PLACES.contains(&other));

    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("settings.json");
    std::fs::write(&file, "{}").unwrap();
    deny_private_places(&file).unwrap();
    let v = json_of(&file);
    for list in ["denyRead", "denyWrite"] {
        let named = strings(&v, &format!("/sandbox/filesystem/{list}"));
        assert!(named.iter().any(|n| n == MOUNT_ROOT), "{list}: {v}");
    }
    let rules = strings(&v, "/permissions/deny");
    for tool in ["Read", "Edit"] {
        let rule = format!("{tool}(/{MOUNT_ROOT}/**)");
        assert!(rules.contains(&rule), "no {rule}: {v}");
    }
    assert!(!v.to_string().contains(other), "{v}");
}

#[test]
fn a_launchs_own_place_under_the_mount_root_is_reopened_and_nothing_else_there() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let project = root.join("work");
    for d in [&home, &project] {
        std::fs::create_dir(d).unwrap();
    }
    let file = root.join("settings.json");
    std::fs::write(&file, "{}").unwrap();
    let mount = Path::new(MOUNT_ROOT);
    let disk = mount.join("no-such-disk-2617");
    let own = disk.join("workers/t1");
    let tool = disk.join("tools");
    let reach = Reach {
        kept: vec![tool.clone()],
        ..Reach::default()
    };
    read_scope::write(&file, &home, mount, &[project.clone(), own.clone()], &reach).unwrap();

    let v = json_of(&file);
    let paths = |key: &str| -> Vec<PathBuf> {
        strings(&v, &format!("/sandbox/filesystem/{key}"))
            .iter()
            .map(PathBuf::from)
            .collect()
    };
    let (deny, allow) = (paths("denyRead"), paths("allowRead"));
    assert!(deny.contains(&mount.to_path_buf()), "{v}");
    assert_eq!(allow, [project.clone(), own.clone()], "{v}");

    let ask = |tool: &str, input: Value| hook(&project, &file, &home, tool, &input);
    for (name, input) in [
        ("Read", json!({"file_path": disk.join("private/x")})),
        ("Read", json!({"file_path": tool.join("x")})),
        ("Grep", json!({"pattern": "x", "path": mount})),
        ("Grep", json!({"pattern": "x", "path": disk})),
        ("Glob", json!({"pattern": disk.join("**")})),
    ] {
        let (code, err) = ask(name, input.clone());
        assert_eq!(code, 2, "{name} {input} was not refused: {err}");
    }
    let input = json!({"file_path": own.join("src/x")});
    let (code, err) = ask("Read", input.clone());
    assert_eq!(code, 0, "Read {input} was refused: {err}");
}

#[test]
fn the_list_of_the_mount_root_is_said_to_be_refused_on_the_measured_mac() {
    assert!(MAC_GAPS.iter().all(|g| g.key != "volumes"));
    let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/threat-model.md");
    let doc = std::fs::read_to_string(doc).unwrap();
    let (_, refused) = doc
        .split_once("\nRefused to the shell commands of the three roles")
        .expect("the threat model lists what was refused on that Mac");
    let refused = refused.split("\nWhat is open.").next().unwrap();
    assert!(
        refused
            .lines()
            .any(|l| l.starts_with("- listing `/Volumes`")),
        "docs/threat-model.md does not list `/Volumes` among what was refused"
    );
}
