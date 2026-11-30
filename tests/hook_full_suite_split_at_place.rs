//! Issue 1144 (line S-1, follow-up of Issue 1098): the full-suite hook splits a word as bash does,
//! at each expansion's own place. An unquoted `$C` splits even when another part of the word is
//! quoted (`$C""`, `''$C`, `$'\0\''$C`), so with `C='cargo test'` those run the full suite and are
//! refused without the grant; a fully quoted `"$C"` stays one word and passes.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// A git repository with a hooks folder and no full-suite grant in it.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let hooks = dir.path().join("hooks");
    std::fs::create_dir_all(&hooks).expect("hooks folder");
    for args in [
        vec!["init", "-q"],
        vec!["config", "core.hooksPath", hooks.to_str().unwrap()],
    ] {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(&args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    dir
}

/// The exit code and standard error of `makiba hook full-suite` for a Bash call of `command`
/// made in `dir`.
fn hook(dir: &Path, command: &str) -> (i32, String) {
    let payload = serde_json::json!({
        "tool_name": "Bash",
        "tool_input": {"command": command},
        "cwd": dir,
    })
    .to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "full-suite"])
        .current_dir(dir)
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    // The hook may refuse before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The cases of `cases` where the hook does not give `expect` (a refusal must name line S-1 and
/// the missing grant).
fn wrong(dir: &Path, cases: &[&str], expect: i32) -> Vec<String> {
    let mut out = Vec::new();
    for command in cases {
        let (code, err) = hook(dir, command);
        let named = err.contains("line S-1") && err.contains("does not hold");
        if code != expect || (expect == 2 && !named) {
            out.push(format!("{command:?}: exit {code}: {err}"));
        }
    }
    out
}

fn assert_none(wrong: Vec<String>, of: usize, what: &str) {
    assert!(
        wrong.is_empty(),
        "{} of {of} {what}:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn an_unquoted_expansion_in_a_partly_quoted_word_is_split_and_refused() {
    let dir = repo();
    let cases = [
        // Bash splits `$C` into `cargo` and `test`; the empty quoted part joins a field.
        "C='cargo test'; $C\"\"",
        "C='cargo test'; \"\"$C",
        "C='cargo test'; $C''",
        "C='cargo test'; ''$C",
        // An ANSI-C quote whose escaped apostrophe does not close it; `\\0` ends its text.
        "C='cargo test'; $'\\0\\''$C",
        "C='cargo test'; $C\"\" --locked",
        // Behind a wrapper.
        "C='cargo test'; nice $C\"\"",
        "C='cargo nextest'; $C\"\" run",
    ];
    assert_none(wrong(dir.path(), &cases, 2), cases.len(), "passed");
}

#[test]
fn a_fully_quoted_expansion_is_one_word_and_a_narrowed_split_passes() {
    let dir = repo();
    let cases = [
        // One word: bash looks for a program named `cargo test`.
        "C='cargo test'; \"$C\"",
        "C='cargo test'; \"$C\"\"\"",
        // A single quote keeps `$C` as written.
        "C='cargo test'; '$C'",
        // Split into `cargo`, `test`, then the written `--lib` narrows the run.
        "C='cargo test'; $C\"\" --lib",
    ];
    assert_none(wrong(dir.path(), &cases, 0), cases.len(), "refused");
}
