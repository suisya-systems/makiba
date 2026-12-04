//! `makiba hook conversation-language` (Issue 1018): a `UserPromptSubmit`, `PostToolUse` and
//! `PostToolUseFailure` (Issue 1048) hook on the secretary. On every turn, after every tool call
//! that ran and after one that failed, it adds one line naming the
//! organization's `conversation_language` to the secretary's context, so that a reply to the
//! person written after a run of English tool output, agents' messages or a brief stays in that
//! language. Issue 770 holds only the first reply after a launch.
//!
//! The language is the one `status` gives: the setting, read from `state.db` in
//! `MAKIBA_STATE_DIR` (the secretary's launch names `makibad`'s folder), else `makibad`'s
//! environment language, which the launch carries in `language::FALLBACK_ENV`. When it is null,
//! or the database cannot be read, nothing is added.
//!
//! It reminds; it does not check the reply. It never refuses: it exits 0 on every input, as
//! premise-check does. Unlike premise-check it does not skip messages wrapped for the secretary:
//! the turns a channel message starts are where the replies drifted.

use serde_json::{Value, json};
use std::io::Read;
use std::process::ExitCode;

/// The line added for `code`.
pub fn line(code: &str) -> String {
    let mut s = format!(
        "CONVERSATION_LANGUAGE={code}: write every reply to the person in this language (conversation_language), whatever the language of the tool output, agents' messages or briefs; text for agents stays English."
    );
    if let Some(sentence) =
        crate::daemon::language::sentence(crate::daemon::language::CONVERSATION, code)
    {
        s.push(' ');
        s.push_str(sentence);
    }
    s
}

/// The language in force, or None when it is null or cannot be read.
fn language() -> Option<String> {
    let path = crate::daemon::state_dir().join("state.db");
    if !path.is_file() {
        return None;
    }
    let conn =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    match crate::daemon::language::get(&conn, "", "conversation_language").ok()? {
        Some(code) => Some(code),
        // makibad's own fallback, as `status` reads it, not this terminal's locale.
        None => std::env::var(crate::daemon::language::FALLBACK_ENV)
            .ok()
            .filter(|v| !v.is_empty()),
    }
}

/// Read the payload; print the line as the event's `additionalContext`. Always exit 0.
pub fn main() -> ExitCode {
    let mut raw = Vec::new();
    if std::io::stdin().read_to_end(&mut raw).is_ok()
        && let Ok(Value::Object(p)) = serde_json::from_slice::<Value>(&raw)
        && let Some(Value::String(event)) = p.get("hook_event_name")
        && let Some(code) = language()
    {
        let out = json!({"hookSpecificOutput": {
            "hookEventName": event, "additionalContext": line(&code)}});
        println!("{out}");
    }
    ExitCode::SUCCESS
}
