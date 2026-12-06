//! Issue 1416: an answer card's recommended answer for every pending entry, not only a range's
//! stops. `pending add` stores `recommend_answer` (`yes`, `no` or `none`) in the context of any
//! entry; `makiba status --json` prints it on each `pending[]` row as stored (null when not set),
//! and `makiba screen model` gives `answers.entries[].recommended_answer` as `yes` or `no` from
//! the entry's own stored value, else null. A range stop's value is unchanged.
//!
//! No `makibad` runs here: the entries are added through a door in this process, and the real
//! binary prints the status and the model, as tests/screen_pr_bar_1407.rs does.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        for task in ["one-yes", "one-no", "one-none", "one-unset"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "acme",
                title: Some("A one-off task"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            root,
            door,
            secretary,
        }
    }

    fn call(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), verb, args.clone(), None, true)
            .unwrap_or_else(|e| panic!("{verb} {args} refused: {e:?}"))
    }

    /// Adds a design question of `task` with its five parts and `recommend_answer` when given,
    /// and escalates it; its id.
    fn escalated(&self, task: &str, recommend_answer: Option<&str>) -> i64 {
        let mut args = json!({"action": "add", "task": task,
                              "question": format!("Build the design of {task}?"),
                              "background": "The worker wrote a design.",
                              "if_yes": "It is built.", "if_no": "It is written again.",
                              "recommend": "As the secretary reads it.",
                              "why": "It touches one file."});
        if let Some(a) = recommend_answer {
            args["recommend_answer"] = json!(a);
        }
        let id = self.call("pending", args)["id"].as_i64().unwrap();
        self.call("pending", json!({"action": "escalate", "id": id}));
        id
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("LANG", "C")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "makiba {args:?} printed no JSON ({e}): {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }
}

fn by_id(rows: &Value, id: i64) -> &Value {
    rows.as_array()
        .unwrap_or_else(|| panic!("not a list: {rows}"))
        .iter()
        .find(|r| r["id"] == json!(id))
        .unwrap_or_else(|| panic!("no entry {id}: {rows}"))
}

#[test]
fn a_one_off_entrys_recommend_answer_reaches_status_and_the_answer_card() {
    let org = Org::new();
    let yes = org.escalated("one-yes", Some("yes"));
    let no = org.escalated("one-no", Some("no"));
    let none = org.escalated("one-none", Some("none"));
    let unset = org.escalated("one-unset", None);

    let status = org.json(&["status", "--json"]);
    let pending = &status["pending"];
    assert_eq!(
        by_id(pending, yes)["recommend_answer"],
        json!("yes"),
        "{pending}"
    );
    assert_eq!(
        by_id(pending, no)["recommend_answer"],
        json!("no"),
        "{pending}"
    );
    assert_eq!(
        by_id(pending, none)["recommend_answer"],
        json!("none"),
        "{pending}"
    );
    let row = by_id(pending, unset);
    assert!(
        row.as_object().unwrap().contains_key("recommend_answer"),
        "every row carries the field: {row}"
    );
    assert_eq!(row["recommend_answer"], Value::Null, "{row}");

    let printed = org.json(&["screen", "model", "--lang", "en"]);
    let entries = &printed["model"]["answers"]["entries"];
    assert_eq!(
        by_id(entries, yes)["recommended_answer"],
        json!("yes"),
        "{entries}"
    );
    assert_eq!(
        by_id(entries, no)["recommended_answer"],
        json!("no"),
        "{entries}"
    );
    assert_eq!(
        by_id(entries, none)["recommended_answer"],
        Value::Null,
        "{entries}"
    );
    assert_eq!(
        by_id(entries, unset)["recommended_answer"],
        Value::Null,
        "{entries}"
    );
    // A field added beside the others: the interface stays where it was.
    assert_eq!(printed["interface"], json!(screen::INTERFACE), "{printed}");
}

/// A status as `makiba status --json` prints it, with one escalated entry `id` of `task`.
fn status_with(task: &str, id: i64, row_answer: Option<&str>, ranges: Value) -> Value {
    let mut p = json!({"id": id, "task_id": task, "kind": "question", "status": "escalated",
                       "question": "Go on?", "created_at": "2026-11-24T09:00:00.000Z",
                       "context": {}, "merge": null, "stop_line": null, "range_id": null,
                       "to": null});
    if let Some(a) = row_answer {
        p["recommend_answer"] = json!(a);
    }
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba", "projects": [], "runs": [], "terminals": [],
        "anomalies": [], "pending": [p], "pr_watches": [], "pull_requests": [],
        "ranges": ranges, "belt": [], "next_work": null
    })
}

#[test]
fn a_range_stops_recommended_answer_is_unchanged() {
    // 2026-11-24T10:00:00Z in milliseconds.
    const NOW_MS: i64 = 1_795_514_400_000;
    let words = Words::new("en");
    let range = |answer: &str| {
        json!([{"id": 7, "project": "acme", "status": "active", "items": [],
                "stops": [{"id": 40, "kind": "design", "recommend_answer": answer,
                           "answer": null, "status": "escalated", "question": "Go on?"}]}])
    };
    // As before: the stop's value, also when the row does not carry one (an older status).
    for (answer, want) in [
        ("yes", json!("yes")),
        ("no", json!("no")),
        ("none", Value::Null),
    ] {
        for row in [None, Some(answer)] {
            let s = status_with("r7-1", 40, row, range(answer));
            let m = screen::model(&s, NOW_MS, &words);
            let e = by_id(&m["answers"]["entries"], 40);
            assert_eq!(e["recommended_answer"], want, "{answer} {row:?}: {e}");
            assert_eq!(e["stop_kind"], json!("design"), "{e}");
        }
    }
    // An entry outside a range: from its own row.
    for (answer, want) in [
        ("yes", json!("yes")),
        ("no", json!("no")),
        ("none", Value::Null),
    ] {
        let s = status_with("one", 41, Some(answer), json!([]));
        let m = screen::model(&s, NOW_MS, &words);
        let e = by_id(&m["answers"]["entries"], 41);
        assert_eq!(e["recommended_answer"], want, "{answer}: {e}");
    }
}
