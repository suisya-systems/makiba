//! Issue 1414: the screen model lists each pending merge entry the person can approve, with what
//! `makiba merge approve <id>` prints taken from the entry's record, behind a typed confirmation.
//!
//! The status read (`status_local::read`) gives a merge entry's `merge` object from its stored
//! context and the gate event that context names; the model (`screen::model`) lists the open merge
//! entries with those fields as read, and `screen::confirmed` gives `makiba merge approve <id>`
//! only after the exact id is typed. No control of the model gives another merge verb. No
//! `makibad` runs: the entry is written into a fresh `state.db` in the shape the door writes it.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use tempfile::TempDir;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const TITLE: &str = "Title words of the task";
const QUESTION: &str = "Question words of the entry?";
const REASON: &str = "passed: reason words of the gate";
const WARNING_1: &str = "first warning words";
const WARNING_2: &str = "second warning words";
const APPROVAL: &str = "I approve the landing of o/r#7 at the head named, whose acceptance failed by construction.\nFailures: tests/a.rs\n";

struct Org {
    dir: TempDir,
    w: StateWriter,
}

/// What a merge entry's context holds, field by field.
struct Entry<'a> {
    task: &'a str,
    gate_event: i64,
    repo: &'a str,
    pr: i64,
    head: &'a str,
    method: &'a str,
    reason: &'a str,
    warnings: &'a [&'a str],
    approval: Option<&'a str>,
}

impl Entry<'static> {
    fn first() -> Self {
        Entry {
            task: "t1",
            gate_event: 0,
            repo: "o/r",
            pr: 7,
            head: HEAD,
            method: "squash",
            reason: REASON,
            warnings: &[WARNING_1, WARNING_2],
            approval: Some(APPROVAL),
        }
    }
}

impl Org {
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some(TITLE),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        Org { dir, w }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("state.db")
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.path()).unwrap()
    }

    /// The gate's event with `verdict`, as the door records it.
    fn gate(&self, verdict: &str) -> i64 {
        self.gate_at(verdict, 7, HEAD)
    }

    /// The gate's event of `t1` on o/r#`pr` at `head` with `verdict`, as the door records it. Its
    /// `result` and `reason` differ from the verdict and from the entry's reason, as they may: the
    /// door appends to the entry's reason and keeps `result` the acceptance result.
    fn gate_at(&self, verdict: &str, pr: i64, head: &str) -> i64 {
        let payload = json!({"repo": "o/r", "pr": pr, "base": null, "head": head,
                             "result": format!("result-of-{verdict}"),
                             "reason": "the event's own reason words", "mode": "human",
                             "allow": true, "verdict": verdict});
        self.w
            .append_event(&NewEvent {
                kind: "acceptance_gate",
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap()
    }

    /// An open merge entry of `t1` whose context has the shape the door writes.
    fn merge_entry(&self, gate_event: i64, approval: Option<&str>) -> i64 {
        self.merge_entry_of(&Entry {
            gate_event,
            approval,
            ..Entry::first()
        })
    }

    fn merge_entry_of(&self, e: &Entry) -> i64 {
        let Entry {
            task,
            gate_event,
            repo,
            pr,
            head,
            method,
            reason,
            warnings,
            approval,
        } = e;
        let mut text = format!(
            "Merge pull request {repo}#{pr}\nTask: {task} ({TITLE})\nHead: {head}\nMethod: {method} (on a branch that requires the merge queue, the queue's own method applies)\nGate: {reason}\n"
        );
        for w in *warnings {
            text.push_str(&format!("Warning: {w}\n"));
        }
        if let Some(a) = approval {
            text.push_str("Approval to sign:\n");
            text.push_str(a);
        }
        text.push_str("Requested by: secretary\n");
        let mut context = json!({
            "repo": repo, "pr": pr, "head": head, "method": method, "mode": "human",
            "gate_event": gate_event, "reason": reason, "warnings": warnings,
            "requested_by": "secretary", "text_sum": "0".repeat(64), "text": text,
        });
        if let Some(a) = approval {
            context["approval"] = json!(a);
        }
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some(TITLE),
                status: Some("review"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', ?2, ?3)",
                rusqlite::params![task, QUESTION, context.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    fn question_entry(&self) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question) VALUES
                 ((SELECT id FROM runs WHERE task_id = 't1'), 'question', ?1)",
                [QUESTION],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    fn set_status(&self, id: i64, status: &str) {
        self.w
            .conn()
            .execute(
                "UPDATE pending SET status = ?1 WHERE id = ?2",
                rusqlite::params![status, id],
            )
            .unwrap();
    }
}

fn model(status: &Value) -> Value {
    screen::model(status, NOW_MS, &Words::new("en"))
}

fn row(status: &Value, id: i64) -> Value {
    status["pending"]
        .as_array()
        .unwrap_or_else(|| panic!("no pending[]: {status}"))
        .iter()
        .find(|p| p["id"] == json!(id))
        .cloned()
        .unwrap_or_else(|| panic!("entry {id} not listed: {status}"))
}

fn merges(m: &Value) -> Vec<Value> {
    m["merges"]
        .as_array()
        .unwrap_or_else(|| panic!("no merges[]: {}", m["merges"]))
        .clone()
}

/// Every control object of `v` (one with a `confirm` or a `line`), wherever it is.
fn controls(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(o) => {
            if o.contains_key("confirm") || o.contains_key("line") {
                out.push(v.clone());
            }
            for x in o.values() {
                controls(x, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| controls(x, out)),
        _ => {}
    }
}

/// Every string of `v`, wherever it is.
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        _ => {}
    }
}

#[test]
fn the_status_read_carries_what_merge_approve_prints() {
    let org = Org::new();
    let gate = org.gate("passed");
    let id = org.merge_entry(gate, Some(APPROVAL));
    // A later gate event of the same task and pull request: the entry keeps the verdict of the
    // event its context names, not the newest one.
    let later = org.gate("rejected");
    assert!(later > gate);
    let q = org.question_entry();
    let s = org.status();
    let m = &row(&s, id)["merge"];
    assert_eq!(m["repo"], json!("o/r"), "{m}");
    assert_eq!(m["pr"], json!(7), "{m}");
    assert_eq!(m["head"], json!(HEAD), "{m}");
    assert_eq!(m["method"], json!("squash"), "{m}");
    assert_eq!(m["verdict"], json!("passed"), "{m}");
    assert_eq!(m["reason"], json!(REASON), "{m}");
    assert_eq!(m["warnings"], json!([WARNING_1, WARNING_2]), "{m}");
    assert_eq!(m["approval"], json!(APPROVAL), "{m}");
    // The same text `makiba merge approve` reads to print after "Approval to sign:".
    let signed = makiba::status_local::merge_entry_approval(&org.path(), id).unwrap();
    assert_eq!(m["approval"], json!(signed), "{m}");
    assert!(
        makiba::status_local::merge_entry_text(&org.path(), id)
            .unwrap()
            .contains(APPROVAL)
    );
    // Any other kind carries none.
    assert_eq!(row(&s, q)["merge"], Value::Null, "{s}");
}

#[test]
fn an_entry_that_asks_no_approval_shows_none() {
    let org = Org::new();
    let gate = org.gate("no_manifest");
    let id = org.merge_entry(gate, None);
    let s = org.status();
    let m = &row(&s, id)["merge"];
    assert_eq!(m["approval"], Value::Null, "{m}");
    assert_eq!(m["verdict"], json!("no_manifest"), "{m}");
    let e = &merges(&model(&s))[0];
    assert_eq!(e["approval"], Value::Null, "{e}");
    assert_eq!(e["verdict"], json!("no_manifest"), "{e}");
}

#[test]
fn the_model_lists_the_entry_with_its_fields_from_the_record() {
    let org = Org::new();
    let gate = org.gate("passed");
    let id = org.merge_entry(gate, Some(APPROVAL));
    org.question_entry();
    let m = model(&org.status());
    let list = merges(&m);
    assert_eq!(list.len(), 1, "{list:?}");
    let e = &list[0];
    assert_eq!(e["id"], json!(id), "{e}");
    assert_eq!(e["task_id"], json!("t1"), "{e}");
    assert_eq!(e["repo"], json!("o/r"), "{e}");
    assert_eq!(e["pr"], json!(7), "{e}");
    assert_eq!(e["head"], json!(HEAD), "{e}");
    assert_eq!(e["method"], json!("squash"), "{e}");
    assert_eq!(e["verdict"], json!("passed"), "{e}");
    assert_eq!(e["reason"], json!(REASON), "{e}");
    assert_eq!(e["warnings"], json!([WARNING_1, WARNING_2]), "{e}");
    assert_eq!(e["approval"], json!(APPROVAL), "{e}");
    // The control waits for the typed id: no line until then.
    let ctl = &e["approve"];
    assert_eq!(ctl["line"], Value::Null, "{ctl}");
    assert_eq!(ctl["confirm"]["act"], json!("merge_approve"), "{ctl}");
    assert_eq!(ctl["confirm"]["id"], json!(id.to_string()), "{ctl}");
    // `confirmed` answers a control of that act built apart from the model too.
    let built = json!({"line": null, "confirm": {"act": "merge_approve", "id": "42"}});
    assert_eq!(
        screen::confirmed(&built, "42"),
        json!("makiba merge approve 42")
    );
    assert_eq!(
        ctl["words"],
        json!(Words::new("en").get("merge.approve")),
        "{ctl}"
    );
    assert_eq!(screen::INTERFACE, 2);
}

#[test]
fn the_line_comes_only_after_the_exact_typed_id() {
    let org = Org::new();
    let gate = org.gate("passed");
    let id = org.merge_entry(gate, Some(APPROVAL));
    let m = model(&org.status());
    let ctl = merges(&m)[0]["approve"].clone();
    let typed = id.to_string();
    let line = screen::confirmed(&ctl, &typed);
    assert_eq!(line, json!(format!("makiba merge approve {id}")));
    for wrong in [
        String::new(),
        format!("{id} "),
        format!(" {id}"),
        format!("{id}0"),
        format!("{id} --yes"),
        "7".to_string(),
        format!("#{id}"),
    ] {
        assert_eq!(
            screen::confirmed(&ctl, &wrong),
            Value::Null,
            "typed {wrong:?}"
        );
    }
    // The line holds nothing from the record but the id.
    let text = line.as_str().unwrap();
    for words in [
        TITLE, QUESTION, REASON, WARNING_1, WARNING_2, APPROVAL, HEAD, "--yes",
    ] {
        assert!(!text.contains(words), "{text:?} holds {words:?}");
    }
    // A changed control gives nothing.
    for bad in [
        "x1",
        "1 --yes",
        "1; rm",
        "",
        "-1",
        "+1",
        "99999999999999999999",
    ] {
        let mut c = ctl.clone();
        c["confirm"]["id"] = json!(bad);
        assert_eq!(screen::confirmed(&c, bad), Value::Null, "id {bad:?}");
    }
}

#[test]
fn no_control_gives_another_merge_verb() {
    let org = Org::new();
    let gate = org.gate("passed");
    org.merge_entry(gate, Some(APPROVAL));
    org.question_entry();
    let m = model(&org.status());
    let mut all = Vec::new();
    controls(&m, &mut all);
    assert!(!all.is_empty());
    let mut merge_lines = 0;
    for c in &all {
        let typed = c["confirm"]["id"].as_str().unwrap_or_default().to_string();
        for line in [c["line"].clone(), screen::confirmed(c, &typed)] {
            let Some(l) = line.as_str() else { continue };
            for verb in [
                "merge request",
                "merge withdraw",
                "merge refuse",
                "makiba merge ",
            ] {
                if verb == "makiba merge " && l.starts_with("makiba merge approve ") {
                    merge_lines += 1;
                    continue;
                }
                assert!(!l.contains(verb), "{l:?}");
            }
            if l.starts_with("makiba merge") {
                assert!(!l.contains("--yes"), "{l:?}");
            }
        }
    }
    assert_eq!(merge_lines, 1, "{all:?}");
    // Nowhere in the model, in any field, is a merge line given before the typed id.
    let mut every = Vec::new();
    strings(&m, &mut every);
    for s in &every {
        assert!(!s.contains("makiba merge"), "{s:?}");
    }
}

#[test]
fn each_entry_shows_its_own_record_and_line() {
    const HEAD2: &str = "fedcba9876543210fedcba9876543210fedcba98";
    let org = Org::new();
    let g1 = org.gate_at("passed", 7, HEAD);
    let g2 = org.gate_at("no_manifest", 8, HEAD2);
    let first = Entry {
        gate_event: g1,
        ..Entry::first()
    };
    let second = Entry {
        task: "t2",
        gate_event: g2,
        repo: "o/s",
        pr: 8,
        head: HEAD2,
        method: "rebase",
        reason: "the second entry's reason words",
        warnings: &["the second entry's only warning"],
        approval: None,
    };
    let a = org.merge_entry_of(&first);
    let b = org.merge_entry_of(&second);
    let status = org.status();
    let list = merges(&model(&status));
    assert_eq!(list.len(), 2, "{list:?}");
    let want = [(a, &first, "passed"), (b, &second, "no_manifest")];
    for (e, (id, x, verdict)) in list.iter().zip(&want) {
        // The status read and the model give each entry its own record, field by field.
        for got in [&row(&status, *id)["merge"], e] {
            assert_eq!(got["repo"], json!(x.repo), "{got}");
            assert_eq!(got["pr"], json!(x.pr), "{got}");
            assert_eq!(got["head"], json!(x.head), "{got}");
            assert_eq!(got["method"], json!(x.method), "{got}");
            assert_eq!(got["reason"], json!(x.reason), "{got}");
            assert_eq!(got["warnings"], json!(x.warnings), "{got}");
            assert_eq!(got["verdict"], json!(verdict), "{got}");
            assert_eq!(got["approval"], json!(x.approval), "{got}");
        }
        assert_eq!(e["id"], json!(id), "{e}");
        assert_eq!(e["task_id"], json!(x.task), "{e}");
        let ctl = &e["approve"];
        assert_eq!(
            screen::confirmed(ctl, &id.to_string()),
            json!(format!("makiba merge approve {id}"))
        );
    }
    // One entry's id typed into the other's control gives nothing.
    assert_eq!(
        screen::confirmed(&list[0]["approve"], &b.to_string()),
        Value::Null
    );
    assert_eq!(
        screen::confirmed(&list[1]["approve"], &a.to_string()),
        Value::Null
    );
    // The first withdrawn, the second stays as it was.
    org.set_status(a, "withdrawn");
    let left = merges(&model(&org.status()));
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0], list[1]);
}

#[test]
fn an_entry_withdrawn_leaves_the_model_at_the_next_read() {
    let org = Org::new();
    let gate = org.gate("passed");
    let id = org.merge_entry(gate, Some(APPROVAL));
    assert_eq!(merges(&model(&org.status())).len(), 1);
    org.set_status(id, "withdrawn");
    let s = org.status();
    assert!(
        s["pending"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != json!(id)),
        "{s}"
    );
    assert_eq!(merges(&model(&s)), Vec::<Value>::new());
}

#[test]
fn only_open_merge_entries_are_listed() {
    let org = Org::new();
    let gate = org.gate("passed");
    let id = org.merge_entry(gate, Some(APPROVAL));
    let q = org.question_entry();
    org.set_status(q, "escalated");
    let mut s = org.status();
    // A read that shows the entry in any other state, or as another kind, lists nothing.
    for (field, value) in [
        ("status", "withdrawn"),
        ("status", "answered"),
        ("status", "escalated"),
        ("kind", "question"),
    ] {
        let mut t = s.clone();
        for p in t["pending"].as_array_mut().unwrap() {
            if p["id"] == json!(id) {
                p[field] = json!(value);
            }
        }
        assert_eq!(merges(&model(&t)), Vec::<Value>::new(), "{field} {value}");
    }
    // The escalated question is an answer, not a merge.
    let list = merges(&model(&s));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], json!(id));
    s["pending"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] != json!(id));
    assert_eq!(merges(&model(&s)), Vec::<Value>::new());
}
