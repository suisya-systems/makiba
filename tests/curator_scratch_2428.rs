//! Issue 2428: the curator has no scratch place outside its folder. Every launch's `TMPDIR` is
//! `<state>/tmp/<launch id>`, which the worker-boundary hook does not allow the file tools, so the
//! curator's role says it keeps no temporary files and counts with commands that only read.
//!
//! The hook cases run `makiba hook worker-boundary` with a stand-in knowledge folder as
//! `CLAUDE_PROJECT_DIR`, as tests/curator_private_strings_2050.rs does.

use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The exit code and standard error of the hook on a Write of `file` with the agent's folder
/// `knowledge`.
fn write_by_curator(knowledge: &Path, file: &Path) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "worker-boundary"])
        .env_clear()
        .env("HOME", knowledge.parent().unwrap())
        .env("CLAUDE_PROJECT_DIR", knowledge)
        .current_dir(knowledge)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    let payload: Value = json!({
        "tool_name": "Write",
        "tool_input": {"file_path": file, "content": "x\n"},
    });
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
fn a_write_in_the_knowledge_folder_is_allowed_and_one_in_a_launch_tmp_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let top = std::fs::canonicalize(dir.path()).unwrap();
    let knowledge = top.join("knowledge");
    let launch_tmp = top.join("state/tmp/7");
    for d in [knowledge.join("curated"), launch_tmp.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }

    let (code, err) = write_by_curator(&knowledge, &knowledge.join("curated/note.md"));
    assert_eq!(code, 0, "a write in the curator's folder: {err}");

    let (code, err) = write_by_curator(&knowledge, &launch_tmp.join("count.sh"));
    assert_eq!(code, 2, "a write in the launch's TMPDIR: {err}");
    assert!(err.contains("outside this agent's folder"), "{err}");
}

#[test]
fn the_curator_role_says_it_keeps_no_temporary_files() {
    let rules = include_str!("../roles/curator/rules.md");
    assert!(
        rules.contains("You keep no temporary or scratch files"),
        "the curator's rules do not say it keeps no temporary files"
    );
    assert!(
        rules.contains("`grep`, `wc`"),
        "the curator's rules do not name the commands that only read"
    );
}
