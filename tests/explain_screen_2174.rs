//! Issue 2174: the screen model offers "explain more" on a pending entry (goal G10: the person
//! decides from what the screen shows, in their own language).
//!
//! 1. Each answer entry of `makiba screen model` that takes the person's explain carries
//!    `lines.explain` = `makiba answer <id> explain`, and so does each merge entry the person
//!    approves; an entry that takes none has no such line.
//! 2. Each carries its explain state from the newest records, read through status: asked (when,
//!    note) and explained (when, text), and whether an explanation is still awaited.
//! 3. The words of the control, its confirmation, its outcome and its waiting mark, in English
//!    and in Japanese (`answers.explain_words`).
//!
//! The door runs in this process on a fresh state.db; no makibad loop runs. Non-ASCII is written
//! as escapes: tools/check_language.py allows no Japanese under tests/.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const NOW_MS: i64 = 4_102_444_800_000;
const NOTE: &str = "Which check do you mean?";
const TEXT: &str = "The check is the release build.\nIt runs on every tag.";

struct Org {
    _dir: tempfile::TempDir,
    db: PathBuf,
    door: Arc<Door>,
    secretary: String,
    person: String,
}

impl Org {
    /// Project `p` with the one-off task `t1` at work.
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        Org {
            _dir: dir,
            db,
            door,
            secretary,
            person,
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

    /// The question `q` of `t1`, added with every part by the secretary; its id.
    fn add(&self, q: &str) -> i64 {
        let r = self.secretary(
            "pending",
            json!({"action": "add", "task": "t1", "question": q,
                   "background": "The setting is read by two tools.",
                   "if_yes": "It is renamed.", "if_no": "It keeps its name.",
                   "recommend": "Yes.", "why": "The name misleads."}),
        );
        r.as_ref()
            .unwrap_or_else(|e| panic!("refused: {e:?}"))
            .get("id")
            .and_then(Value::as_i64)
            .unwrap()
    }

    /// The question `q`, put to the person; its id.
    fn escalated(&self, q: &str) -> i64 {
        let id = self.add(q);
        let r = self.secretary("pending", json!({"action": "escalate", "id": id}));
        assert!(r.is_ok(), "{r:?}");
        id
    }

    /// A merge entry of `t1` with `status` and `context`, as the walk's test seeds one; its id.
    fn merge(&self, status: &str, question: &str, context: Value) -> i64 {
        let c = Connection::open(&self.db).unwrap();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', ?1, ?2, ?3)",
            params![question, context.to_string(), status],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn explain(&self, id: i64, note: Option<&str>) {
        let r = self.person(
            "answer",
            json!({"id": id, "answer": "explain", "note": note}),
        );
        assert!(r.is_ok(), "{r:?}");
    }

    fn explained(&self, id: i64, text: &str) {
        let r = self.secretary(
            "pending",
            json!({"action": "explained", "id": id, "text": text, "language": "en"}),
        );
        assert!(r.is_ok(), "{r:?}");
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }
}

fn by_id(list: &Value, id: i64) -> Value {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id} in {list}"))
        .clone()
}

fn line(id: i64) -> Value {
    json!(format!("makiba answer {id} explain"))
}

#[test]
fn each_entry_put_to_the_person_carries_the_explain_line_and_one_that_takes_none_does_not() {
    let org = Org::new();
    let question = org.escalated("Rename the setting before the release?");
    let with_secretary = org.add("Split the task in two?");
    let landing = org.merge(
        "open",
        "Approve the merge of o/p#3?",
        json!({"repo": "o/p", "pr": 3, "head": "a".repeat(40), "method": "squash"}),
    );
    let status = org.status();
    // Read through status: an entry with the secretary takes no explain.
    assert_eq!(
        by_id(&status["pending"], with_secretary)["explain"],
        Value::Null
    );
    for lang in ["en", "ja"] {
        let m = screen::model(&status, NOW_MS, &Words::new(lang));
        let e = by_id(&m["answers"]["entries"], question);
        assert_eq!(e["lines"]["explain"], line(question), "{e}");
        assert_eq!(
            e["lines"]["yes"],
            json!(format!("makiba answer {question} yes"))
        );
        let e = by_id(&m["merges"], landing);
        assert_eq!(e["lines"]["explain"], line(landing), "{e}");
        // Nothing asked or explained yet.
        for e in [
            by_id(&m["answers"]["entries"], question),
            by_id(&m["merges"], landing),
        ] {
            assert_eq!(e["explain"]["asked"], Value::Null, "{e}");
            assert_eq!(e["explain"]["explained"], Value::Null, "{e}");
            assert_eq!(e["explain"]["waiting"], json!(false), "{e}");
        }
    }
    // A permission request takes no explain: no line, and no state.
    let c = Connection::open(&org.db).unwrap();
    c.execute(
        "INSERT INTO pending (run_id, kind, question, prompt_text, context_json, status)
         VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'prompt', 'Allow the edit?',
                 'Allow the edit?', '{}', 'escalated')",
        [],
    )
    .unwrap();
    let prompt = c.last_insert_rowid();
    let m = screen::model(&org.status(), NOW_MS, &Words::new("en"));
    let e = by_id(&m["answers"]["entries"], prompt);
    // A recognized request keeps its yes and no as they were.
    assert_eq!(
        e["lines"],
        json!({"yes": format!("makiba answer {prompt} yes"),
               "no": format!("makiba answer {prompt} no")}),
        "{e}"
    );
    assert_eq!(e["explain"], Value::Null, "{e}");
}

#[test]
fn the_explain_state_is_the_newest_request_and_explanation_read_through_status() {
    let org = Org::new();
    let id = org.escalated("Rename the setting before the release?");
    let landing = org.merge(
        "open",
        "Approve the merge of o/p#3?",
        json!({"repo": "o/p", "pr": 3, "head": "a".repeat(40), "method": "squash"}),
    );
    org.explain(id, Some("An older question."));
    org.explained(id, "An older explanation.");
    org.explain(id, Some(NOTE));
    org.explain(landing, None);
    let status = org.status();
    let p = by_id(&status["pending"], id);
    assert_eq!(p["explain"]["asked"]["note"], json!(NOTE), "{p}");
    assert!(p["explain"]["asked"]["at"].is_string(), "{p}");
    assert_eq!(
        p["explain"]["explained"]["text"],
        json!("An older explanation."),
        "{p}"
    );
    assert!(p["explain"]["explained"]["at"].is_string(), "{p}");
    assert_eq!(p["explain"]["waiting"], json!(true), "{p}");
    let m = screen::model(&status, NOW_MS, &Words::new("en"));
    let e = by_id(&m["answers"]["entries"], id);
    assert_eq!(e["explain"]["asked"]["note"], json!(NOTE), "{e}");
    assert_eq!(
        e["explain"]["asked"]["at"], p["explain"]["asked"]["at"],
        "{e}"
    );
    assert!(e["explain"]["asked"]["age_s"].is_number(), "{e}");
    assert_eq!(e["explain"]["waiting"], json!(true), "{e}");
    let e = by_id(&m["merges"], landing);
    assert_eq!(e["explain"]["asked"]["note"], Value::Null, "{e}");
    assert!(e["explain"]["asked"]["at"].is_string(), "{e}");
    assert_eq!(e["explain"]["waiting"], json!(true), "{e}");
    // The secretary explains: the newest explanation, and nothing is awaited.
    org.explained(id, TEXT);
    let m = screen::model(&org.status(), NOW_MS, &Words::new("en"));
    let e = by_id(&m["answers"]["entries"], id);
    assert_eq!(e["explain"]["explained"]["text"], json!(TEXT), "{e}");
    assert!(e["explain"]["explained"]["age_s"].is_number(), "{e}");
    assert_eq!(e["explain"]["asked"]["note"], json!(NOTE), "{e}");
    assert_eq!(e["explain"]["waiting"], json!(false), "{e}");
}

#[test]
fn the_words_of_explain_are_sent_in_the_models_language() {
    let org = Org::new();
    org.escalated("Rename the setting before the release?");
    let status = org.status();
    let words = |pairs: [(&str, &str); 8]| -> Value {
        Value::Object(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v)))
                .collect::<Map<String, Value>>(),
        )
    };
    let en = words([
        ("control", "Explain more"),
        ("confirm", "Ask for more explanation of entry {id}"),
        ("send", "Ask for more"),
        (
            "running",
            "Asking for more explanation of entry {id}\u{2026}",
        ),
        (
            "ok",
            "Asked for more explanation of entry {id}. It stays open until you answer.",
        ),
        ("waiting", "Waiting for more explanation"),
        ("asked", "You asked: {text}"),
        ("explained", "More explanation: {text}"),
    ]);
    let ja = words([
        (
            "control",
            "\u{3082}\u{3063}\u{3068}\u{8a73}\u{3057}\u{304f}",
        ),
        (
            "confirm",
            "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306b}\u{3064}\u{3044}\u{3066}\u{3001}\u{3082}\u{3063}\u{3068}\u{8a73}\u{3057}\u{3044}\u{8aac}\u{660e}\u{3092}\u{6c42}\u{3081}\u{308b}",
        ),
        ("send", "\u{8aac}\u{660e}\u{3092}\u{6c42}\u{3081}\u{308b}"),
        (
            "running",
            "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306e}\u{8aac}\u{660e}\u{3092}\u{6c42}\u{3081}\u{3066}\u{3044}\u{307e}\u{3059}\u{2026}",
        ),
        (
            "ok",
            "\u{5224}\u{65ad}\u{5f85}\u{3061} {id} \u{306e}\u{8aac}\u{660e}\u{3092}\u{6c42}\u{3081}\u{307e}\u{3057}\u{305f}\u{3002}\u{56de}\u{7b54}\u{3059}\u{308b}\u{307e}\u{3067}\u{6b8b}\u{308a}\u{307e}\u{3059}\u{3002}",
        ),
        (
            "waiting",
            "\u{8aac}\u{660e}\u{3092}\u{5f85}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}",
        ),
        (
            "asked",
            "\u{3042}\u{306a}\u{305f}\u{306e}\u{8cea}\u{554f}: {text}",
        ),
        (
            "explained",
            "\u{8a73}\u{3057}\u{3044}\u{8aac}\u{660e}: {text}",
        ),
    ]);
    for (lang, want) in [("en", en), ("ja", ja)] {
        let m = screen::model(&status, NOW_MS, &Words::new(lang));
        assert_eq!(m["answers"]["explain_words"], want, "{lang}");
    }
}
