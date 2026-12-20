//! Declared test of Issue 2388: `makiba screen model --sample` prints a real-shaped model with no
//! names of the person's work, one entry of every list the model has, built by the builder of
//! the live model (`screen::model`) from a sample status; and a field the live model sends that
//! the sample lacks fails here.

#[path = "screen_rows_1262.rs"]
mod rows;

use makiba::screen::{self, INTERFACE, Words};
use makiba::screen_sample;
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::{Command, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// 2026-11-24T10:00:00Z in milliseconds, the time `rows::fixture()` is written for.
const FIXTURE_NOW_MS: i64 = 1_795_514_400_000;

/// Objects whose keys are data (a project, a place), not fields: their keys are not paths.
fn keys_are_data(at: &str) -> bool {
    at == "/top/failed_in" || (at.starts_with("/ranges/") && at.ends_with("/places"))
}

/// Every key path of `v`, the entries of a list taken together under `[]`, and the paths of a
/// list that holds an entry (`/x[]` with no more) so an empty list in the sample is a gap.
fn paths(v: &Value, at: &str, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) if !keys_are_data(at) => {
            for (k, e) in o {
                out.insert(format!("{at}/{k}"));
                paths(e, &format!("{at}/{k}"), out);
            }
        }
        Value::Array(a) => {
            for e in a {
                out.insert(format!("{at}[]"));
                paths(e, &format!("{at}[]"), out);
            }
        }
        _ => {}
    }
}

fn path_set(v: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    paths(v, "", &mut out);
    out
}

fn live() -> Value {
    screen::model(&rows::fixture(), FIXTURE_NOW_MS, &Words::new("en"))
}

fn sample() -> Value {
    screen_sample::model(&Words::new("en"))
}

#[test]
fn every_field_and_list_of_the_live_model_is_in_the_sample() {
    let (live, sample) = (path_set(&live()), path_set(&sample()));
    let missing: Vec<_> = live.difference(&sample).collect();
    assert!(
        missing.is_empty(),
        "the live model sends what the sample lacks: {missing:#?}"
    );
}

#[test]
fn the_checker_reports_a_field_the_sample_lacks() {
    let mut s = sample();
    s["top"].as_object_mut().unwrap().remove("tiles").unwrap();
    for r in s["ranges"].as_array_mut().unwrap() {
        r["items"] = serde_json::json!([]);
    }
    let missing: Vec<_> = path_set(&live())
        .difference(&path_set(&s))
        .cloned()
        .collect();
    assert!(missing.iter().any(|p| p == "/top/tiles"), "{missing:?}");
    assert!(
        missing.iter().any(|p| p.starts_with("/ranges[]/items[]")),
        "{missing:?}"
    );
}

#[test]
fn the_sample_is_built_by_the_builder_of_the_live_model() {
    let want = screen::model(
        &screen_sample::status(),
        screen_sample::NOW_MS,
        &Words::new("en"),
    );
    assert_eq!(sample(), want);
}

/// Every string of `v`, and every key of an object.
fn texts(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|e| texts(e, out)),
        Value::Object(o) => {
            for (k, e) in o {
                out.push(k.clone());
                texts(e, out);
            }
        }
        _ => {}
    }
}

#[test]
fn the_sample_holds_no_name_of_the_status_the_test_reads() {
    // The names of `rows::fixture()` stand for the person's work: none of them is in the sample.
    let mut named = Vec::new();
    for p in rows::fixture()["projects"].as_array().unwrap() {
        named.push(p["slug"].as_str().unwrap().to_string());
    }
    let mut out = Vec::new();
    texts(&sample(), &mut out);
    texts(&screen_sample::status(), &mut out);
    for name in named {
        assert!(
            !out.iter().any(|t| t.contains(&name)),
            "the sample holds the name {name:?}"
        );
    }
    assert!(!out.iter().any(|t| t.contains("example-org")));
}

#[test]
fn the_verb_prints_the_sample_without_reading_a_state_dir() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-such-state");
    for (lang, words) in [("en", "en"), ("ja", "ja")] {
        let out = Command::new(MAKIBA)
            .args(["screen", "model", "--sample", "--lang", lang])
            .env("MAKIBA_STATE_DIR", &missing)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["interface"], serde_json::json!(INTERFACE));
        assert_eq!(v["model"], screen_sample::model(&Words::new(words)));
    }
    assert!(!missing.exists());
}

#[test]
fn a_sample_takes_no_other_part() {
    for part in ["history", "confirm"] {
        let out = Command::new(MAKIBA)
            .args(["screen", part, "--sample"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{part}: {out:?}");
    }
}
