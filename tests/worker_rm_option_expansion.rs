//! Issue 846: deny-rm-expansion reads an rm option word that the shell expands (a parameter, a
//! substitution or a brace expansion that may yield `-r`, or an unquoted expansion anywhere in a
//! word, which the shell splits; before `--`) as possibly recursive, and
//! refuses such an rm under S-21 when another of its words expands as a path: `rm {-r,-f}
//! /tmp/{a,b}` and `rm $FLAGS $X`, the form Issue 750 left open. An rm whose only expanding word
//! is one word, whose paths are literal, or whose expanding words stand after `--` still passes.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// An option word that expands, with a path word that expands.
const REFUSED: &[&str] = &[
    "rm {-r,-f} /tmp/{a,b}",
    "rm $FLAGS $X",
    "rm \"$FLAGS\" \"$X\"",
    "rm ${FLAGS} /tmp/a*",
    "rm $(echo -rf) \"$X\"",
    "rm `echo -r` $X",
    "rm -$F \"$X\"",
    "rm --$OPT \"$X\"",
    "rm -f $FLAGS /tmp/{a,b}",
    "find . -exec rm $FLAGS {}/* \\;",
    // An unquoted expansion after a prefix splits: `FLAGS=' -rf'` gives a word `-rf`.
    "rm prefix$FLAGS /tmp/$X",
];

/// One expanding word alone, literal paths, and expanding words after `--`.
const PASSED: &[&str] = &[
    "rm $X",
    "rm -f $TMPDIR/x.log",
    "rm $FLAGS /tmp/a /tmp/b",
    "rm {-r,-f} /tmp/a",
    "rm -$F /tmp/a",
    "rm -- $FLAGS $X",
    "rm -f /tmp/{a,b} /tmp/c*",
    "rm -f ~/x /tmp/{a,b}",
    "rm '$FLAGS' \"$X\"",
    "rm \\$FLAGS $X",
    // In double quotes after a prefix, an expansion is not split.
    "rm \"prefix$FLAGS\" \"/tmp/$X\"",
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
fn an_rm_whose_option_word_expands_is_refused_when_a_path_word_expands() {
    let mut wrong = Vec::new();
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

#[test]
fn an_rm_with_one_expanding_word_literal_paths_or_words_after_the_end_of_options_passes() {
    let mut wrong = Vec::new();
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
