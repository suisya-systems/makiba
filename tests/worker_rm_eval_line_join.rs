//! Issue 1396: deny-rm-expansion reads a program word that the shell expands as eval reads its
//! arguments (Issue 1383). eval's parser takes out a backslash-newline pair before it cuts
//! words, so `${E:-eval} rm '-\<newline>rf' "$X"` runs `rm -rf` on `$X`: the hook's eval cut
//! takes the pair out too, and refuses it under S-21. A backslash that is itself escaped
//! (`\\<newline>`) leaves the newline, which ends eval's command: that form still passes.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// The reason of Issue 1383's refusal.
const REASON: &str = "a program word the shell expands may be rm or a wrapper of it, and with rm's recursive option and a word that expands it can delete more than you made; write the program's name literally, or remove what you made by literal paths, or leave it and say so in your report";

/// A recursive option split by a backslash-newline pair that eval takes out.
const REFUSED: &[&str] = &[
    "${E:-eval} rm '-\\\nrf' \"$X\"",
    "\"${E}\" rm '-\\\nR' \"$X\"",
];

/// An escaped backslash before the newline: eval keeps the backslash, and the newline ends its
/// command (`rm -\`, then `rf` run as a command of its own).
const PASSED: &[&str] = &["${E:-eval} rm '-\\\\\nrf' \"$X\""];

/// The exit code and standard error of `makiba hook deny-rm-expansion` on a Bash call of
/// `command`.
fn hook(command: &str) -> (i32, String) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    for d in ["home", "worktree", "workers", "docs"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "deny-rm-expansion"])
        .env("HOME", base.join("home"))
        .env("MAKIBA_WORKERS_DIR", base.join("workers"))
        .env("MAKIBA_DOCS_DIR", base.join("docs"))
        .env("CLAUDE_PROJECT_DIR", base.join("worktree"))
        .current_dir(base.join("worktree"))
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

#[test]
fn eval_s_backslash_newline_removal_is_read_before_the_cut() {
    let mut wrong = Vec::new();
    for command in REFUSED {
        let (code, stderr) = hook(command);
        if code != 2 || !stderr.contains("S-21") || !stderr.contains(REASON) {
            wrong.push(format!(
                "{command:?} was not refused under S-21 with Issue 1383's reason (exit {code}): {stderr}"
            ));
        }
    }
    for command in PASSED {
        let (code, stderr) = hook(command);
        if code != 0 {
            wrong.push(format!(
                "{command:?} was not passed (exit {code}): {stderr}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
