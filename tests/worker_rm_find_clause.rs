//! Issue 856: deny-rm-expansion reads every `-exec`, `-execdir`, `-ok` and `-okdir` word after
//! find's name as the start of a clause. A predicate the hook does not know (GNU find's `-D`,
//! bfs's `-xattrname`) can take a word that reads `-exec` as its operand; read as a clause, that
//! word swallowed the real `-exec rm` after it, and the recursive rm passed the hook.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// A recursive rm behind an operand or a clause word that reads like a clause start.
const REFUSED: &[&str] = &[
    // GNU find's -D takes `-exec` as its operand, then runs the second -exec.
    "find -D -exec /dev/null -exec rm -rf \"$X\" \\;",
    // bfs's -xattrname takes one operand.
    "find /dev/null -xattrname -exec -exec rm -rf \"$X\" \\;",
    "find /dev/null -unknown-pred -execdir -ok rm -r \"$X\" \\;",
    "find . -foo -okdir -exec rm -R ~/x \\;",
    // A -exec word inside another clause starts one too.
    "find . -exec echo -exec rm -rf \"$X\" \\;",
];

/// Literal paths, no rm, and a shell body (text since Issue 1097) still pass.
const PASSED: &[&str] = &[
    "find -D -exec /dev/null -exec rm -rf /tmp/a \\;",
    "find . -name -exec -print",
    "find . -printf -exec -exec sh -c 'rm -rf \"$X\"' \\;",
];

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
fn every_exec_word_after_find_starts_a_clause() {
    let mut wrong = Vec::new();
    for command in REFUSED {
        let (code, stderr) = hook(command);
        if code != 2 || !stderr.contains("S-21") || !stderr.contains(INSTEAD) {
            wrong.push(format!(
                "{command:?} was not refused under S-21 (exit {code}): {stderr}"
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
