//! Issue 812: `language::conversation_language`, the value `status --json` carries as
//! `conversation_language` (Issue 770): the organization's setting, else the language of the
//! reading process's environment (spec section 13): the first non-empty of `LC_ALL`,
//! `LC_MESSAGES`, `LANG`, up to `_`, `.` or `@`, lower-cased, with `C` and `POSIX` read as `en`;
//! none when the environment names none.
//!
//! The environment is the process's, so this file holds one test, which sets it step by step.

use makiba::daemon::language::conversation_language;
use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::Connection;
use serde_json::json;

const VARS: [&str; 3] = ["LC_ALL", "LC_MESSAGES", "LANG"];

/// Set the three variables, `None` removing one; then the language `conversation_language` gives.
fn with_env(
    w: &StateWriter,
    lc_all: Option<&str>,
    messages: Option<&str>,
    lang: Option<&str>,
) -> Option<String> {
    // SAFETY: this file holds one test, so no other thread of this process reads the environment.
    unsafe {
        for (name, value) in VARS.iter().zip([lc_all, messages, lang]) {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
    }
    conversation_language(w.conn()).unwrap()
}

#[test]
fn conversation_language_falls_back_to_the_environment_and_normalizes_it() {
    let w = StateWriter::new(Connection::open_in_memory().unwrap()).unwrap();
    let some = |s: &str| Some(s.to_string());

    // No setting: the environment, LC_ALL first, cut at `_`, `.` or `@`, lower-cased.
    assert_eq!(
        with_env(&w, Some("ja_JP.UTF-8"), Some("fr_FR"), Some("de_DE")),
        some("ja")
    );
    assert_eq!(with_env(&w, None, Some("fr_FR"), Some("de_DE")), some("fr"));
    assert_eq!(with_env(&w, None, None, Some("de_DE@euro")), some("de"));
    assert_eq!(with_env(&w, None, None, Some("EN_US")), some("en"));
    // An empty variable is passed over.
    assert_eq!(
        with_env(&w, Some(""), Some(""), Some("ja_JP.UTF-8")),
        some("ja")
    );

    // `C` and `POSIX` are English, with or without a codeset.
    for c in ["C", "POSIX", "C.UTF-8"] {
        assert_eq!(
            with_env(&w, Some(c), None, Some("ja_JP")),
            some("en"),
            "LC_ALL={c}"
        );
    }

    // No language anywhere: none, which `status --json` prints as null.
    assert_eq!(with_env(&w, None, None, None), None);
    assert_eq!(with_env(&w, Some(""), Some(""), Some("")), None);

    // The organization's setting wins over the environment, and over none.
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": "", "key": "conversation_language", "value": "ja"})),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(with_env(&w, Some("C"), None, None), some("ja"));
    assert_eq!(with_env(&w, None, None, None), some("ja"));
}
