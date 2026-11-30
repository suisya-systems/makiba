//! Issue 1092 (line L-K2, #697 option D): deny-push and the shared `shell::unreadable_at` read
//! only the command's own words (docs/design/text-hook-refusals.md, section 5.1). A heredoc fed
//! to any program, a quoted message or pattern, and a `python -c` script that hold
//! `gh pr merge`, `push`, or one name assigned twice pass. `git push`, `gh pr create` and
//! `gh api -X POST` as words are still refused, also behind `env`, as the words of an unquoted
//! `eval`, and in a substitution the shell runs. The L-K3 hooks that call the same reader pass a
//! name assigned twice in a heredoc and still refuse what the reader refused in the command's
//! own words.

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

/// The cases of `cases` where hook `name` does not give `expect` (and, for a refusal, `line`).
fn wrong(name: &str, cases: &[&str], expect: i32, line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for command in cases {
        let (code, err) = hook(name, command);
        if code != expect || (expect == 2 && !err.contains(line)) {
            out.push(format!("{name}: {command:?}: exit {code}: {err}"));
        }
    }
    out
}

#[test]
fn text_that_names_gh_push_or_a_name_twice_passes() {
    let cases = [
        // A heredoc fed to python, quoted, with a name assigned twice and a gh call in its code.
        "python3 - <<'EOF'\nimport subprocess\ns = 1\ns = 2\nsubprocess.run(['gh', 'pr', 'merge', '1'])\nprint('git push')\nEOF",
        // The same heredoc unquoted, with nothing the shell would run in it.
        "python3 - <<EOF\np = 'gh pr merge 1'\np = 'push'\nEOF",
        // A heredoc fed to cat, written to a file.
        "cat > notes.md <<'EOF'\ngh pr merge 1\ngit push origin main\nout=1\nout=2\nEOF",
        // A heredoc fed to git commit.
        "git commit -F - <<'EOF'\nfix: x\n\ngh pr merge 1 and git push come later\nEOF",
        // A commit message in a substitution of cat with a heredoc.
        "git add -u && git commit -m \"$(cat <<'EOF'\nfix: x\n\nbase=1\nbase=2\ngh pr create -t x\nEOF\n)\"",
        // A quoted message.
        "git commit -m \"gh pr merge 1, then git push origin main\"",
        "git commit -m 'say git \"push\" later'",
        "git commit -m 'document alias.x=!echo'",
        "printf '%s\\n' \"gh api -X POST /repos/o/r/issues\" > note.txt",
        "echo \"gh pr merge 1\"",
        // A quoted pattern.
        "grep -rn \"gh pr merge\" docs/",
        "rg -n 'git push|gh pr (create|merge)' src",
        "sed -i 's/gh pr create/gh pr view/' notes.md",
        // A python -c script.
        "python3 -c \"x=1; x=2; import os; os.system('gh pr merge 1')\"",
        "python3 -c 'print(\"git push\")'",
    ];
    let wrong = wrong("deny-push", &cases, 0, "");
    assert!(
        wrong.is_empty(),
        "{} of {} refused:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

#[test]
fn git_push_and_gh_writes_as_words_are_refused() {
    let cases = [
        "git push origin main",
        "gh pr create -t x -b y",
        "gh api -X POST /repos/o/r/issues -f title=x",
        // Behind env.
        "env git push origin main",
        "env GH_TOKEN=x gh pr create -t x -b y",
        "env -u GH_HOST gh api -X POST /repos/o/r/issues",
        // As the words of an unquoted eval.
        "eval git push origin main",
        "eval gh pr create -t x -b y",
        "eval gh api -X POST /repos/o/r/issues",
        // In a substitution the shell runs: outside quotes, in double quotes, in backticks, in
        // an unquoted heredoc's body.
        "echo $(git push origin main)",
        "echo \"$(gh pr create -t x -b y)\"",
        "echo \"`gh api -X POST /repos/o/r/issues`\"",
        "cat <<EOF\n$(git push origin main)\nEOF",
        "python3 - <<EOF\nx = '$(gh pr create -t x -b y)'\nEOF",
        // After a heredoc, on the next line.
        "python3 - <<'EOF'\nprint(1)\nEOF\ngh api -X POST /repos/o/r/issues",
        // A variable the line sets, split into words as the shell splits it.
        "P='push origin'; git $P",
        // A shell name assigned twice by the line's own commands is still unreadable.
        "P=status; P=push; git $P origin HEAD",
        // A git alias that runs a shell, defined in git's configuration words.
        "git -c alias.x='!gh pr merge 1' x",
        "git config alias.x '!gh pr merge 1'",
    ];
    let wrong = wrong("deny-push", &cases, 2, "L-K2");
    assert!(
        wrong.is_empty(),
        "{} of {} not refused:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

/// The L-K3 hooks call the same `shell::unreadable_at`: a name assigned twice in a heredoc or a
/// `python -c` script no longer refuses there; a quoted subcommand of a git command and a shell
/// name assigned twice by the line's commands still do.
#[test]
fn the_shared_reader_reads_own_words_for_the_l_k3_hooks_too() {
    let text = [
        "python3 - <<'EOF'\ns = 1\ns = 2\nEOF",
        "python3 -c \"x=1; x=2; print(x)\"",
        "git commit -m 'say git \"reset\" later'",
    ];
    let mut all = Vec::new();
    for name in [
        "deny-dangerous-git",
        "deny-no-verify",
        "deny-no-verify-code-run",
    ] {
        all.extend(wrong(name, &text, 0, ""));
    }
    all.extend(wrong(
        "deny-dangerous-git",
        &["git re\"set\" --hard", "P=status; P=reset; git $P --hard"],
        2,
        "L-K3",
    ));
    all.extend(wrong(
        "deny-no-verify",
        &["git com\"mit\" -n -m x"],
        2,
        "L-K3",
    ));
    assert!(all.is_empty(), "{}", all.join("\n"));
}
