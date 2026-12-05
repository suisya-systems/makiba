//! Issue 1226: the settings makibad writes for a worker's and the curator's launch turn off the
//! agent program's input suggestions, so an idle input line holds no line that no one typed.
//!
//! Claude Code reads `promptSuggestionEnabled` from its settings: "When false, prompt
//! suggestions are disabled" (its settings schema, read in the installed binary of 2.1.337).
//! The settings are the file the Claude Code module writes for a launch (as `prepare.rs` calls
//! it), on top of the role's `roles/<role>/settings.json`.

use makiba::agents::{self, Role, TaskSettings};
use serde_json::Value;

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
        allowed_hosts: Some(vec!["example.com".into()]),
    };
    agents::by_name("claude_code")
        .unwrap()
        .write_task_settings(&file, &task)
        .unwrap();
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn a_workers_settings_turn_prompt_suggestions_off() {
    let settings = built(Role::Worker);
    assert_eq!(
        settings.get("promptSuggestionEnabled"),
        Some(&Value::Bool(false)),
        "a worker's settings must set promptSuggestionEnabled to false"
    );
}

#[test]
fn the_curators_settings_turn_prompt_suggestions_off() {
    let settings = built(Role::Curator);
    assert_eq!(
        settings.get("promptSuggestionEnabled"),
        Some(&Value::Bool(false)),
        "the curator's settings must set promptSuggestionEnabled to false"
    );
}
