//! Issue 2173: the person's third answer to a pending entry, "explain more".
//!
//! `answer` with `answer` `explain` (and an optional note) is the person's own word: only the
//! person's key gives it. The entry stays open and nothing moves on because of it: a hold for the
//! person stands, no message goes to a worker, no answer is recorded. The secretary gets a notice
//! with the note, owes an explanation (`duties`, kind `explain_owed`) until it records one with
//! `pending` action `explained`, which may rewrite the plain words of the same entry; the person's
//! later yes works as before. `pending count` counts the explain requests apart from the answers.
//!
//! Each case runs the door in process on a fresh state.db; no makibad loop runs.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const HOLD_Q: &str = "Land PR 11 once you have checked it on your machine?";
const PLAIN_Q: &str = "Rename the setting before the release?";
const NOTE: &str = "Which check do you mean?";

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
    operator: String,
}

impl Org {
    /// Project `p` with the one-off tasks `t9` and `t8` at work.
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        for task in ["t9", "t8"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        Org {
            _dir: dir,
            db,
            door,
            secretary,
            person,
            operator,
        }
    }

    fn secretary(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    fn person(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
    }

    fn operator(&self, verb: &str, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.operator), verb, args, None, false)
    }

    fn explain(&self, id: i64, note: Option<&str>) -> Result<Value, DoorError> {
        self.person(
            "answer",
            json!({"id": id, "answer": "explain", "note": note}),
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn row(&self, id: i64) -> (String, Option<String>, String) {
        self.conn()
            .query_row(
                "SELECT status, answer, context_json FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    fn asked(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'pending_explain_asked'")
    }

    fn explained(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'pending_explained'")
    }

    fn messages(&self) -> i64 {
        self.count("SELECT count(*) FROM messages")
    }

    /// The bodies of the notices to the secretary, oldest first.
    fn notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut st = c
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn owed(&self) -> Vec<(String, String)> {
        makiba::daemon::duties::read(&self.conn())
            .unwrap()
            .into_iter()
            .filter(|d| d.kind == "explain_owed")
            .map(|d| (d.task, d.record))
            .collect()
    }

    /// The hold for the person of `t9`, with its question and its plain words.
    fn hold_for_person(&self) -> i64 {
        let r = self.secretary(
            "merge",
            json!({"action": "hold", "task": "t9", "for_person": true,
                   "reason": HOLD_Q, "background": "The pull request is ready.",
                   "if_yes": "makibad asks for its merge.", "if_no": "It stays held.",
                   "recommend": "Yes.", "why": "The check passed.",
                   "plain": plain(HOLD_Q)}),
        );
        r.as_ref()
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
            .get("pending_id")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| panic!("no pending_id in {r:?}"))
    }

    /// The question `q` of `task`, added with every part and its plain words (and `extra`).
    fn add(&self, task: &str, q: &str, plain_q: &str, extra: Value) -> i64 {
        let mut args = json!({"action": "add", "task": task, "question": q,
            "background": "The setting is read by two tools.", "if_yes": "It is renamed.",
            "if_no": "It keeps its name.", "recommend": "Yes.", "why": "The name misleads.",
            "plain": plain(plain_q)});
        if let (Value::Object(a), Value::Object(e)) = (&mut args, extra) {
            a.extend(e);
        }
        let r = self.secretary("pending", args);
        r.as_ref()
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
            .get("id")
            .and_then(Value::as_i64)
            .unwrap()
    }

    fn escalate(&self, id: i64) {
        let r = self.secretary("pending", json!({"action": "escalate", "id": id}));
        assert_eq!(
            r.as_ref().map(|v| v["status"].clone()).ok(),
            Some(json!("escalated")),
            "{r:?}"
        );
    }

    fn lift(&self) -> Result<Value, DoorError> {
        self.secretary("merge", json!({"action": "lift", "task": "t9"}))
    }
}

fn plain(q: &str) -> Value {
    json!({"question": q, "if_yes": "It goes ahead.", "if_no": "It waits.",
           "recommend": "Yes.", "why": "It is checked."})
}

fn kind(r: &Result<Value, DoorError>) -> Option<ErrorKind> {
    r.as_ref().err().map(|e| e.kind)
}

#[test]
fn explain_on_a_hold_leaves_it_standing_tells_the_secretary_and_a_later_yes_works() {
    let org = Org::new();
    let id = org.hold_for_person();
    let before = org.messages();
    let r = org.explain(id, Some(NOTE));
    assert!(r.is_ok(), "{r:?}");
    // The entry stays open, with no answer; the hold stands.
    let (status, answer, _) = org.row(id);
    assert_eq!((status.as_str(), answer), ("escalated", None));
    let r = org.lift();
    assert!(
        r.is_err() && kind(&r) != Some(ErrorKind::NotFound),
        "the hold still stands: {r:?}"
    );
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'merge_hold_lifted'"),
        0
    );
    // Recorded as the person's, with the note.
    let (actor, note, of): (String, Option<String>, i64) = org
        .conn()
        .query_row(
            "SELECT actor, json_extract(payload_json, '$.note'),
                    json_extract(payload_json, '$.pending_id')
             FROM events WHERE kind = 'pending_explain_asked'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (actor.as_str(), note.as_deref(), of),
        ("person", Some(NOTE), id)
    );
    // The secretary is told, with the note; nobody else is sent anything.
    assert_eq!(org.messages(), before + 1);
    let told = org.notices();
    let last = told.last().unwrap();
    assert!(
        last.contains(&format!("pending entry {id}")) && last.contains(NOTE),
        "{last}"
    );
    assert_eq!(
        org.count("SELECT count(*) FROM messages WHERE recipient != 'secretary'"),
        0
    );
    // The secretary owes an explanation, also while the worker is parked.
    assert_eq!(org.owed().len(), 1, "{:?}", org.owed());
    assert_eq!(org.owed()[0].0, "t9");
    org.conn()
        .execute("UPDATE runs SET status = 'parked' WHERE task_id = 't9'", [])
        .unwrap();
    assert_eq!(org.owed().len(), 1, "a parked run still owes it");
    org.conn()
        .execute("UPDATE runs SET status = 'in_use' WHERE task_id = 't9'", [])
        .unwrap();
    // Explained, with new plain words: the same entry, asked again; the duty is gone.
    let renewed = "Land pull request 11 after you ran it on your own computer?";
    let r = org.secretary(
        "pending",
        json!({"action": "explained", "id": id,
               "text": "The check is the host check on your machine.",
               "plain": plain(renewed)}),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.explained(), 1);
    let (status, _, context) = org.row(id);
    assert_eq!(status, "escalated");
    let context: Value = serde_json::from_str(&context).unwrap();
    assert_eq!(context["plain"]["question"], json!(renewed), "{context}");
    assert!(org.owed().is_empty(), "{:?}", org.owed());
    assert_eq!(org.count("SELECT count(*) FROM pending"), 1);
    // A second explanation with no new request is refused.
    let r = org.secretary(
        "pending",
        json!({"action": "explained", "id": id, "text": "Again."}),
    );
    assert!(r.is_err(), "{r:?}");
    assert_eq!(org.explained(), 1);
    // The person's later yes lifts the hold, as before.
    let r = org.person("answer", json!({"id": id, "answer": "yes"}));
    assert!(r.is_ok(), "{r:?}");
    let (status, answer, _) = org.row(id);
    assert_eq!(
        (status.as_str(), answer.as_deref()),
        ("answered", Some("yes"))
    );
    assert_eq!(
        org.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'merge_hold_lifted'
               AND json_extract(payload_json, '$.pending_id') = {id}"
        )),
        1
    );
    // Counted apart from yes and no.
    let n = org
        .secretary("pending", json!({"action": "count"}))
        .unwrap();
    assert_eq!(n["answers"], json!(1), "{n}");
    assert_eq!(n["explain_asked"], json!(1), "{n}");
}

#[test]
fn only_the_persons_own_key_gives_explain() {
    let org = Org::new();
    let id = org.add("t9", PLAIN_Q, PLAIN_Q, json!({}));
    org.escalate(id);
    let before = org.messages();
    let r = org.secretary("answer", json!({"id": id, "answer": "explain"}));
    assert_eq!(kind(&r), Some(ErrorKind::Denied), "{r:?}");
    let r = org.operator("answer", json!({"id": id, "answer": "explain"}));
    assert_eq!(kind(&r), Some(ErrorKind::Denied), "{r:?}");
    let r = org.person(
        "answer",
        json!({"id": id, "answer": "explain", "typed": true}),
    );
    assert_eq!(kind(&r), Some(ErrorKind::Usage), "{r:?}");
    let r = org.person(
        "answer",
        json!({"id": id, "answer": "explain", "decided_by": "person"}),
    );
    assert_eq!(kind(&r), Some(ErrorKind::Usage), "{r:?}");
    assert_eq!(org.asked(), 0);
    assert_eq!(org.messages(), before);
    let (status, answer, _) = org.row(id);
    assert_eq!((status.as_str(), answer), ("escalated", None));
}

#[test]
fn a_merge_entry_takes_explain_and_keeps_its_words() {
    let org = Org::new();
    org.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't8'), 'merge', 'Merge o/p#8?', 'open')",
            [],
        )
        .unwrap();
    let id: i64 = org
        .conn()
        .query_row("SELECT max(id) FROM pending", [], |r| r.get(0))
        .unwrap();
    let r = org.explain(id, None);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.row(id).0, "open");
    assert_eq!(org.asked(), 1);
    let r = org.secretary(
        "pending",
        json!({"action": "explained", "id": id, "text": "It lands the fix.",
               "plain": plain("Merge it?")}),
    );
    assert_eq!(kind(&r), Some(ErrorKind::Usage), "{r:?}");
    assert_eq!(org.explained(), 0);
    let r = org.secretary(
        "pending",
        json!({"action": "explained", "id": id, "text": "It lands the fix."}),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(org.explained(), 1);
    assert_eq!(org.row(id).0, "open");
    assert_eq!(org.count("SELECT count(*) FROM pending"), 1);
}

#[test]
fn the_notice_names_the_language_to_explain_in() {
    let org = Org::new();
    org.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't9'), 'question', ?1, 'escalated')",
            [PLAIN_Q],
        )
        .unwrap();
    let id: i64 = org
        .conn()
        .query_row("SELECT max(id) FROM pending", [], |r| r.get(0))
        .unwrap();
    // No plain words and no setting: the language the person reads now.
    let now = makiba::daemon::language::read_language(&org.conn()).unwrap();
    assert!(org.explain(id, None).is_ok());
    let last = org.notices().pop().unwrap();
    assert!(last.contains(&format!("{now:?}")), "{now}: {last}");
    let r = org.secretary(
        "pending",
        json!({"action": "explained", "id": id, "text": "It is about the name."}),
    );
    assert!(r.is_ok(), "{r:?}");
    // The setting of the conversation language.
    let w = StateWriter::open(&org.db).unwrap();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": "", "key": "conversation_language", "value": "ja"})),
        ..Default::default()
    })
    .unwrap();
    drop(w);
    assert!(org.explain(id, None).is_ok());
    let last = org.notices().pop().unwrap();
    assert!(last.contains("\"ja\""), "{last}");
}

#[test]
fn new_plain_words_that_hide_the_review_rounds_are_refused() {
    let org = Org::new();
    let q = "Allow 20 review rounds for t9?";
    let id = org.add(
        "t9",
        q,
        "Give t9 20 review rounds?",
        json!({"review_rounds": 20}),
    );
    org.escalate(id);
    assert!(org.explain(id, Some(NOTE)).is_ok());
    let before = org.row(id).2;
    let r = org.secretary(
        "pending",
        json!({"action": "explained", "id": id, "text": "More rounds let it finish.",
               "plain": plain("Give t9 10 review rounds?")}),
    );
    assert_eq!(kind(&r), Some(ErrorKind::Usage), "{r:?}");
    assert!(r.unwrap_err().message.contains("review_rounds"));
    assert_eq!(org.explained(), 0);
    assert_eq!(org.row(id).2, before);
}

#[test]
fn an_entry_not_put_to_the_person_takes_no_explain() {
    let org = Org::new();
    // Answered.
    let answered = org.add("t9", PLAIN_Q, PLAIN_Q, json!({}));
    org.escalate(answered);
    assert!(
        org.person("answer", json!({"id": answered, "answer": "no"}))
            .is_ok()
    );
    // Still with the secretary.
    let open = org.add("t8", "Split the module?", "Split the module?", json!({}));
    // A permission prompt in a worker's terminal.
    org.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, prompt_text, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't8'), 'prompt', 'Allow?', 'Allow? (y/n)',
                     'escalated')",
            [],
        )
        .unwrap();
    let prompt: i64 = org
        .conn()
        .query_row("SELECT max(id) FROM pending", [], |r| r.get(0))
        .unwrap();
    let before = org.messages();
    for id in [answered, open, prompt] {
        let was = org.row(id);
        let r = org.explain(id, Some(NOTE));
        assert!(r.is_err(), "{id}: {r:?}");
        assert_ne!(kind(&r), Some(ErrorKind::Internal), "{id}: {r:?}");
        assert_eq!(org.row(id), was);
    }
    assert_eq!(org.asked(), 0);
    assert_eq!(org.messages(), before);
}
