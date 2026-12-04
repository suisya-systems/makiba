//! Issue 1048: the secretary's conversation-language reminder (Issue 1018) also follows a tool
//! call that failed.
//!
//! Claude Code runs `PostToolUse` only after a tool call that ran; a failed call fires
//! `PostToolUseFailure` instead. The secretary's settings, as written for its launch, run
//! `makiba hook conversation-language` on that event for every tool, and the worker's and the
//! curator's do not. The hook answers such a payload with the line naming the language as the
//! event's `additionalContext`.

use makiba::agents::{self, Role, TaskSettings};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

const NAME: &str = "hook conversation-language";
const EVENT: &str = "PostToolUseFailure";

/// The settings the Claude Code module writes for a launch of `role`.
fn built(role: Role) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    let task = TaskSettings {
        role: Some(role),
        write_dirs: vec!["/org/workplace".into()],
        deny_dirs: vec!["/org/base".into()],
        deny_files: vec!["/org/state.db".into()],
        deny_write_dirs: vec!["/org/share".into()],
        deny_write_files: vec![],
        allowed_hosts: None,
    };
    agents::by_name("claude_code")
        .unwrap()
        .write_task_settings(&file, &task)
        .unwrap();
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The matchers of the groups of `settings` that run the hook on `EVENT`, one per command.
fn ours(settings: &Value) -> Vec<Option<String>> {
    settings["hooks"][EVENT]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| {
            let matcher = g["matcher"].as_str().map(String::from);
            g["hooks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|h| h["command"].as_str().is_some_and(|c| c.ends_with(NAME)))
                .map(move |_| matcher.clone())
        })
        .collect()
}

#[test]
fn the_secretary_settings_run_it_after_a_failed_tool_call() {
    let found = ours(&built(Role::Secretary));
    assert_eq!(found.len(), 1, "secretary {EVENT}: {found:?}");
    assert!(
        matches!(found[0].as_deref(), None | Some("") | Some("*")),
        "{EVENT} must match every tool: {found:?}"
    );
    for role in [Role::Worker, Role::Curator] {
        assert!(ours(&built(role)).is_empty(), "{role:?} {EVENT}");
    }
}

#[test]
fn the_hook_answers_a_failed_tool_call_with_the_line() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    let person = issue_key(&w, makiba::spec::Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(makiba::base::stub::Stub::new()), "fake".into());
    let args = json!({"action": "set", "key": "conversation_language", "value": "ja"});
    let r = door.handle(Some(&person), "config", args, None, false);
    assert!(r.is_ok(), "config set conversation_language ja: {r:?}");

    let payload = json!({"hook_event_name": EVENT, "tool_name": "Bash",
        "tool_input": {"command": "cargo test"}, "error": "Exit code 101: test failed"});
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "conversation-language"])
        .env("MAKIBA_STATE_DIR", &dir)
        .env("LC_ALL", "C")
        .env("LC_MESSAGES", "C")
        .env("LANG", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = c.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let out = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("not one JSON object ({e}): {out:?}"));
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], EVENT, "{v}");
    let line = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_else(|| panic!("no additionalContext: {v}"));
    let sentence = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/locale/conversation/ja.md"),
    )
    .unwrap();
    assert!(line.contains("conversation_language"), "{line:?}");
    assert!(line.contains("ja"), "{line:?}");
    assert!(line.contains(sentence.trim()), "{line:?}");
}
