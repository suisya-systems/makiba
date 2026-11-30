//! Issue 1093 (line L-K3, #697 option D): deny-dangerous-git reads only the command's own words
//! (docs/design/text-hook-refusals.md, section 5.1). A commit message, printf text, a pattern or
//! a Rust string holding `git` and a dangerous subcommand, a Python heredoc assigning `s` twice,
//! and the quoted argument of `bash -c` or `eval` pass; a word of a message is never read as git's
//! subcommand. `git checkout -- path`, `git stash`, `git add -A`, `git reset --hard` and
//! `git push -f` as words are still refused, also behind a wrapper, as the words of an unquoted
//! `eval`, in a substitution the shell runs, through an alias the call defines, and when the
//! expanded reading would let them through (Issue 1126).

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

#[test]
fn text_that_names_a_dangerous_git_command_passes() {
    let cases = [
        // A commit message holding git and a quoted dangerous word, or a dangerous command.
        "git commit -m 'say git \"checkout\" -- x'",
        "git commit -m \"x\" -m 'git \"stash\" later'",
        "git commit -m \"fix: never run git reset --hard\"",
        "git commit -m \"use git add . with care\"",
        // Message words that are git and a subcommand, each a word of its own.
        "git commit -m 'git' -m 'stash'",
        // printf and echo text.
        "printf '%s\\n' \"git 'stash' pop\"",
        "printf '%s\\n' \"git add -A\"",
        "echo \"git push -f origin main\"",
        // A Rust string in a quoted heredoc written to a file, and in an echo.
        "cat > src/x.rs <<'EOF'\nlet s = \"git 'reset' --hard\";\nEOF",
        "echo 'let s = \"git checkout -- src\";' >> src/x.rs",
        // A Python heredoc assigning s twice and printing a git command.
        "python3 - <<'EOF'\ns = 1\ns = 2\nprint('git stash')\nEOF",
        // A pattern.
        "rg -n 'git checkout --' src",
        "grep -rn \"git reset --hard\" docs/",
        // The quoted argument of bash -c, sh -c or eval (section 5.3: not read under option D).
        "bash -c 'git stash'",
        "sh -c 'git add -A'",
        "eval 'git push -f'",
    ];
    let wrong = wrong(&cases, 0);
    assert!(
        wrong.is_empty(),
        "{} of {} refused:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

#[test]
fn dangerous_git_commands_as_words_are_refused() {
    let cases = [
        "git checkout -- path",
        "git stash",
        "git add -A",
        "git reset --hard",
        "git push -f",
        "/usr/bin/git reset --hard",
        "git -C . stash pop",
        // Behind a wrapper, also a wrapper with a quoted git.
        "env git stash",
        "xargs git add -A",
        "env 'git' checkout -- path",
        // As the words of an unquoted eval.
        "eval git reset --hard",
        // In a substitution the shell runs.
        "echo $(git stash)",
        "echo \"$(git add -A)\"",
        "cat <<EOF\n$(git checkout -- path)\nEOF",
        // A variable the line sets.
        "S=stash; git $S",
        // An alias the call defines.
        "git -c alias.r='reset --hard' r",
        "git -c alias.s='!git stash' s",
        // The expansion reads $S in single quotes as --staged (Issue 1126); as written git gets
        // the path $S and restores it from HEAD.
        "S=--staged; env 'git' restore --source=HEAD '$S'",
    ];
    let wrong = wrong(&cases, 2);
    assert!(
        wrong.is_empty(),
        "{} of {} not refused:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}
