//! Issue 852: deny-rm-expansion reads the string of `env -S` (`--split-string`) as GNU env
//! splits it, beside the command's own words. The string is env's own arguments, not a shell
//! body: its `${NAME}` expands (env's only expansion), and env does no glob, brace or tilde
//! expansion and refuses a bare `$X`. A recursive rm whose path expands there is refused, and so
//! is a string the hook cannot cut that names rm; an env word that is only an argument is not
//! read, and a `bash -c` body stays text (Issue 1097, option D).

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// An rm through env's string, refused.
const REFUSED: &[&str] = &[
    "env -S 'rm -rf \"${X}\"'",
    "env --split-string='rm -rf ${X}'",
    "env --split-string 'rm -rf ${X}'",
    "env -S'rm -rf ${X}'",
    "env -iS 'rm -rf ${X}'",
    "env -iu FOO -S 'rm -rf ${X}'",
    "env --spl 'rm -rf ${X}'",
    "env -u HOME -S 'rm -rf ${X}'",
    "env -S '-i A=1 rm -rf ${X}'",
    "env -S \"rm 'a\\\\'b' -rf \\${X}\"",
    // `\'` inside single quotes is a quote; read as a close, the flags would hide in a quote.
    "env -S \"rm 'a\\\\'b' -rf \\${X} \\\\'\"",
    "env -S 'rm -rf' \"$X\"",
    "env -S \"rm -rf $X\"",
    // The shell's own substitution inside the string supplies the path.
    "env -S \"rm -rf `pwd`/a\"",
    "env -S \"env -S 'rm -rf \\${X}'\"",
    "sudo env -S 'rm -rf ${X}'",
    "find . -exec env -S 'rm -rf ${X}' \\;",
    // env runs nothing on a bare `$X`, but the string cannot be cut and names rm.
    "env -S 'rm -rf \"$X\"'",
];

/// Literal paths through env's string, an env in argument position and a shell body, passed.
const PASSED: &[&str] = &[
    "env -S 'rm -rf /tmp/a'",
    "env -S 'rm -rf /tmp/* ~/x {a,b}'",
    "env -S \"rm -rf '\\${X}' \\\\\\${X}\"",
    "env -S 'echo rm -rf ${X}'",
    "env -S 'rm -f ${X}'",
    "rm -rf -- env -S '${X}'",
    "echo env -S 'rm -rf ${X}'",
    "bash -c 'rm -rf ${X}'",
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
fn the_string_of_env_split_string_is_read_as_env_splits_it() {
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
