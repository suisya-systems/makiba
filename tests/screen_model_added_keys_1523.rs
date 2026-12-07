//! Declared test of Issue 1523: a key only added to the screen model passes the comparison with
//! the recording of `screen_rows_1262.rs`, also inside an entry of a list, while a value of the
//! recording that the model changes or no longer sends is still reported. It runs the comparison
//! of that file itself, included as a module, not a copy of it.

#[path = "screen_rows_1262.rs"]
mod rows;

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds, the time the recording was taken at.
const NOW_MS: i64 = 1_795_514_400_000;

fn sent() -> Value {
    screen::model(&rows::fixture(), NOW_MS, &Words::new("en"))
}

/// Adds the key `zz_added` to every object of `v` at any depth and counts them. The maps whose
/// keys are data (`failed_in` by project, `places` by place) are left as they are.
fn add_a_key(v: &mut Value, added: &Value, count: &mut usize) {
    match v {
        Value::Object(o) => {
            for (k, e) in o.iter_mut() {
                if k != "failed_in" && k != "places" {
                    add_a_key(e, added, count);
                }
            }
            assert!(o.insert("zz_added".into(), added.clone()).is_none());
            *count += 1;
        }
        Value::Array(a) => a.iter_mut().for_each(|e| add_a_key(e, added, count)),
        _ => {}
    }
}

/// `change` really changes the model, and what is reported is under `at`.
fn is_reported(at: &str, change: impl FnOnce(&mut Value)) {
    let before = sent();
    let mut m = before.clone();
    change(&mut m);
    assert_ne!(m, before, "{at}: the change changed nothing");
    let lost = rows::differs_from_the_recording(&m);
    assert!(!lost.is_empty(), "{at}: not reported");
    assert!(lost.iter().all(|l| l.starts_with(at)), "{at}: {lost:#?}");
}

fn object<'a>(m: &'a mut Value, at: &str) -> &'a mut serde_json::Map<String, Value> {
    m.pointer_mut(at).unwrap().as_object_mut().unwrap()
}

fn list<'a>(m: &'a mut Value, at: &str) -> &'a mut Vec<Value> {
    m.pointer_mut(at).unwrap().as_array_mut().unwrap()
}

#[test]
fn the_model_as_sent_holds_the_recording() {
    assert_eq!(
        rows::differs_from_the_recording(&sent()),
        Vec::<String>::new()
    );
}

#[test]
fn a_key_added_anywhere_is_not_reported() {
    for added in [
        Value::Null,
        json!("added words"),
        json!({"nested": [1, {"deeper": null}]}),
    ] {
        let mut m = sent();
        let mut count = 0;
        add_a_key(&mut m, &added, &mut count);
        assert!(count > 100, "{count}");
        for inside_a_list in ["/one_off/0", "/ranges/0/items/0", "/failures/rows/0"] {
            let e = m.pointer(inside_a_list).unwrap();
            assert_eq!(e.get("zz_added"), Some(&added), "{inside_a_list}");
        }
        assert_eq!(
            rows::differs_from_the_recording(&m),
            Vec::<String>::new(),
            "{added}"
        );
    }
}

#[test]
fn a_changed_value_is_reported() {
    is_reported("/one_off/0/task_id", |m| {
        m["one_off"][0]["task_id"] = json!("changed");
    });
    is_reported("/top/organization", |m| {
        m["top"]["organization"] = Value::Null;
    });
}

#[test]
fn a_removed_key_is_reported_also_one_recorded_as_null() {
    is_reported("/top/organization", |m| {
        assert!(object(m, "/top").remove("organization").is_some());
    });
    // Reading the missing key would give null, which is what was recorded.
    is_reported("/answers/entries/0/background", |m| {
        let e = object(m, "/answers/entries/0");
        assert_eq!(e.remove("background"), Some(Value::Null));
    });
}

#[test]
fn a_list_of_another_length_or_order_is_reported() {
    is_reported("/pull_requests", |m| {
        list(m, "/pull_requests").pop().unwrap();
    });
    is_reported("/pull_requests", |m| {
        list(m, "/pull_requests").remove(0);
    });
    is_reported("/pull_requests", |m| {
        let l = list(m, "/pull_requests");
        l.push(l[0].clone());
    });
    is_reported("/pull_requests", |m| list(m, "/pull_requests").swap(0, 1));
}

#[test]
fn a_new_entry_of_a_map_keyed_by_data_is_reported() {
    is_reported("/top/failed_in", |m| {
        object(m, "/top/failed_in").insert("warp".into(), json!(1));
    });
    is_reported("/ranges/0/places", |m| {
        object(m, "/ranges/0/places").insert("landed".into(), json!(1));
    });
}
