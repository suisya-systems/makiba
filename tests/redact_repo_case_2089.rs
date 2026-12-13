//! Issue 2089: the merge-gate hook's refusal (step S-28) hides a private repository's name in any
//! letter case. The name is matched in any letter case when a title or body is judged, so the
//! command the refusal shows as Matched may hold it in another case than the list does.
//!
//! Stand-in values only.

mod common;

use makiba::hooks::private_strings::{self, Kind, Known};
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// The listed name, and the same name as the command writes it.
const LISTED: &str = "Standin-Org/private-tool-2089";
const WRITTEN: &str = "standin-ORG/Private-Tool-2089";

/// What is wrong with the hook's answer to `command` with `list` in makibad's hooks folder: it
/// must be refused under S-28 and show the name's kind, and never the name.
fn wrong(list: &[Known], command: &str) -> Option<String> {
    let root = common::exe::private_folder("gate-repo-case-");
    let secretary = root.path().join("secretary");
    let tmp = root.path().join("tmp");
    let state = root.path().join("state");
    for d in [&secretary, &tmp] {
        std::fs::create_dir_all(d).unwrap();
    }
    private_strings::write(&state.join("git-hooks"), list).unwrap();
    let payload = json!({
        "tool_name": "Bash",
        "cwd": secretary.display().to_string(),
        "tool_input": {"command": command},
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "merge-gate"])
        .current_dir(&secretary)
        .env_remove("MAKIBA_REFUSAL_RECORD")
        .env_remove("MAKIBA_SECRETARY_READS")
        .env("TMPDIR", &tmp)
        .env("CLAUDE_PROJECT_DIR", &secretary)
        .env("MAKIBA_STATE_DIR", &state)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    // The hook may refuse before it has read everything.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    let out = child.wait_with_output().expect("wait for makiba");
    let err = String::from_utf8_lossy(&out.stderr);
    let statement = makiba::lines::ENTRIES
        .iter()
        .find(|e| e.id == "S-28")
        .expect("S-28 is an entry of src/lines.rs")
        .statement;
    let why = if out.status.code() != Some(2) {
        "not refused"
    } else if !err.contains(&format!("(line S-28: {statement})")) {
        "not refused under S-28"
    } else if err
        .to_ascii_lowercase()
        .contains(&LISTED.to_ascii_lowercase())
    {
        "the refusal shows the private name"
    } else if !err.contains(&format!("<{}>", Kind::PrivateRepo.words())) {
        "the name is not shown as its kind's words"
    } else {
        return None;
    };
    Some(format!("{command:?}: {why}: {err}"))
}

#[test]
fn a_private_name_in_another_case_is_refused_and_not_shown() {
    let known = |kind| Known {
        kind,
        value: LISTED.to_string(),
    };
    let repo = [known(Kind::PrivateRepo)];
    // git's user.name, listed earlier, may hold the same text as the repository's name.
    let both = [known(Kind::GitName), known(Kind::PrivateRepo)];
    let body = format!("gh issue comment 5 --body 'see {WRITTEN}'");
    let cases: [(&[Known], String); 4] = [
        (&repo, body.clone()),
        (&repo, format!("gh pr edit 5 --title 'Port from {WRITTEN}'")),
        // A short option's value glued to it: a letter stands before the name in the command.
        (&repo, format!("gh issue comment 5 -b{WRITTEN}")),
        (&both, body),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(list, command)| wrong(list, command))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
