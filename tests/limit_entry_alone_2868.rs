//! Issue 2868: an entry that accepts a known limit for one head (`pending add` with `limit` and
//! `head`) carries no other permission: makibad words such an entry itself, and its words name
//! neither review rounds, nor edits of existing tests, nor a design.
//!
//! - A new add that gives one of them is refused, and so is a later add of the same question.
//! - An entry an older makibad let hold both is neither escalated nor answered yes; a no and a
//!   withdraw work.
//!
//! The same rule for an entry that also holds a review's findings is
//! `tests/done_accepted_limit_1835.rs`. The door runs in this process on a temporary `state.db`
//! with the stand-in base, as `tests/close_limit_landed_2491.rs` does.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

const TASK: &str = "t1";
const HEAD: &str = "77405f7aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// A limit that names the file and the rounds, so that the question's first line does, and only
/// the rule under test refuses them.
const LIMIT: &str = "tests/a.rs needs 9 rounds";
const REASON: &str = "the person takes the head as it is";
/// The rule's words.
const RULE: &str = "an entry that accepts a known limit takes no";

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
}

/// An organization of its own with the one task `TASK`, whose worker is up.
fn org() -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let base = Arc::new(Stub::new());
    let run = w
        .upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let worker = format!("w-{TASK}");
    issue_key(&w, Role::Worker, &worker, Some(run), None).unwrap();
    base.launch(&LaunchSpec {
        argv: vec!["sleep".into(), "60".into()],
        cwd: "/".into(),
        name: worker,
        tags: BTreeMap::from([
            ("makiba.role".to_string(), "worker".to_string()),
            ("makiba.task_id".to_string(), TASK.to_string()),
        ]),
        env: BTreeMap::new(),
        unset: vec![],
    })
    .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, base, "fake".into());
    Org {
        _tmp: tmp,
        db,
        door,
        person,
        secretary,
    }
}

/// makibad's form of the question that accepts `LIMIT` for `HEAD`, word for word.
fn question() -> String {
    format!(
        "Accept as a known limit of {TASK} and close it as completed once head {} lands by your \
         own merge: {LIMIT}",
        &HEAD[..7]
    )
}

/// Each permission the words of the entry do not name, as `pending add` takes it.
fn permissions() -> [Value; 4] {
    [
        json!({"review_rounds": 9}),
        json!({"review_rounds": 9, "review_kind": "diff"}),
        json!({"edits_tests": ["tests/a.rs"]}),
        json!({"stop_kind": "design"}),
    ]
}

/// `a` with the fields of `b`.
fn with(mut a: Value, b: &Value) -> Value {
    for (k, v) in b.as_object().unwrap() {
        a[k] = v.clone();
    }
    a
}

fn limit() -> Value {
    json!({"limit": LIMIT, "head": HEAD})
}

/// The message of a refusal by the rule.
fn by_the_rule(r: Response, case: &Value) -> String {
    match r {
        Ok(v) => panic!("{case} is taken: {v}"),
        Err(e) => {
            assert!(e.message.contains(RULE), "{case}: {e:?}");
            format!("{} {}", e.message, e.hint)
        }
    }
}

impl Org {
    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    /// The secretary's add of the question with the five parts and `more`.
    fn add(&self, more: &Value) -> Response {
        let args = json!({"action": "add", "task": TASK, "question": question(),
            "background": "the last diff review left a finding",
            "if_yes": "the run closes once that head lands", "if_no": "the run stays open",
            "recommend": "yes", "why": REASON});
        self.ask(&self.secretary, "pending", with(args, more))
    }

    /// An add of the question that gives only `more`.
    fn add_only(&self, more: &Value) -> Response {
        let args = json!({"action": "add", "task": TASK, "question": question()});
        self.ask(&self.secretary, "pending", with(args, more))
    }

    fn act(&self, action: &str, id: i64) -> Response {
        self.ask(
            &self.secretary,
            "pending",
            json!({"action": action, "id": id}),
        )
    }

    fn answer(&self, id: i64, answer: &str) -> Response {
        self.ask(&self.person, "answer", json!({"id": id, "answer": answer}))
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn entries(&self) -> i64 {
        self.count("SELECT count(*) FROM pending")
    }

    /// The status, the answer and the context of entry `id`.
    fn entry(&self, id: i64) -> (String, Option<String>, Value) {
        self.conn()
            .query_row(
                "SELECT status, answer, context_json FROM pending WHERE id = ?1",
                [id],
                |r| {
                    let context: String = r.get(2)?;
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        serde_json::from_str(&context).unwrap(),
                    ))
                },
            )
            .unwrap()
    }

    /// An entry that accepts the limit and holds `more`, with no part but its why, written straight
    /// into the ledger as an older makibad left it; its id.
    fn left(&self, status: &str, more: &Value) -> i64 {
        let context = with(
            json!({"why": REASON,
                   "accepts_limit": {"task": TASK, "finding": LIMIT, "head": HEAD}}),
            more,
        );
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3, ?4)",
                params![TASK, question(), context.to_string(), status],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    /// The worker's last diff review: it read `HEAD` and left one Blocker.
    fn review(&self) {
        let result = json!({"result": {
            "verdict": "passed", "kind": "diff", "reader": "codex", "round": 1, "head": HEAD,
            "findings": {"blocker": 1, "major": 0, "minor": 0},
            "open": [{"finding": "[Blocker] a.rs:1 - broken - fix it", "round": 1,
                      "asked": null}],
        }});
        StateWriter::open(&self.db)
            .unwrap()
            .conn()
            .execute(
                "INSERT INTO commands (received_at, actor, verb, args_json, status, result_json,
                                       finished_at)
                 VALUES (?1, ?2, 'review', '{\"kind\":\"diff\"}', 'done', ?3, ?1)",
                params![
                    "2000-01-01T00:00:00.000Z",
                    format!("w-{TASK}"),
                    result.to_string()
                ],
            )
            .unwrap();
    }

    /// No allowance of review rounds was ever changed.
    fn no_rounds_raised(&self) {
        let raised =
            self.count("SELECT count(*) FROM events WHERE kind = 'codex_round_cap_changed'");
        assert_eq!(raised, 0);
    }
}

/// 1. A new entry that accepts a limit takes no other permission, with no review of its head and
///    with one whose findings it does not accept.
#[test]
fn a_new_entry_that_accepts_a_limit_takes_no_other_permission() {
    let o = org();
    for more in permissions() {
        by_the_rule(o.add(&with(limit(), &more)), &more);
    }
    o.review();
    // The review stands: the list, or `[]`, must be given.
    let unlisted = o.add(&limit()).unwrap_err();
    assert!(
        unlisted.message.contains("findings holds every finding"),
        "{unlisted:?}"
    );
    for more in permissions() {
        let more = with(more, &json!({"findings": []}));
        by_the_rule(o.add(&with(limit(), &more)), &more);
    }
    assert_eq!(o.entries(), 0);

    // What grants nothing is taken as before.
    for more in [json!({"stop_kind": "scope"}), json!({"stop_line": "gate"})] {
        let o = org();
        let r = o.add(&with(limit(), &more));
        assert!(r.is_ok(), "{more}: {r:?}");
    }
}

/// 2. A later add of the same question puts none on the open entry.
#[test]
fn a_later_add_of_the_question_puts_no_permission_on_the_open_entry() {
    let o = org();
    let id = o.add(&limit()).unwrap()["id"].as_i64().unwrap();
    let before = o.entry(id);
    for more in permissions() {
        by_the_rule(o.add_only(&more), &more);
        by_the_rule(o.add_only(&with(limit(), &more)), &more);
    }
    assert_eq!(o.entry(id), before);
    assert_eq!(o.entries(), 1);

    let r = o.add_only(&json!({"background": "more of it"}));
    assert_eq!(r.unwrap()["id"], id);
    assert_eq!(o.entry(id).2["background"], "more of it");
}

/// 3. An entry that holds the limit and another permission already grants nothing.
#[test]
fn an_entry_left_with_both_is_not_escalated_and_takes_no_yes() {
    // As the ledger holds them: `stop_kind` is the field `kind`.
    let rounds = json!({"review_rounds": 9});
    let others = [
        json!({"edits_tests": ["tests/a.rs"]}),
        json!({"kind": "design"}),
    ];
    for more in [&rounds].into_iter().chain(&others) {
        // Still open: no add fills it in, and it is put to nobody.
        let o = org();
        let id = o.left("open", more);
        let before = o.entry(id);
        by_the_rule(o.add_only(&json!({"background": "more of it"})), more);
        // It lacks four of its parts too, which an add could not fill in.
        let told = by_the_rule(o.act("escalate", id), more);
        assert!(told.contains("withdraw it"), "{told}");
        let told = by_the_rule(o.answer(id, "yes"), more);
        assert!(told.contains("tell the secretary to withdraw"), "{told}");
        assert_eq!(o.entry(id), before);
        o.no_rounds_raised();
        // The way out: withdrawn, and asked again with the limit alone.
        o.act("withdraw", id).unwrap();
        let again = o.add(&limit()).unwrap()["id"].as_i64().unwrap();
        assert_ne!(again, id);
        o.act("escalate", again).unwrap();
        o.answer(again, "yes").unwrap();
        assert_eq!(o.entry(again).1.as_deref(), Some("yes"));

        // Put to the person before the change.
        let o = org();
        let id = o.left("escalated", more);
        let before = o.entry(id);
        let told = by_the_rule(o.answer(id, "yes"), more);
        assert!(told.contains("tell the secretary to withdraw"), "{told}");
        assert_eq!(o.entry(id), before);
        o.answer(id, "no").unwrap();
        let said_no = o.entry(id);
        assert_eq!(said_no.1.as_deref(), Some("no"));
        let messages = "SELECT count(*) FROM messages";
        let sent = o.count(messages);
        // The person's yes in place of their no, whose message no worker has got yet.
        if more == &rounds {
            let e = o.answer(id, "yes").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
            assert!(e.message.contains("is answered already"), "{e:?}");
        } else {
            let told = by_the_rule(o.answer(id, "yes"), more);
            assert!(told.contains("the answer no stands"), "{told}");
        }
        assert_eq!(o.entry(id), said_no);
        assert_eq!(o.count(messages), sent);
        o.no_rounds_raised();
    }
}
