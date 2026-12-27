//! Declared test of Issue 2883: the screen model lists the requests a program handed over with the
//! person's key, each with its receipt and the Issues made from it, and never its text.
//!
//! The requests are handed over, asked about and ended through the door on a made ledger, and read
//! with the real program; what a filing or a read of GitHub would record is written as the door
//! writes it. No makibad, no port. Every name and number is made up.

use makiba::base::stub::Stub;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The project's repository.
const REPO: &str = "example-org/loom";
/// Stands in a request's text, and must be in nothing that is read.
const MARKER: &str = "zebra-quill-7731";

/// A channel that reaches the secretary and records nothing: a push confirms nothing.
struct Pushed;

impl Channel for Pushed {
    fn reaches(&self, _recipient: &str) -> bool {
        true
    }

    fn push(&self, _recipient: &str, _text: &str) -> Result<(), String> {
        Ok(())
    }
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
    door: Arc<Door>,
    person: String,
    secretary: String,
}

fn key(n: u32) -> String {
    format!("{n:032x}")
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir(root.join("state")).unwrap();
        let db = root.join("state/state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("loom", None, Some(&format!("https://github.com/{REPO}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, Some("first")).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            root,
            w,
            door: Arc::new(door),
            person,
            secretary,
        }
    }

    fn sec(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
            .unwrap_or_else(|e| panic!("{verb}: {:?} {}", e.kind, e.message))
    }

    /// Request `n` handed over; the requests of a test take the numbers 1, 2, 3 and on.
    fn hand(&self, n: u32) {
        let args = json!({"key": key(n), "from": "sample-dm", "words_by": "ai",
                          "text": format!("Make the {MARKER} faster.")});
        self.door
            .handle(Some(&self.person), "request", args, None, false)
            .unwrap_or_else(|e| panic!("request: {:?} {}", e.kind, e.message));
    }

    fn end_with(&self, id: i64, issues: &[i64]) {
        let issues: Vec<String> = issues.iter().map(|n| format!("{REPO}#{n}")).collect();
        self.sec("request_end", json!({"id": id, "issues": issues}));
    }

    fn end_why(&self, id: i64, why: &str) {
        self.sec("request_end", json!({"id": id, "why": why}));
    }

    /// The secretary reads its box, which confirms what waited there.
    fn read_box(&self) {
        self.sec("inbox", json!({}));
    }

    /// One delivery pass, which pushes and confirms nothing.
    fn push(&self) {
        Delivery::new(Box::new(Pushed))
            .with_pass_budget(Duration::MAX)
            .pass(&self.w)
            .unwrap();
    }

    fn sql(&self, batch: &str) {
        self.w
            .conn()
            .execute_batch(batch)
            .unwrap_or_else(|e| panic!("{batch}: {e}"));
    }

    fn text(&self, sql: &str) -> String {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// A call of `issue` as the door records it: `number` of `REPO` answered where it is done.
    fn issue_call(&self, actor: &str, idem: &str, action: &str, status: &str, number: i64) {
        let result = match status {
            "done" => json!({"ok": true, "result": {"repo": REPO, "number": number}}),
            _ => json!({"ok": false}),
        };
        self.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, idem, status, result_json, finished_at)
                 VALUES (?1, 'issue', ?2, ?3, ?4, ?5,
                         CASE WHEN ?4 <> 'accepted' THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
                params![
                    actor,
                    json!({"action": action, "repo": REPO}).to_string(),
                    idem,
                    status,
                    result.to_string()
                ],
            )
            .unwrap();
    }

    /// The secretary filed Issue `number` under the name of request `id`.
    fn filed(&self, id: i64, number: i64) {
        let idem = format!("makiba-request-{id}-1");
        self.issue_call("secretary", &idem, "create", "done", number);
    }

    /// When the call of `idem` was answered.
    fn answered(&self, idem: &str) -> String {
        self.text(&format!(
            "SELECT finished_at FROM commands WHERE idem = '{idem}'"
        ))
    }

    /// What a read of GitHub records of Issue `number`: the requests and Issues its lines name.
    fn read_of(&self, number: i64, requests: &[i64], follows: &[i64]) {
        let follows: Vec<String> = follows.iter().map(|n| format!("{REPO}#{n}")).collect();
        let payload = json!({"repo": REPO, "number": number, "requests": requests,
                             "follows": follows, "whole": true});
        self.w
            .conn()
            .execute(
                "INSERT INTO events (actor, kind, payload_json)
                 VALUES ('makibad', 'issue_origin_recorded', ?1)",
                [payload.to_string()],
            )
            .unwrap();
    }

    fn printed(&self, args: &[&str]) -> String {
        let out = Command::new(MAKIBA)
            .arg("screen")
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("LANG", "C")
            .env("TZ", "UTC")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "makiba screen {args:?}: {:?} {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.printed(args)).unwrap()
    }

    /// `model.requests` of interface 3, which interface 4 and its page give alike.
    fn requests(&self) -> Vec<Value> {
        let old = self.json(&["model"])["model"]["requests"].clone();
        let first = self.json(&["model", "--interface", "4"]);
        let list = old
            .as_array()
            .unwrap_or_else(|| panic!("no list of requests: {old}"))
            .clone();
        assert_eq!(first["model"]["requests"], old);
        assert_eq!(first["model"]["requests_total"], json!(list.len()));
        assert_eq!(first["model"]["requests_left_out"], json!(0));
        let page = self.json(&["page", "--list", "open", "--of", "requests"]);
        assert_eq!(page["entries"], old);
        list
    }

    /// The row of request `n`.
    fn row(&self, n: u32) -> Value {
        let all = self.requests();
        all.iter()
            .find(|r| r["key"] == json!(key(n)))
            .unwrap_or_else(|| panic!("no row of request {n}: {all:?}"))
            .clone()
    }

    fn received_at(&self, id: i64) -> String {
        self.text(&format!(
            "SELECT received_at FROM person_requests WHERE id = {id}"
        ))
    }

    fn ended_at(&self, id: i64) -> String {
        self.text(&format!(
            "SELECT ended_at FROM person_requests WHERE id = {id}"
        ))
    }

    /// When the secretary had the message of request `id`, as its delivery records it.
    fn delivered_at(&self, id: i64) -> String {
        self.text(&format!(
            "SELECT d.delivered_at FROM person_requests q
             JOIN messages m ON m.id = q.message_id
             JOIN event_deliveries d ON d.source_event_id = m.event_id
             WHERE q.id = {id} AND d.status = 'delivered'"
        ))
    }
}

fn pause() {
    std::thread::sleep(Duration::from_millis(5));
}

#[test]
fn each_state_has_its_row_and_its_times() {
    let org = Org::new();
    org.hand(1);
    pause();
    org.read_box();
    pause();
    org.hand(2);
    org.hand(3);
    org.hand(4);
    org.end_with(3, &[12, 7]);
    org.end_why(4, "It is there already.");
    org.push();
    let message: i64 = org
        .w
        .conn()
        .query_row(
            "SELECT message_id FROM person_requests WHERE id = 2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    org.sec("show", json!({"id": message}));

    let all = org.requests();
    let keys: Vec<&str> = all.iter().filter_map(|r| r["key"].as_str()).collect();
    assert_eq!(keys, [key(4), key(3), key(2), key(1)], "newest first");
    assert_eq!(
        org.row(1),
        json!({"key": key(1), "received_at": org.received_at(1), "state": "taken",
               "taken_at": org.delivered_at(1), "ended_at": null, "issues": [], "words": null})
    );
    assert_eq!(
        org.row(2),
        json!({"key": key(2), "received_at": org.received_at(2), "state": "waiting",
               "taken_at": null, "ended_at": null, "issues": [], "words": null})
    );
    assert_eq!(
        org.row(3),
        json!({"key": key(3), "received_at": org.received_at(3), "state": "ended",
               "taken_at": org.ended_at(3), "ended_at": org.ended_at(3),
               "issues": [format!("{REPO}#7"), format!("{REPO}#12")], "words": null})
    );
    assert_eq!(
        org.row(4),
        json!({"key": key(4), "received_at": org.received_at(4), "state": "ended",
               "taken_at": org.ended_at(4), "ended_at": org.ended_at(4), "issues": [],
               "words": "It is there already."})
    );
}

#[test]
fn an_act_of_the_secretary_on_a_request_shows_that_it_had_it() {
    let org = Org::new();
    org.hand(1);
    org.hand(2);
    pause();
    org.filed(1, 5);
    let ask = json!({"action": "add", "request": 2, "question": "Is it for this one?",
        "background": "It names none.", "if_yes": "It is filed.", "if_no": "Nothing is filed.",
        "recommend": "yes", "why": "The page is there."});
    org.sec("pending", ask);
    let asked =
        org.text("SELECT finished_at FROM commands WHERE actor = 'secretary' AND verb = 'pending'");

    let filed = json!(org.answered("makiba-request-1-1"));
    assert_eq!(org.row(1)["state"], json!("taken"));
    assert_eq!(org.row(1)["taken_at"], filed);
    assert_eq!(org.row(2)["state"], json!("taken"));
    assert_eq!(org.row(2)["taken_at"], json!(asked));

    // A confirmation that comes after the act moves no time, and the end none either.
    pause();
    org.read_box();
    assert_eq!(org.row(1)["taken_at"], filed);
    assert_eq!(org.row(2)["taken_at"], json!(asked));
    org.end_why(1, "It is there already.");
    assert_eq!(org.row(1)["taken_at"], filed);
}

#[test]
fn what_does_not_show_that_the_secretary_had_it_leaves_it_waiting() {
    let org = Org::new();
    // A filing under the name of request 1 made before the request, at the same time.
    org.issue_call("secretary", "makiba-request-1-9", "create", "done", 30);
    pause();
    org.hand(1);
    org.sql(
        "UPDATE commands SET finished_at = (SELECT received_at FROM person_requests WHERE id = 1)
         WHERE idem = 'makiba-request-1-9'",
    );
    org.issue_call("secretary", "makiba-request-1-1", "read", "done", 31);
    org.issue_call("secretary", "makiba-request-1-2", "create", "rejected", 32);
    org.issue_call("secretary", "makiba-request-1-3", "create", "failed", 33);
    org.sql(
        "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at) VALUES
         ('secretary', 'pending', '{\"action\":\"add\",\"request\":1}', 'rejected',
          '{\"ok\":false}', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
    );
    let ask = json!({"action": "add", "request": 1, "question": "Is it for this one?",
        "background": "It names none.", "if_yes": "It is filed.", "if_no": "Nothing is filed.",
        "recommend": "yes", "why": "The page is there."});
    org.door
        .handle(Some(&org.person), "pending", ask, None, false)
        .unwrap_or_else(|e| panic!("pending add of the person: {:?} {}", e.kind, e.message));

    let row = org.row(1);
    assert_eq!(row["state"], json!("waiting"), "{row}");
    assert_eq!(row["taken_at"], Value::Null, "{row}");
}

#[test]
fn a_filing_still_unanswered_does_not_move_the_time_when_it_is_answered() {
    let org = Org::new();
    org.hand(1);
    org.issue_call("secretary", "makiba-request-1-1", "create", "accepted", 5);
    pause();
    org.read_box();
    let taken = org.delivered_at(1);
    assert_eq!(org.row(1)["taken_at"], json!(taken));
    pause();
    org.sql(
        "UPDATE commands SET status = 'done', finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE idem = 'makiba-request-1-1'",
    );
    assert_eq!(org.row(1)["taken_at"], json!(taken));
}

#[test]
fn an_ended_request_is_listed_for_thirty_days() {
    let org = Org::new();
    org.hand(1);
    org.hand(2);
    org.end_why(1, "It is there already.");
    org.end_why(2, "It is there already.");
    for (id, days) in [(1, 29), (2, 31)] {
        org.sql(&format!(
            "UPDATE person_requests SET
               received_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','-40 days'),
               ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','-{days} days')
             WHERE id = {id}"
        ));
    }
    let keys: Vec<Value> = org.requests().iter().map(|r| r["key"].clone()).collect();
    assert_eq!(keys, [json!(key(1))]);
}

#[test]
fn with_no_request_the_list_is_there_and_empty() {
    let org = Org::new();
    assert_eq!(org.requests(), Vec::<Value>::new());
}

#[test]
fn the_issues_are_those_made_from_the_request() {
    let org = Org::new();
    org.hand(1);
    org.filed(1, 5);
    // A follow-up of it, and an Issue whose line Request: names it, filed under no name of it.
    org.read_of(6, &[], &[5]);
    org.read_of(8, &[1], &[]);
    let made = json!([format!("{REPO}#5"), format!("{REPO}#8")]);
    assert_eq!(org.row(1)["issues"], made);
    org.read_of(5, &[1], &[]);
    org.end_with(1, &[5]);
    assert_eq!(org.row(1)["issues"], made);
}

#[test]
fn the_text_of_a_request_is_nowhere_and_the_sample_holds_each_state() {
    let org = Org::new();
    org.hand(1);
    org.hand(2);
    org.read_box();
    org.end_why(2, "It is there already.");
    for args in [
        &["model"][..],
        &["model", "--interface", "4"],
        &["page", "--list", "open", "--of", "requests"],
        &["model", "--sample"],
        &["model", "--sample", "--interface", "4"],
    ] {
        let out = org.printed(args);
        assert!(!out.contains(MARKER), "{args:?} holds the text");
    }
    let sample = org.json(&["model", "--sample"]);
    let rows = sample["model"]["requests"]
        .as_array()
        .unwrap_or_else(|| panic!("the sample has no requests"));
    for state in ["waiting", "taken", "ended"] {
        assert!(rows.iter().any(|r| r["state"] == state), "no {state} row");
    }
}
