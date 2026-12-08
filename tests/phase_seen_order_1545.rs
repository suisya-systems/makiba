//! Issue 1545: the mark of what the person has looked at only moves forward, so a line shown
//! earlier and run later brings nothing back, and it names no event that is not there yet.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, sha256_hex};
use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::sync::Arc;

const PERSON_KEY: &str = "person-key-1545-order";

#[test]
fn a_mark_does_not_move_back_nor_past_the_newest_event() {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('person', 'person', ?1)",
            [sha256_hex(PERSON_KEY)],
        )
        .unwrap();
    let event = || {
        w.append_event(&NewEvent {
            kind: "run_taken",
            actor: Some("makibad"),
            payload: Some(&json!({})),
            ..Default::default()
        })
        .unwrap()
    };
    let (earlier, later) = (event(), event());
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let config = |action: &str, value: Option<i64>| -> Result<Value, String> {
        let mut args = json!({"action": action, "key": "phase_seen", "project": "acme"});
        if let Some(v) = value {
            args["value"] = json!(v.to_string());
        }
        door.handle(Some(PERSON_KEY), "config", args, None, false)
            .map_err(|e| format!("{e:?}"))
    };
    let mark = || config("get", None).unwrap()["value"].clone();

    config("set", Some(later)).unwrap();
    let answer = config("set", Some(earlier)).unwrap();
    assert_eq!(answer["value"], json!(later.to_string()));
    assert_eq!(mark(), json!(later.to_string()));

    let ahead = config("set", Some(1_000_000));
    assert!(ahead.is_err(), "{ahead:?}");
    assert_eq!(mark(), json!(later.to_string()));
}
