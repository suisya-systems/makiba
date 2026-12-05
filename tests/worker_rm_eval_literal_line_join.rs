//! Issue 1400: deny-rm-expansion reads the arguments of an rm that a literal `eval` runs as eval
//! reads them: eval's parser takes out a backslash-newline pair before it cuts words, so
//! `eval rm '\<newline>-rf' "$X"` runs `rm -rf` on `$X`. The hook takes the pair out of such an
//! rm's arguments (the rule Issue 1396 added for the expanding eval cut) and refuses it under
//! S-21, also where the eval stands before a find whose `-exec` runs the rm, or inside the
//! clause. An escaped backslash before the newline, a joined option that is not recursive, and
//! the same words with no eval still pass.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// The reason of the refusal of a recursive rm whose path expands.
const REASON: &str = "a recursive rm whose path holds a variable, a command substitution, a glob, a brace expansion or a ~ can delete more than you made, and stops on a permission prompt; remove what you made by literal paths, or leave it and say so in your report";

/// A recursive option of an rm that a literal eval runs, split by a backslash-newline pair that
/// eval takes out.
const REFUSED: &[&str] = &[
    "eval rm '\\\n-rf' \"$X\"",
    "eval rm '\\\n-R' \"$X\"",
    "eval rm '--\\\nrecursive' \"$X\"",
    "eval find . -exec rm '\\\n-rf' \"$X\" '\\;'",
    "find . -exec eval rm '\\\n-rf' \"$X\" \\;",
];

/// An escaped backslash before the newline (eval keeps the backslash, and the newline ends its
/// command), a joined option that is not recursive, and the pair with no eval (rm is given a
/// file name).
const PASSED: &[&str] = &[
    "eval rm '\\\\\n-rf' \"$X\"",
    "eval rm '\\\n-f' \"$X\"",
    "rm '\\\n-rf' \"$X\"",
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
fn a_literal_eval_s_backslash_newline_removal_is_read_in_rm_s_arguments() {
    let mut wrong = Vec::new();
    for command in REFUSED {
        let (code, stderr) = hook(command);
        if code != 2 || !stderr.contains("S-21") || !stderr.contains(REASON) {
            wrong.push(format!(
                "{command:?} was not refused under S-21 as a recursive rm whose path expands (exit {code}): {stderr}"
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
