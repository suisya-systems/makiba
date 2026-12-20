//! Issue 2489: each call of makibad's words model (Issue 1569) is recorded in `usage_calls` with
//! no task and no launch, role `words`, by model, and `makiba status --json` `usage.overhead`
//! shows it; `usage.tasks` holds none of it. The counts and the model are read from the
//! program's result (`modelUsage` per model, else the top-level `usage` with model `unknown`),
//! also from a call that failed but printed a result.
//!
//! The pass is driven in this process with a stand-in `gh`, a stand-in boundary and a stand-in
//! model program, as tests/words_model_1569.rs has them.

mod common;

use makiba::daemon::prepare::Places;
use makiba::daemon::review::Programs;
use makiba::daemon::translate::{Translate, setting};
use makiba::db::writer::{NewEvent, StateWriter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(120);

/// The stand-in model: the word in capitals in the title chooses what its result carries.
const MODEL: &str = r#"#!/bin/sh
input=$(cat)
n=$(printf '%s\n' "$input" | sed -n 's/^BODY-\([0-9]*\)$/\1/p')
ok='{\"title\":\"\\u984c\",\"summary\":\"\\u8981\\u7d04\"}'
case "$input" in
  *TOPLEVEL*)
    printf '{"type":"result","is_error":false,"session_id":"s-%s","result":"%s","usage":{"input_tokens":4,"output_tokens":2,"cache_creation_input_tokens":1,"cache_read_input_tokens":6}}\n' "$n" "$ok" ;;
  *BROKEN*)
    printf '{"type":"result","is_error":true,"session_id":"s-%s","result":"x","modelUsage":{"claude-haiku-test":{"inputTokens":3,"outputTokens":1,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}}\n' "$n"
    exit 1 ;;
  *NOUSAGE*)
    printf '{"type":"result","is_error":false,"result":"%s"}\n' "$ok" ;;
  *)
    printf '{"type":"result","is_error":false,"session_id":"s-%s","result":"%s","usage":{"input_tokens":999,"output_tokens":999},"modelUsage":{"claude-haiku-test":{"inputTokens":7,"outputTokens":3,"cacheReadInputTokens":20,"cacheCreationInputTokens":5},"claude-other-test":{"inputTokens":1,"outputTokens":1,"cacheReadInputTokens":0,"cacheCreationInputTokens":0}}}\n' "$n" "$ok" ;;
esac
"#;

const GH: &str = r#"#!/bin/sh
printf '{"body":"BODY-%s\\nThe body."}\n' "$3"
"#;

const BOUNDARY: &str = r#"#!/bin/sh
while [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let tmp = common::exe::private_folder("words-usage-");
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (state, bin) = (root.join("state"), root.join("bin"));
        for d in [&state, &bin] {
            std::fs::create_dir_all(d).unwrap();
        }
        for (name, script) in [("claude", MODEL), ("gh", GH), ("bwrap", BOUNDARY)] {
            common::exe::write(&bin.join(name), script);
        }
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
            .unwrap();
        let org = Org {
            _tmp: tmp,
            state,
            w,
        };
        org.event(
            "config_set",
            json!({"project": "", "key": "conversation_language", "value": "ja"}),
        );
        org
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.state.parent().unwrap().join("bin").join(name)
    }

    fn translate(&self) -> Translate {
        let programs = Programs {
            other: self.bin("no-codex"),
            same: self.bin("claude"),
            boundary: self.bin("bwrap"),
        };
        Translate::new(
            Places::from_env(&self.state),
            programs,
            self.bin("gh").to_string_lossy().into_owned(),
            setting(None),
        )
        .without_waits()
    }

    fn event(&self, kind: &str, payload: Value) {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("secretary"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    fn scan(&self, candidates: &[(i64, &str)]) {
        let candidates: Vec<Value> = candidates
            .iter()
            .map(|(n, title)| {
                json!({"repo": "acme/widget", "issue": n, "title": title, "clause_id": "G1",
                       "clause_heading": "Goal", "why": "priority medium", "size": "S",
                       "size_estimated": true, "recommended": false, "forwarded": false})
            })
            .collect();
        self.event(
            "work_discovery_scanned",
            json!({"trigger": "interval", "status": "candidates_found", "error": null,
                   "candidate_count": candidates.len(), "truncated_count": 0,
                   "input_truncated": "", "candidates": candidates,
                   "candidates_not_recorded": 0, "left_out": [],
                   "left_out_not_recorded": 0}),
        );
    }

    /// One job from its choice to its end; false when the pass chose none.
    fn one(&self, t: &mut Translate) -> bool {
        t.pass(&self.w).unwrap();
        if !t.busy() {
            return false;
        }
        let started = Instant::now();
        while t.busy() {
            assert!(started.elapsed() < WATCHDOG, "the job hangs");
            std::thread::sleep(Duration::from_millis(5));
            t.pass(&self.w).unwrap();
        }
        true
    }

    fn usage(&self) -> Value {
        makiba::status_local::read(&self.state.join("state.db")).unwrap()["usage"].clone()
    }
}

fn row<'a>(usage: &'a Value, model: &str) -> &'a Value {
    usage["overhead"]["by_role"]
        .as_array()
        .unwrap_or_else(|| panic!("no overhead.by_role in {usage}"))
        .iter()
        .find(|r| r["role"] == "words" && r["model"] == model)
        .unwrap_or_else(|| panic!("no words {model} row in {usage}"))
}

/// input, output, cache write, cache read, calls.
fn sums(v: &Value) -> [Value; 5] {
    ["input", "output", "cache_write", "cache_read", "calls"].map(|k| v[k].clone())
}

fn no_task_holds_it(usage: &Value) {
    let tasks = usage["tasks"].as_array().cloned().unwrap_or_default();
    assert!(
        tasks.iter().all(|t| t["by_role"]
            .as_array()
            .is_none_or(|rows| rows.iter().all(|r| r["role"] != "words"))),
        "a task holds words: {usage}"
    );
}

/// 1. A call's `modelUsage` is recorded per model as overhead, role `words`; the top-level total
///    is not counted beside it; two calls add up.
#[test]
fn a_calls_model_usage_is_overhead_by_model() {
    let org = Org::new();
    org.scan(&[(1, "One 1"), (2, "One 2")]);
    let mut t = org.translate();
    while org.one(&mut t) {}
    let usage = org.usage();
    assert_eq!(
        sums(row(&usage, "claude-haiku-test")),
        [json!(14), json!(6), json!(10), json!(40), json!(2)],
        "{usage}"
    );
    assert_eq!(
        sums(row(&usage, "claude-other-test")),
        [json!(2), json!(2), json!(0), json!(0), json!(2)],
        "{usage}"
    );
    no_task_holds_it(&usage);
}

/// 2. A result with no `modelUsage` records its top-level `usage` under the model `unknown`.
#[test]
fn a_result_with_no_model_usage_is_recorded_as_unknown() {
    let org = Org::new();
    org.scan(&[(1, "TOPLEVEL 1")]);
    let mut t = org.translate();
    while org.one(&mut t) {}
    let usage = org.usage();
    assert_eq!(
        sums(row(&usage, "unknown")),
        [json!(4), json!(2), json!(1), json!(6), json!(1)],
        "{usage}"
    );
    no_task_holds_it(&usage);
}

/// 3. A call that failed but printed a result records it; one that printed no counts records
///    nothing.
#[test]
fn a_failed_call_that_printed_a_result_is_recorded() {
    let org = Org::new();
    org.scan(&[(1, "BROKEN 1"), (2, "NOUSAGE 2")]);
    let mut t = org.translate();
    for _ in 0..2 {
        assert!(org.one(&mut t));
    }
    let usage = org.usage();
    assert_eq!(
        sums(row(&usage, "claude-haiku-test")),
        [json!(3), json!(1), json!(0), json!(0), json!(1)],
        "{usage}"
    );
    let rows = usage["overhead"]["by_role"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{usage}");
    no_task_holds_it(&usage);
}
