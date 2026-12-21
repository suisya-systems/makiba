//! Issue 1094 (lines L-K3 and L-K12, #697 option D): deny-no-verify and deny-no-verify-code-run
//! read only the command's own words (docs/design/text-hook-refusals.md, section 5.1). A quoted
//! message holding the flag's letters, a message given as an option's value, a pathspec after
//! `--` and a heredoc holding `--no-verify` or `HUSKY=0` pass both hooks. The flag as a word, the
//! environment switches as assignment words and `git -c core.hooksPath=` are still refused, also
//! behind `env`, through a variable, as the words of an unquoted `eval` and in a substitution the
//! shell runs. `git commit`'s flag is refused by deny-no-verify (the secretary's and the
//! curator's); the worker's deny-no-verify-code-run leaves it to git's own prepare-commit-msg on
//! Linux and macOS.

use std::io::Write;
use std::process::{Command, Stdio};

/// The exit code and standard error of hook `name` for a Bash call of `command`.
fn hook(name: &str, command: &str) -> (i32, String) {
    let payload =
        serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}}).to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", name])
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

/// The cases where hook `name` does not give `expect` (and, for a refusal, line L-K3).
fn wrong(name: &str, cases: &[&str], expect: i32) -> Vec<String> {
    let mut out = Vec::new();
    for command in cases {
        let (code, err) = hook(name, command);
        if code != expect || (expect == 2 && !err.contains("L-K3")) {
            out.push(format!("{name}: {command:?}: exit {code}: {err}"));
        }
    }
    out
}

const HOOKS: [&str; 2] = ["deny-no-verify", "deny-no-verify-code-run"];

#[test]
fn text_that_holds_the_flag_or_a_switch_passes_both_hooks() {
    let text = [
        "git commit -m \"fix -n\"",
        "git commit -m 'never pass --no-verify'",
        "git commit -mn",
        "git commit --message '-n'",
        "git commit --message=--no-verify",
        "git commit -m x -- -n.txt",
        "cat > msg.txt <<'EOF'\ngit commit --no-verify\nHUSKY=0 git commit -n\nEOF\ngit commit -F msg.txt",
        "python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['git', 'push', '--no-verify'])\nEOF",
        "git log -n 3",
    ];
    let mut all = Vec::new();
    for name in HOOKS {
        all.extend(wrong(name, &text, 0));
    }
    assert!(all.is_empty(), "{}", all.join("\n"));
}

#[test]
fn the_flag_and_the_switches_as_words_are_refused_by_both_hooks() {
    let words = [
        "git push --no-verify",
        "git push origin --no-verify",
        "git push --no-ver origin x",
        "git merge --no-verify feat/x",
        "HUSKY=0 git commit -m x",
        "env HUSKY=0 git commit -m x",
        "export SKIP_SECRET_SCAN=1; git push origin x",
        "git -c core.hooksPath=x commit -m x",
        "git -c hook.pre-commit.command=true commit -m x",
        "F=--no-verify; git push $F",
        "echo $(git push --no-verify)",
        "eval git push --no-verify",
    ];
    let mut all = Vec::new();
    for name in HOOKS {
        all.extend(wrong(name, &words, 2));
    }
    assert!(all.is_empty(), "{}", all.join("\n"));
}

#[test]
fn git_commits_flag_as_a_word_is_refused_by_deny_no_verify() {
    let all = wrong(
        "deny-no-verify",
        &[
            "git commit -n -m x",
            "git commit -nm x",
            "git commit -anm x",
            "git commit --no-verify -m x",
            "git commit -m x --no-verify",
        ],
        2,
    );
    assert!(all.is_empty(), "{}", all.join("\n"));
}
