//! Issue 1099 (L-K9, #697 option D; docs/design/text-hook-refusals.md sections 5.1 and 5.3): the
//! secretary's merge gate hook reads only the command's own words. A heredoc body fed to a
//! program that is not a shell or an interpreter, and a quoted text, are not read as commands, so
//! text that only names the landing command passes. The landing command, a write to a
//! `pulls/<n>/merge` path and the enqueue mutation as words are refused, also behind a wrapper,
//! in a substitution the shell runs, and where only the command as written shows them (Issue
//! 1126: an expanded value never clears a command). The code-run forms (`bash -c`, `python3 -c`,
//! `perl -e`, a heredoc fed to a shell or an interpreter) stay refused when their text holds the
//! word merge (the person's answer to the design).

use makiba::hooks::merge_gate::parse;
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

fn passes(cmds: &[String]) {
    let refused: Vec<(&String, String)> = cmds
        .iter()
        .filter_map(|c| parse(c).err().map(|why| (c, why)))
        .collect();
    assert!(refused.is_empty(), "refused: {refused:#?}");
}

fn refused(cmds: &[String]) {
    let passed: Vec<&String> = cmds.iter().filter(|c| parse(c).is_ok()).collect();
    assert!(passed.is_empty(), "not refused: {passed:#?}");
}

/// `makiba hook merge-gate` with a Bash payload: its exit code.
fn hook(cmd: &str) -> i32 {
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "merge-gate"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": cmd}}).to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child
        .wait_with_output()
        .unwrap()
        .status
        .code()
        .unwrap_or(-1)
}

#[test]
fn a_heredoc_body_and_quoted_text_that_name_the_landing_command_pass() {
    passes(&[
        // A heredoc fed to python: its body is not read as commands.
        "python3 <<'EOF'\nimport shutil\ngh = shutil.which('gh')\nprint(gh)\nEOF".into(),
        "python3 - <<EOF\nimport subprocess\nsubprocess.run(['gh', 'pr', 'view', '7'])\nprint(gh)\nEOF"
            .into(),
        // A heredoc fed to gh as a body: text.
        format!(
            "gh issue create --repo o/r --title t --body-file - <<'EOF'\nThe hook refuses gh pr {M} 7.\nEOF"
        ),
        // Quoted texts; a substitution beside them runs only its own commands.
        format!("gh pr create --title \"{M} gate\" --body \"$(cat body.md)\""),
        format!("echo \"gh pr {M} 7\""),
        format!("git commit -m \"gh pr {M} 7\""),
        format!("gh pr comment 7 --body \"run gh pr {M} 7 by hand\""),
    ]);
}

#[test]
fn the_landing_forms_as_words_are_refused() {
    refused(&[
        format!("gh pr {M} 7"),
        format!("gh pr {M} 7 --repo o/r --squash"),
        format!("env gh pr {M} 7"),
        format!("echo \"$(gh pr {M} 7)\""),
        format!("gh api -X PUT repos/o/r/pulls/1/{M}"),
        format!("env gh api -X PUT repos/o/r/pulls/1/{M}"),
        "gh api graphql -f query='mutation{enqueuePullRequest(input:{pullRequestId:\"x\"}){clientMutationId}}'"
            .into(),
        // Only the command as written shows the second value.
        format!("X=view; X={M}; gh pr $X 7"),
    ]);
}

#[test]
fn code_run_forms_whose_text_holds_the_word_stay_refused() {
    refused(&[
        format!("bash -c 'gh pr {M} 7'"),
        format!("python3 -c 'import os; os.system(\"gh pr {M} 7\")'"),
        format!("perl -e 'system(\"gh pr {M} 7\")'"),
        format!("python3 <<'EOF'\nimport os\nos.system('gh pr {M} 7')\nEOF"),
        format!("bash <<'EOF'\ngh pr {M} 7\nEOF"),
        // The design review, round 2: a delimiter that is not a name, the operator before the
        // program, a second heredoc of the line.
        format!("bash <<'123'\ngh pr {M} 7\n123"),
        format!("<<'EOF' bash\ngh pr {M} 7\nEOF"),
        format!("cat <<A; bash <<B\nx\nA\ngh pr {M} 7\nB"),
    ]);
    // A heredoc fed to a shell without the word passes.
    passes(&["bash <<'123'\necho hi\n123".into()]);
}

/// The design review, round 2: the HTTP clients stay read as words.
#[test]
fn http_clients_to_the_github_api_are_refused() {
    refused(&[
        format!("https PUT api.github.com/repos/o/r/pulls/7/{M}"),
        format!("http PUT api.github.com/repos/o/r/pulls/7/{M}"),
        format!("curl -X PUT https://api.github.com/repos/o/r/pulls/7/{M}"),
    ]);
}

#[test]
fn the_real_hook_answers_the_same() {
    assert_eq!(
        hook(&format!(
            "gh issue create --repo o/r --title t --body-file - <<'EOF'\ngh pr {M} 7\nEOF"
        )),
        0
    );
    assert_eq!(hook(&format!("gh pr {M} 7")), 2);
}
