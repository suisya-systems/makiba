//! Issue 1374 (line L-K3): deny-dangerous-git refuses every `git restore` that writes the
//! worktree, and checkout's pathspec forms, since each drops a worker's uncommitted work. An
//! index-only restore (`--staged` without `--worktree`) and a branch switch still pass. A
//! one-word `git checkout <word>` passes: its words cannot tell a branch from a path.

use std::io::Write;
use std::process::{Command, Stdio};

/// The exit code and standard error of `makiba hook deny-dangerous-git` for a Bash call of
/// `command`.
fn hook(command: &str) -> (i32, String) {
    let payload =
        serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "deny-dangerous-git"])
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

/// The cases of `cases` where the hook does not give `expect` (and, for a refusal, line L-K3).
fn wrong(cases: &[&str], expect: i32) -> Vec<String> {
    let mut out = Vec::new();
    for command in cases {
        let (code, err) = hook(command);
        if code != expect || (expect == 2 && !err.contains("L-K3")) {
            out.push(format!("{command:?}: exit {code}: {err}"));
        }
    }
    out
}

fn assert_all(cases: &[&str], expect: i32) {
    let wrong = wrong(cases, expect);
    assert!(
        wrong.is_empty(),
        "{} of {} not exit {expect}:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

#[test]
fn restore_onto_the_worktree_is_refused() {
    assert_all(
        &[
            "git restore src/x",
            "git restore .",
            "git restore --worktree src/x",
            "git restore -W src/x",
            "git restore --staged --worktree src/x",
            "git restore -SW src/x",
            "git restore --staged -SW src/x",
            // An abbreviated long option, as git's option parser takes it.
            "git restore --staged --work src/x",
            // A word after `--` is a path, not an option.
            "git restore -- --staged",
            "env git restore src/x",
            "git -C sub restore src/x",
        ],
        2,
    );
}

#[test]
fn checkout_of_a_pathspec_is_refused() {
    assert_all(
        &[
            "git checkout HEAD src/x",
            "git checkout origin/main src/x src/y",
            "git checkout .",
            "git checkout :/src",
            "git checkout --pathspec-from-file=list",
            "env git checkout HEAD src/x",
        ],
        2,
    );
}

#[test]
fn switching_and_index_only_restore_pass() {
    assert_all(
        &[
            "git restore --staged src/x",
            "git restore -S src/x",
            "git restore -S --source=HEAD~1 src/x",
            "git restore -qS src/x",
            "git checkout feat/foo",
            "git checkout -b new",
            "git checkout -b new origin/main",
            "git checkout -B new start",
            "git checkout --orphan new",
            "git checkout --detach HEAD~1",
            "git checkout --conflict merge feat/foo",
            "git checkout -qb new origin/main",
            "git checkout -",
        ],
        0,
    );
}
