//! Issue 2491: a run whose accepted limit landed by the person's own merge closes as completed on
//! the person's one yes, with no second question.
//!
//! - The secretary's `pending add` with `limit` and `head` stores the field `accepts_limit`; its
//!   question is makibad's form word for word and it takes no plain words: makibad words it, in
//!   the person's language (`makiba status`).
//! - The secretary's `close` with that limit, the entry's why as reason and the entry as
//!   `pending` closes the run as completed when the person themself answered yes and that very
//!   head landed with `merged_via` `hand`; another head, a merge that was makibad's, or a yes that
//!   is not the person's own is refused, and today's question still closes it.
//!
//! The door runs in this process on a temporary `state.db` with the stand-in base, as
//! `tests/close_accepted_limit.rs` does; a merge is a `pr_opened` and a `pr_merged` event of the
//! run as the PR watch writes them.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::pending::PLAIN_PARTS;
use makiba::screen::Words;
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const REPO: &str = "o/n";
/// The head the person's yes names, and one that shares its first seven characters.
const HEAD: &str = "77405f7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TWIN: &str = "77405f7bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "3333333333333333333333333333333333333333";
const MERGE: &str = "2222222222222222222222222222222222222222";
const FINDING: &str = "src/a.rs: the hook reads a path twice";
const REASON: &str = "the person lands the head by their own merge with this limit";
const EARLY: &str = "2000-01-01T00:00:00.000Z";

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    base: Arc<Stub>,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new(tasks: &[&str]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let base = Arc::new(Stub::new());
        for task in tasks {
            let run = w
                .upsert_run(&RunUpsert {
                    task_id: task,
                    project_slug: "p",
                    status: Some("in_use"),
                    ..Default::default()
                })
                .unwrap();
            issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
            base.launch(&LaunchSpec {
                argv: vec!["sleep".into(), "60".into()],
                cwd: "/".into(),
                name: format!("w-{task}"),
                tags: BTreeMap::from([
                    ("makiba.role".to_string(), "worker".to_string()),
                    ("makiba.task_id".to_string(), task.to_string()),
                ]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
        }
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, base.clone(), "fake".into());
        Org {
            tmp,
            db,
            base,
            door,
            person,
            secretary,
        }
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.db).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn event(&self, kind: &str, task: Option<&str>, payload: Value) -> i64 {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: task,
                ..Default::default()
            })
            .unwrap()
    }

    /// The worker's last diff review, found a blocker, long before any question.
    fn review(&self, task: &str) {
        let result = json!({"result": {
            "verdict": "passed", "kind": "diff", "reader": "codex", "round": 5,
            "head": HEAD, "findings": {"blocker": 1, "major": 0, "minor": 0},
        }});
        self.writer()
            .conn()
            .execute(
                "INSERT INTO commands (received_at, actor, verb, args_json, status, result_json,
                                       finished_at)
                 VALUES (?1, ?2, 'review', '{\"kind\":\"diff\"}', 'done', ?3, ?1)",
                params![EARLY, format!("w-{task}"), result.to_string()],
            )
            .unwrap();
    }

    /// `task`'s pull request 7 read merged at `head`, classed `via`.
    fn landed(&self, task: &str, head: &str, via: &str) {
        self.review(task);
        self.event(
            "pr_opened",
            Some(task),
            json!({"repo": REPO, "pr": 7, "head_oid": head}),
        );
        self.event(
            "pr_merged",
            Some(task),
            json!({"repo": REPO, "pr": 7, "title": "t", "merged_at": EARLY,
                   "merge_commit": MERGE, "task_id": task, "merged_by": null,
                   "head_oid": head, "merged_via": via}),
        );
    }

    /// The secretary's add of `question` for `task` with the five parts and `more`.
    fn add(&self, task: &str, question: &str, more: Value) -> Response {
        let mut args = json!({"action": "add", "task": task, "question": question,
               "background": "diff round 5 left a blocker",
               "if_yes": "the run closes as completed once that head lands by your own merge",
               "if_no": "the run stays open",
               "recommend": "yes", "why": REASON});
        for (k, v) in more.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.ask(&self.secretary, "pending", args)
    }

    /// The entry that accepts `FINDING` of `task` for `head`; its id.
    fn ask_limit(&self, task: &str, head: &str) -> i64 {
        let v = self
            .add(
                task,
                &landed_question(task, head),
                json!({"limit": FINDING, "head": head}),
            )
            .unwrap();
        v["id"].as_i64().unwrap()
    }

    fn answer(&self, key: &str, id: i64, decided_by: Option<&str>) {
        let mut args = json!({"id": id, "answer": "yes"});
        if let Some(d) = decided_by {
            args["decided_by"] = json!(d);
        }
        self.ask(key, "answer", args).unwrap();
    }

    fn close(&self, pending: i64) -> Response {
        self.ask(
            &self.secretary,
            "close",
            json!({"task_id": task_of(pending, &self.conn()), "limit": FINDING,
                   "reason": REASON, "pending": pending}),
        )
    }

    fn status(&self, task: &str) -> String {
        self.conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The payload of each `run_closed` of `task`.
    fn closed(&self, task: &str) -> Vec<Value> {
        let conn = self.conn();
        let mut q = conn
            .prepare(
                "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE e.kind = 'run_closed' AND r.task_id = ?1 ORDER BY e.id",
            )
            .unwrap();
        q.query_map([task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// The ids of `task`'s pending entries.
    fn entries(&self, task: &str) -> Vec<i64> {
        let conn = self.conn();
        let mut q = conn
            .prepare(
                "SELECT p.id FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 ORDER BY p.id",
            )
            .unwrap();
        q.query_map([task], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// What entry `id` holds in `accepts_limit`.
    fn accepts(&self, id: i64) -> Value {
        let text: Option<String> = self
            .conn()
            .query_row(
                "SELECT json_extract(context_json, '$.accepts_limit') FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        text.map_or(Value::Null, |t| serde_json::from_str(&t).unwrap())
    }

    /// `task` is still open: `in_use`, no `run_closed`, its terminal listed.
    fn untouched(&self, task: &str) {
        assert_eq!(self.status(task), "in_use");
        assert!(self.closed(task).is_empty(), "{:?}", self.closed(task));
        assert!(
            self.base.list().unwrap().iter().any(|t| t
                .tags
                .get("makiba.task_id")
                .map(String::as_str)
                == Some(task))
        );
    }

    /// `makiba status --json` on this state folder.
    fn status_json(&self) -> Value {
        let root = self.tmp.path();
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", root)
            .env("MAKIBA_PERSON_KEY", root.join("person.key"))
            .env("MAKIBA_GATE_KEY", root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)))
    }
}

fn task_of(pending: i64, conn: &Connection) -> String {
    conn.query_row(
        "SELECT r.task_id FROM pending p JOIN runs r ON r.id = p.run_id WHERE p.id = ?1",
        [pending],
        |r| r.get(0),
    )
    .unwrap()
}

/// makibad's form of the question that accepts `FINDING` of `task` for `head`, word for word.
fn landed_question(task: &str, head: &str) -> String {
    format!(
        "Accept as a known limit of {task} and close it as completed once head {} lands by your \
         own merge: {FINDING}",
        &head[..7]
    )
}

/// Today's question for the limit, word for word.
fn limit_question(task: &str) -> String {
    format!("Accept as a known limit of {task} and close it as completed: {FINDING}")
}

fn refused(r: Response, kind: ErrorKind) -> String {
    let e = r.unwrap_err();
    assert_eq!(e.kind, kind, "{e:?}");
    e.message
}

#[test]
fn the_persons_yes_for_the_head_they_landed_closes_the_run_with_no_second_question() {
    let org = Org::new(&["t1"]);
    let id = org.ask_limit("t1", HEAD);
    assert_eq!(
        org.accepts(id),
        json!({"task": "t1", "finding": FINDING, "head": HEAD})
    );
    org.answer(&org.person, id, None);
    org.landed("t1", HEAD, "hand");

    org.close(id).unwrap();
    assert_eq!(org.status("t1"), "completed");
    let closed = org.closed("t1");
    assert_eq!(closed.len(), 1, "{closed:?}");
    let limit = &closed[0]["limit"];
    assert_eq!(closed[0]["status"], "completed");
    assert_eq!(limit["finding"], FINDING);
    assert_eq!(limit["reason"], REASON);
    assert_eq!(limit["accepted_by"], "person");
    assert_eq!(limit["pending_id"], id);
    assert_eq!(limit["merge"]["pr"], 7);
    // No second entry was written or needed.
    assert_eq!(org.entries("t1"), vec![id]);
}

#[test]
fn another_head_landed_still_needs_the_second_question() {
    let org = Org::new(&["t1"]);
    let id = org.ask_limit("t1", HEAD);
    org.answer(&org.person, id, None);
    org.landed("t1", OTHER, "hand");

    let message = refused(org.close(id), ErrorKind::Conflict);
    assert!(message.contains(OTHER), "{message}");
    org.untouched("t1");

    let second = org.add("t1", &limit_question("t1"), json!({})).unwrap()["id"]
        .as_i64()
        .unwrap();
    org.answer(&org.person, second, None);
    org.close(second).unwrap();
    assert_eq!(org.status("t1"), "completed");
    assert_eq!(org.closed("t1")[0]["limit"]["pending_id"], second);
}

#[test]
fn a_merge_that_was_not_the_persons_own_does_not_close_it() {
    for via in ["gate", "unknown"] {
        let org = Org::new(&["t1"]);
        let id = org.ask_limit("t1", HEAD);
        org.answer(&org.person, id, None);
        org.landed("t1", HEAD, via);
        refused(org.close(id), ErrorKind::Conflict);
        org.untouched("t1");
    }
}

#[test]
fn a_yes_that_is_not_the_persons_own_does_not_close_it() {
    for decided_by in ["person", "operator", "secretary"] {
        let org = Org::new(&["t1"]);
        let id = org.ask_limit("t1", HEAD);
        org.answer(&org.secretary, id, Some(decided_by));
        org.landed("t1", HEAD, "hand");
        refused(org.close(id), ErrorKind::Conflict);
        org.untouched("t1");
    }
}

#[test]
fn the_entry_is_worded_by_makibad_and_keeps_what_it_accepts() {
    let org = Org::new(&["t1"]);
    let plain = json!({"question": "q", "if_yes": "y", "if_no": "n", "recommend": "r",
                       "why": "w", "language": "en"});
    // Both of limit and head, or neither.
    refused(
        org.add(
            "t1",
            &landed_question("t1", HEAD),
            json!({"limit": FINDING}),
        ),
        ErrorKind::Usage,
    );
    refused(
        org.add("t1", &landed_question("t1", HEAD), json!({"head": HEAD})),
        ErrorKind::Usage,
    );
    refused(
        org.add(
            "t1",
            &landed_question("t1", HEAD),
            json!({"limit": FINDING, "head": &HEAD[..7]}),
        ),
        ErrorKind::Usage,
    );
    // A question that asks for something else is no acceptance, whatever it holds.
    refused(
        org.add(
            "t1",
            &format!("Fix this known limit at {}? {FINDING}", &HEAD[..7]),
            json!({"limit": FINDING, "head": HEAD}),
        ),
        ErrorKind::Usage,
    );
    // makibad words it: no plain words are taken.
    refused(
        org.add(
            "t1",
            &landed_question("t1", HEAD),
            json!({"limit": FINDING, "head": HEAD, "plain": plain}),
        ),
        ErrorKind::Usage,
    );
    assert!(org.entries("t1").is_empty());

    let id = org.ask_limit("t1", HEAD);
    // The same question for another full head with the same seven characters changes nothing.
    assert_eq!(&TWIN[..7], &HEAD[..7]);
    assert_eq!(landed_question("t1", TWIN), landed_question("t1", HEAD));
    refused(
        org.add(
            "t1",
            &landed_question("t1", TWIN),
            json!({"limit": FINDING, "head": TWIN}),
        ),
        ErrorKind::Conflict,
    );
    assert_eq!(org.accepts(id)["head"], HEAD);
    // Plain words added later to the same question are refused, open or escalated.
    refused(
        org.add("t1", &landed_question("t1", HEAD), json!({"plain": plain})),
        ErrorKind::Usage,
    );
    org.ask(
        &org.secretary,
        "pending",
        json!({"action": "escalate", "id": id}),
    )
    .unwrap();
    refused(
        org.add("t1", &landed_question("t1", HEAD), json!({"plain": plain})),
        ErrorKind::Usage,
    );
    // Nor are they taken by an explanation.
    org.event(
        "pending_explain_asked",
        Some("t1"),
        json!({"pending_id": id}),
    );
    refused(
        org.ask(
            &org.secretary,
            "pending",
            json!({"action": "explained", "id": id, "text": "an explanation",
                   "plain": plain}),
        ),
        ErrorKind::Usage,
    );
    assert_eq!(org.entries("t1"), vec![id]);
    assert_eq!(org.accepts(id)["head"], HEAD);
}

#[test]
fn an_entry_asked_without_accepting_a_limit_is_not_turned_into_one() {
    let org = Org::new(&["t1"]);
    let plain = json!({"question": "q", "if_yes": "y", "if_no": "n", "recommend": "r",
                       "why": "w", "language": "en"});
    let question = landed_question("t1", HEAD);
    let id = org.add("t1", &question, json!({"plain": plain})).unwrap()["id"]
        .as_i64()
        .unwrap();
    refused(
        org.add("t1", &question, json!({"limit": FINDING, "head": HEAD})),
        ErrorKind::Conflict,
    );
    assert_eq!(org.accepts(id), Value::Null);
    assert_eq!(org.entries("t1"), vec![id]);
}

#[test]
fn the_person_reads_makibads_words_in_their_language() {
    let org = Org::new(&["t1"]);
    org.event(
        "config_set",
        None,
        json!({"project": "", "key": "conversation_language", "value": "ja"}),
    );
    let id = org.ask_limit("t1", HEAD);
    // makibad words it, so it is put to the person without plain words of the secretary's.
    org.ask(
        &org.secretary,
        "pending",
        json!({"action": "escalate", "id": id}),
    )
    .unwrap();

    let status = org.status_json();
    let entry = status["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("entry {id} is listed: {status}"));
    let ja = Words::new("ja");
    let values = [("task", "t1".to_string()), ("head", HEAD[..7].to_string())];
    let plain = &entry["plain"];
    assert_eq!(plain["fixed"]["case"], "landed_limit", "{entry}");
    for part in PLAIN_PARTS {
        let text = ja.fill(&format!("own.landed_limit.{part}"), &values);
        assert!(!text.starts_with("own.") && !text.contains('{'), "{text}");
        assert_eq!(plain[part], json!(text), "{part}: {entry}");
    }
    assert!(
        plain["question"].as_str().unwrap().contains(&HEAD[..7]),
        "{entry}"
    );
    assert_eq!(plain["shown"], json!([FINDING, HEAD]), "{entry}");
}
