//! Declared test of Issue 1272: `makiba screen model` fills a row's `age_words` from the entry's
//! `age_s` (seconds, minutes, hours, days, rounded down) and the top's `updated_words` from the
//! heartbeat's age, in the person's language.

use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

/// The time `secs` seconds before `NOW_MS`, as the status read writes a time.
fn before(secs: i64) -> String {
    // 2026-11-20T00:00:00Z is 4 days and 10 hours before NOW_MS.
    let from_start = 4 * 86_400 + 10 * 3_600 - secs;
    format!(
        "2026-11-{:02}T{:02}:{:02}:{:02}.000Z",
        20 + from_start / 86_400,
        from_start / 3_600 % 24,
        from_start / 60 % 60,
        from_start % 60
    )
}

/// One entry of each list that has an age, `secs` old, and one of each list that has none.
fn status(secs: i64) -> Value {
    let at = before(secs);
    let run = |task: &str, status: &str, stage: &str, range: Option<i64>| {
        json!({"task_id": task, "kind": "code", "project": "loom", "status": status,
               "stage": stage, "title": format!("Task {task}"), "since": at, "issue": null,
               "range_id": range, "notice": null})
    };
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": before(3), "running": true},
        "projects": [{"slug": "loom", "repo": "example-org/loom", "default_branch": "main"}],
        "runs": [run("r-11", "in_use", "verified", Some(1)),
                 run("o-1", "in_use", "verified", None),
                 run("o-2", "failed", "failed", None)],
        "terminals": [{"role": "secretary", "name": "secretary", "state": "working",
                       "since": at},
                      {"role": "worker", "name": "w-o-1", "state": "working", "since": at}],
        "anomalies": [{"task_id": null, "rule": "binary_replaced", "since": at,
                       "notice": null}],
        "pending": [{"id": 21, "task_id": null, "kind": "question", "question": "Question?",
                     "status": "escalated", "created_at": at, "context": {}, "range_id": null}],
        "pull_requests": [{"repo": "example-org/loom", "pr": 101, "task_id": "o-1",
                           "title": "PR 101", "ci": "running", "state": "open",
                           "merge_order": []}],
        "ranges": [{"id": 1, "project": "loom", "status": "active", "issues": [11],
                    "approved_at": "2026-11-20T00:00:00.000Z", "budget": {}, "used": {},
                    "skipped": [], "candidates": [], "stops": [],
                    "items": [{"issue": 11, "title": "Issue 11", "place": "in_work",
                               "stage": "at_work", "since": at, "task_id": "r-11"}]}],
        "next_work": {"status": "candidates_found", "candidates": [
            {"repo": "example-org/loom", "issue": 30, "title": "Candidate 30"}],
            "left_out": []}
    })
}

fn model(status: &Value, lang: &str) -> Value {
    screen::model(status, NOW_MS, &Words::new(lang))
}

/// The entries that have an age, by where the model holds them.
const AGED: [&str; 7] = [
    "/answers/entries/0",
    "/failures/rows/0",
    "/band/rows/0",
    "/ranges/0/items/0",
    "/ranges/0/active/0",
    // The run in use; the one that did not start comes first and has no time.
    "/one_off/1",
    "/conv",
];

#[test]
fn every_entry_with_an_age_says_it() {
    let m = model(&status(120), "en");
    for path in AGED {
        let e = m
            .pointer(path)
            .unwrap_or_else(|| panic!("no entry at {path}: {m}"));
        assert_eq!(e["age_s"], 120, "{path}: {e}");
        assert_eq!(e["row"]["age_words"], "2 min", "{path}");
    }
}

#[test]
fn the_unit_follows_the_age_rounded_down() {
    // The Japanese is written as escapes: tools/check_language.py allows none under tests/.
    let cases = [
        (0, "0 s", "0 \u{79d2}"),
        (59, "59 s", "59 \u{79d2}"),
        (60, "1 min", "1 \u{5206}"),
        (3_599, "59 min", "59 \u{5206}"),
        (3_600, "1 h", "1 \u{6642}\u{9593}"),
        (86_399, "23 h", "23 \u{6642}\u{9593}"),
        (86_400, "1 d", "1 \u{65e5}"),
        (200_000, "2 d", "2 \u{65e5}"),
    ];
    for (secs, en, ja) in cases {
        for (lang, want) in [("en", en), ("ja", ja)] {
            let m = model(&status(secs), lang);
            let e = &m["answers"]["entries"][0];
            assert_eq!(e["age_s"], secs, "the fixture's time");
            assert_eq!(e["row"]["age_words"], want, "{secs} s in {lang}");
        }
    }
}

#[test]
fn a_row_with_no_age_says_none() {
    let m = model(&status(120), "en");
    for path in ["/ranges/0", "/ready/rows/0", "/pull_requests/0"] {
        let e = m
            .pointer(path)
            .unwrap_or_else(|| panic!("no entry at {path}: {m}"));
        assert!(e["row"].is_object(), "{path}: {e}");
        assert_eq!(e["row"]["age_words"], Value::Null, "{path}");
    }
}

#[test]
fn the_top_says_when_it_was_updated_while_makibad_runs() {
    let s = status(120);
    assert_eq!(model(&s, "en")["top"]["updated_words"], "updated 3 s ago");
    assert_eq!(
        model(&s, "ja")["top"]["updated_words"],
        "3 \u{79d2}\u{524d}\u{306b}\u{66f4}\u{65b0}"
    );
    let mut stopped = s.clone();
    stopped["makibad"]["running"] = json!(false);
    assert_eq!(model(&stopped, "en")["top"]["updated_words"], Value::Null);
    let mut no_beat = s;
    no_beat["makibad"]["heartbeat_at"] = Value::Null;
    assert_eq!(model(&no_beat, "en")["top"]["updated_words"], Value::Null);
}
