//! Issue 1097 (Issue 697, option D): deny-rm-expansion reads only the command's own words. The
//! argument of `bash -c`, `sh -c` and a quoted `eval` is quoted text, not read as commands, so a
//! recursive rm with a variable inside it passes the hook (Claude Code's own check stays). The
//! command's own words are still read: a recursive rm with a variable, the words of an unquoted
//! `eval`, and every substitution the shell itself runs are refused.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// Quoted bodies the hook no longer reads.
const PASSED: &[&str] = &[
    "bash -c 'rm -rf \"$X\"'",
    "sh -c 'rm -rf \"$X\"'",
    "bash -c -e 'rm -rf \"$X\"'",
    "find . -exec sh -c 'rm -rf \"$X\"' sh {} \\;",
    "eval \"rm -rf '$X'\"",
    "eval \"echo /bin/rm\" -rf \"$X\"",
    // The three of Issue 855: an outer expansion read inside a quoted body.
    "bash -c \"cat <<EOF\n\\$(rm -rf '$X')\nEOF\"",
    "eval \"rm -rf '\" ~/x \"'\"",
    "bash -c \"echo \"{1,2}\"; rm -rf '/tmp/\"{a,b}\"'\"",
];

/// The command's own words, still refused.
const REFUSED: &[&str] = &[
    "rm -rf \"$X\"",
    "eval rm -rf \"$X\"",
    "echo \"$(rm -rf \"$X\")\"",
    "bash -c \"$(rm -rf \"$X\")\"",
    "for d in /w/WI-*; do rm -rf \"$d\"; done",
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
fn a_quoted_shell_or_eval_body_passes_and_the_commands_own_words_are_refused() {
    let mut wrong = Vec::new();
    for command in PASSED {
        let (code, stderr) = hook(command);
        if code != 0 {
            wrong.push(format!(
                "{command:?} was not passed (exit {code}): {stderr}"
            ));
        }
    }
    for command in REFUSED {
        let (code, stderr) = hook(command);
        if code != 2 || !stderr.contains("S-21") || !stderr.contains(INSTEAD) {
            wrong.push(format!(
                "{command:?} was not refused under S-21 (exit {code}): {stderr}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
