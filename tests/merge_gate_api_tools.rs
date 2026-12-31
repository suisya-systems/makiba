//! `makiba hook merge-gate` refuses a call to the GitHub API, and its refusal names the makiba tools
//! that make such a call: issue, pull, job_log and merge.

use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

/// The exit code and standard error of the hook on a Bash call of `command`.
fn hook(command: &str) -> (Option<i32>, String) {
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "merge-gate"])
        .env_clear()
        .env("HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_refused_api_call_names_the_tools_that_make_it() {
    const URL: &str = "https://api.github.com/repos/o/r/pulls/7";
    let commands = [
        format!("curl -s {URL}"),
        format!("wget -qO- {URL}"),
        format!("bash -c 'curl -s {URL}'"),
    ];
    let without: Vec<_> = commands
        .iter()
        .map(|c| (c, hook(c)))
        .filter(|(_, (code, said))| {
            *code != Some(2)
                || !["issue", "pull", "job_log", "merge"]
                    .iter()
                    .all(|tool| said.contains(&format!("mcp__makiba__{tool}")))
        })
        .collect();
    assert!(
        without.is_empty(),
        "no refusal that names the tools: {without:#?}"
    );
}
