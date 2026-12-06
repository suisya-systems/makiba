//! Issue 879: the deny-rm-expansion hook marks a `~` that bash expands in an assignment-shaped
//! word: right after the `=` of a word that starts with an unquoted name (`NAME=`, `NAME+=`),
//! and right after each later unquoted `:`. Bash reads such a word so also when it is a
//! command's argument (`echo a=~/x` prints the home folder), so a recursive rm of it is refused
//! like one of `~/x`. The forms bash keeps literal pass: no name or a quoted one before the `=`,
//! a later `=`, a tilde not right after the `=` or a `:`, a quoted `:`, and a quoted character
//! inside the tilde prefix.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// Recursive rm forms whose path holds a tilde bash expands after `=` or `:`.
const REFUSED: &[&str] = &[
    "rm -rf a=~/x",
    "rm -rf a+=~/x",
    "rm -rf _=~/x",
    "rm -rf x=~",
    "rm -rf a=~root/x",
    "rm -rf a=b:~/x",
    "rm -rf a=b::~/x",
    "rm -rf a=b:~",
    "rm -rf a=~:\"x\"",
    "rm -rf /tmp/a a=\\b:~/x",
    "eval rm -rf a=~/x",
    "find . -exec rm -rf a=b:~/x \\;",
];

/// Forms whose tilde bash keeps literal, and an rm that is not recursive.
const PASSED: &[&str] = &[
    "rm -rf a:~/x --opt=~/x 1a=~/x a.b=~/x a=b~/x",
    "rm -rf a==~/x a=c=~/x a=b:c=~/x",
    "rm -rf \"a\"=~/x a'b'=~/x \\a=~/x a\\=~/x a''=~/x ''a=~/x a\"\"=~/x",
    "rm -rf a=\"~\"/x a=\\~/x a=~\\:/x a=b\\:~/x a=b\":\"~/x a=b:~\"x\"/y a=b:''~/x",
    "rm -f a=~/x",
];

/// The exit code, standard output and standard error of `makiba hook deny-rm-expansion` on a
/// Bash call of `command`.
fn hook(command: &str) -> (i32, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().canonicalize().unwrap();
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "deny-rm-expansion"])
        .env("HOME", &place)
        .env("CLAUDE_PROJECT_DIR", &place)
        .current_dir(&place)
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
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_tilde_after_the_equals_or_a_colon_of_an_assignment_word_is_refused() {
    let mut wrong = Vec::new();
    for command in REFUSED {
        let (code, stdout, stderr) = hook(command);
        if code != 2 || !stderr.contains(INSTEAD) || !stdout.trim().is_empty() {
            wrong.push(format!(
                "{command:?}: exit {code}, stdout {stdout:?}, stderr {stderr:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "not refused:\n{}", wrong.join("\n"));
}

#[test]
fn a_tilde_bash_keeps_literal_in_an_assignment_word_passes() {
    let mut wrong = Vec::new();
    for command in PASSED {
        let (code, stdout, stderr) = hook(command);
        if code != 0 || !stdout.trim().is_empty() {
            wrong.push(format!(
                "{command:?}: exit {code}, stdout {stdout:?}, stderr {stderr:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "not passed:\n{}", wrong.join("\n"));
}
