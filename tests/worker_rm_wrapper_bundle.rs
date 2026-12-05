//! Issue 1393: deny-rm-expansion reads a wrapper's short-option bundle as getopt reads it,
//! beside today's reading of each option word. A valued option that ends a bundle (`sudo -nu
//! root`) takes the next word as its value, and one inside a bundle (`-nuroot`) takes the rest of
//! the word, so the value is not taken for the program. Every command start either reading
//! reaches, wrapper by wrapper, is judged: the hook refuses all it refused before, and ordinary
//! commands after such a bundle still pass.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

/// A recursive rm with an expanding path after a wrapper's bundle, refused.
const REFUSED: &[&str] = &[
    "sudo -nu root rm -rf \"$X\"",
    "sudo -Eu root rm -rf \"$X\"",
    "doas -nu root rm -rf \"$X\"",
    "sudo -nEu root rm -rf \"$X\"",
    "sudo -Eg wheel rm -rf \"$X\"",
    "xargs -0n 1 rm -rf \"$X\"",
    // The other readers of the same walk: env's string, and an ANSI-C word where a command starts.
    "sudo -nu root env -S 'rm -rf ${X}'",
    "sudo -nu root $'\\x72m' -rf \"$X\"",
    // Today's reading at xargs (`-i` takes no next word) and the bundle reading at sudo.
    "xargs -0i sudo -nu root rm -rf \"$X\"",
    // The glued value ends `-nuroot`; then `-ng` takes `wheel`.
    "sudo -nuroot -ng wheel rm -rf \"$X\"",
    // Refused before, and still.
    "sudo -u root rm -rf \"$X\"",
    "doas -u root rm -rf \"$X\"",
    "sudo -nuroot rm -rf \"$X\"",
    "xargs -0i rm -rf \"$X\"",
];

/// Ordinary commands after a bundle, a literal path and a non-recursive rm, passed.
const PASSED: &[&str] = &[
    "sudo -n true",
    "sudo -E env",
    "sudo -nu root true",
    "doas -nu root true",
    "sudo -nu root rm -rf /tmp/a",
    "sudo -nu root echo rm -rf \"$X\"",
    "sudo -nu root rm -f \"$X\"",
    // The glued value ends the word: `echo` is the program, not `-u`'s value.
    "sudo -nuroot echo rm -rf \"$X\"",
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
fn a_valued_option_ending_or_inside_a_wrappers_bundle_takes_its_value() {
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
