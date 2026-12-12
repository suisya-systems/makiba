//! Issue 1970: a proposed range states what running it will change (`ranges[].statement`), and a
//! range that stops reports what it changed (`ranges[].report`, the event `range_reported`).
//!
//! No daemon runs: each test seeds a state of its own, drives the door in this process on the
//! stand-in base, and reads `status` as the person's command reads it.
//!
//! 1. A proposed range returns its statement: one line per admitted candidate, the summary of the
//!    Issue's words (one line, also for a three-line summary) or else its title; a left-out
//!    candidate and a range that is not proposed have none.
//! 2. A range the person ends returns its report with its landed, unlanded and waiting parts,
//!    in the person's language; the secretary is told in the end's one notice.
//! 3. A pause reports too (`paused`), a resume hides the report, a later end shows `ended`.
//! 4. A draft ended before any approval has no report.
//! 5. `range approve`'s preview prints the statement lines.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

/// The Japanese text this test feeds in and expects, from the fixture the language check allows.
fn ja(key: &str) -> String {
    include_str!("fixtures/i18n/range_report_1970.tsv")
        .lines()
        .find_map(|l| l.split_once('\t').filter(|(k, _)| *k == key))
        .map(|(_, v)| v.replace("\\n", "\n"))
        .unwrap_or_else(|| panic!("no fixture line {key}"))
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
}

impl Org {
    fn new(language: &str) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let db = root.join("state/state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({"project": "", "key": "conversation_language",
                                  "value": language})),
            ..Default::default()
        })
        .unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            root,
            db,
            w,
            door,
            person,
        }
    }

    fn sql(&self, sql: &str) {
        self.w.conn().execute_batch(sql).unwrap();
    }

    /// A range of `p` with the given status; approved unless `proposed`.
    fn range(&self, status: &str) -> i64 {
        let approved = if status == "proposed" {
            "NULL"
        } else {
            "strftime('%Y-%m-%dT%H:%M:%fZ','now')"
        };
        self.sql(&format!(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[1,2,3]', 1, 9, 'Do it.',
                     'secretary', '{status}', 'human', 'person', {approved})"
        ));
        self.w.conn().last_insert_rowid()
    }

    /// The read the range's candidates came from, and one candidate of it.
    fn read(&self, range: i64) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": range, "complete": true, "through": 0})),
                ..Default::default()
            })
            .unwrap()
    }

    fn candidate(&self, range: i64, read: i64, pos: i64, issue: i64, title: &str, admitted: bool) {
        self.w
            .conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'b', ?6)",
                rusqlite::params![range, read, pos, issue, title, admitted],
            )
            .unwrap();
    }

    fn words(&self, issue: i64, for_title: &str, summary: &str) {
        self.w
            .append_event(&NewEvent {
                kind: "issue_words_set",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": "o/p", "issue": issue, "language": "ja",
                    "for_title": for_title, "title": "t", "summary": summary})),
                ..Default::default()
            })
            .unwrap();
    }

    /// A run of `range` for `issue`, dispatched, in `status`.
    fn run(&self, range: i64, issue: i64, task: &str, status: &str) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("run title"),
                status: Some(status),
                ..Default::default()
            })
            .unwrap();
        self.sql(&format!(
            "UPDATE runs SET range_id = {range} WHERE task_id = '{task}'"
        ));
        self.w
            .append_event(&NewEvent {
                kind: "belt_dispatched",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": range, "issue": issue, "task_id": task})),
                ..Default::default()
            })
            .unwrap();
    }

    fn task_event(&self, task: &str, kind: &str, payload: Value) {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
    }

    fn call(&self, key: &str, action: &str, id: i64) -> Value {
        self.door
            .handle(
                Some(key),
                "range",
                json!({"action": action, "id": id, "reason": "enough"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("range {action} {id}: {e:?}"))
    }

    fn status(&self, id: i64) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        status["ranges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("range {id} not listed: {status}"))
    }

    fn notices(&self) -> Vec<String> {
        let c = Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

/// 1. The statement of a proposed range.
#[test]
fn a_proposed_range_returns_its_statement() {
    let org = Org::new("ja");
    let id = org.range("proposed");
    let read = org.read(id);
    org.candidate(id, read, 0, 1, "Title one", true);
    org.candidate(id, read, 1, 2, "Title two", true);
    org.candidate(id, read, 2, 3, "Title three", false);
    org.words(1, "Title one", &ja("words.multi"));
    // Words written for another title are not used.
    org.words(2, "An older title", &ja("words.old"));

    let r = org.status(id);
    assert_eq!(r["statement"]["language"], json!("ja"), "{r}");
    assert_eq!(
        r["statement"]["lines"],
        json!([
            {"issue": 1, "text": ja("words.multi.one"), "from": "words"},
            {"issue": 2, "text": "Title two", "from": "title"},
        ]),
        "{r}"
    );
    assert_eq!(r["report"], Value::Null, "{r}");

    // A range that is not proposed, and one with no admitted candidate, have none.
    let active = org.range("active");
    assert_eq!(org.status(active)["statement"], Value::Null);
    let empty = org.range("proposed");
    let read = org.read(empty);
    org.candidate(empty, read, 0, 9, "Left out", false);
    assert_eq!(org.status(empty)["statement"], Value::Null);
}

/// A range with a landed, a closed, a skipped, an unfinished, a waiting, a not started and a left
/// out Issue.
fn busy(org: &Org) -> i64 {
    let id = org.range("active");
    let read = org.read(id);
    for (pos, issue, title, admitted) in [
        (0, 1, "Landed", true),
        (1, 2, "Closed", true),
        (2, 3, "Skipped", true),
        (3, 4, "Working", true),
        (4, 5, "Waiting", true),
        (5, 6, "Not started", true),
        (6, 7, "Left out", false),
    ] {
        org.candidate(id, read, pos, issue, title, admitted);
    }
    org.words(1, "Landed", &ja("words.landed"));
    org.run(id, 1, "t1", "completed");
    org.task_event(
        "t1",
        "pr_opened",
        json!({"repo": "o/p", "pr": 11, "head_oid": "aaaa"}),
    );
    org.task_event(
        "t1",
        "pr_merged",
        json!({"repo": "o/p", "pr": 11, "title": "pr title"}),
    );
    org.run(id, 2, "t2", "completed");
    org.w
        .append_event(&NewEvent {
            kind: "belt_skipped",
            actor: Some("secretary"),
            payload: Some(&json!({"range_id": id, "issue": 3, "reason": "not now"})),
            ..Default::default()
        })
        .unwrap();
    org.run(id, 4, "t4", "in_use");
    org.run(id, 5, "t5", "in_use");
    org.sql(
        "INSERT INTO pending (run_id, kind, question, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = 't5'), 'question', 'Which one?', '{}',
                 'escalated')",
    );
    id
}

fn texts(list: &Value) -> Vec<(i64, String)> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["issue"].as_i64().unwrap(),
                i["text"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// 2. The report of a range the person ends, in the person's language.
#[test]
fn an_ended_range_returns_its_report() {
    let org = Org::new("ja");
    let id = busy(&org);
    org.call(&org.person, "end", id);

    let r = org.status(id);
    let report = &r["report"];
    assert_eq!(report["trigger"], json!("ended"), "{r}");
    assert_eq!(report["reason"], json!("person"), "{r}");
    assert_eq!(report["language"], json!("ja"), "{r}");
    assert!(report["at"].is_string(), "{r}");
    assert_eq!(
        report["landed"],
        json!([{"issue": 1, "pr": 11, "text": ja("words.landed")}]),
        "{r}"
    );
    let unlanded: Vec<(i64, String, String)> = report["unlanded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["issue"].as_i64().unwrap(),
                i["text"].as_str().unwrap().into(),
                i["why"].as_str().unwrap().into(),
            )
        })
        .collect();
    let why = |n: i64| {
        unlanded
            .iter()
            .find(|u| u.0 == n)
            .map(|u| u.2.clone())
            .unwrap()
    };
    assert_eq!(unlanded.len(), 5, "{unlanded:?}");
    assert_eq!(why(2), ja("why.closed"));
    assert_eq!(why(3), ja("why.skipped"));
    assert_eq!(why(4), ja("why.running"));
    assert_eq!(why(6), ja("why.not_started"));
    assert_eq!(why(7), ja("why.left_out"));
    assert_eq!(texts(&report["waiting"]), vec![(5, "Waiting".to_string())]);
    assert_eq!(report["waiting"][0]["ask"], json!(ja("ask")));
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'range_reported'"),
        1
    );

    // The end's one notice carries it; nothing else is added.
    let told: Vec<String> = org
        .notices()
        .into_iter()
        .filter(|b| b.contains(&format!("Range {id} of project p ended")))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(&ja("report")), "{told:?}");
    assert!(told[0].contains(&ja("words.landed")), "{told:?}");
    assert_eq!(
        org.count("SELECT count(*) FROM pending WHERE kind != 'question'"),
        0
    );
}

/// 2 (English fallback). Without a table of its own, the words are English.
#[test]
fn the_report_is_in_english_for_an_english_person() {
    let org = Org::new("en");
    let id = busy(&org);
    org.call(&org.person, "end", id);
    let r = org.status(id);
    let closed = r["report"]["unlanded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["issue"] == json!(2))
        .unwrap();
    assert_eq!(
        closed["why"],
        json!("it finished without its change reaching the project")
    );
}

/// 3. A pause reports, a resume hides the report, a later end shows its own.
#[test]
fn a_pause_reports_a_resume_hides_it_and_an_end_reports_again() {
    let org = Org::new("en");
    let id = busy(&org);
    org.call(&org.person, "pause", id);
    let r = org.status(id);
    assert_eq!(r["status"], json!("paused"), "{r}");
    assert_eq!(r["report"]["trigger"], json!("paused"), "{r}");
    assert_eq!(texts(&r["report"]["landed"]).len(), 1, "{r}");
    let told: Vec<String> = org
        .notices()
        .into_iter()
        .filter(|b| b.contains(&format!("paused range {id}")))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Report of range"), "{told:?}");

    org.call(&org.person, "resume", id);
    assert_eq!(org.status(id)["report"], Value::Null);

    org.call(&org.person, "end", id);
    let r = org.status(id);
    assert_eq!(r["report"]["trigger"], json!("ended"), "{r}");
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'range_reported'"),
        2
    );
}

/// 4. A draft that was never approved has no report.
#[test]
fn a_draft_ended_before_approval_has_no_report() {
    let org = Org::new("en");
    let id = org.range("proposed");
    let read = org.read(id);
    org.candidate(id, read, 0, 1, "One", true);
    org.call(&org.person, "end", id);
    assert_eq!(org.status(id)["report"], Value::Null);
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'range_reported'"),
        0
    );
}

/// 5. The approval's preview prints the statement before it asks.
#[test]
fn the_approval_preview_prints_the_statement() {
    let org = Org::new("ja");
    let id = org.range("proposed");
    let read = org.read(id);
    org.candidate(id, read, 0, 1, "Title one", true);
    org.words(1, "Title one", &ja("words.preview"));
    let root = &org.root;
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .env("HOME", root.join("home"))
        .env("MAKIBA_STATE_DIR", root.join("state"))
        .env("XDG_STATE_HOME", root.join("xdg-state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("MAKIBA_BASE", "stub")
        .args(["range", "approve", &id.to_string()])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    let at = lines
        .iter()
        .position(|l| *l == "What running it changes:")
        .unwrap_or_else(|| panic!("no statement in:\n{stdout}"));
    assert_eq!(
        lines[at + 1],
        format!("  - {}", ja("words.preview")),
        "{stdout}"
    );
    assert!(lines.iter().any(|l| l.starts_with("Takes:")), "{stdout}");
}
