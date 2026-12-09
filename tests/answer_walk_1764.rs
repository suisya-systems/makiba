//! Issue 1764: `makiba answer` with no arguments lists what waits for the person and answers it in
//! place (goal G2: the flow of work does not wait for the person's turn). No terminal anywhere.
//!
//! 1. The list, from a `state.db` read as `makiba status` reads it: the open and escalated
//!    entries, then the proposed ranges, numbered from 1 with their kinds; an answered entry and
//!    an approved range are not in it.
//! 2. A yes with a note and a no without one are the Commands of the existing lines
//!    `answer <id> yes --note <t>` and `answer <id> no` (the same request); an item left for later
//!    gives none; `q` ends before the next item.
//! 3. A yes on a landing and on a range is the Command of the existing line `merge approve <id>`
//!    and `range approve <id>`, never with `--yes`; a hand-merge request shows its link and takes
//!    no act. And the real binary, answered `y` then `n` at `range approve`'s own question, shows
//!    that question and sends nothing to the door.
//! 4. The binary refuses without the person key (no file, or an empty one: what a read the
//!    sandbox denies gives), as the operator, with an invalid actor and with a `state.db` it
//!    cannot read; nothing reaches the door. The existing `answer <id> yes --note` is unchanged.
//! 5. Control and bidirectional characters of an entry are escaped in what the walk prints.

use clap::Parser;
use makiba::answer_walk::{Kind, Waiting, escape, waiting, walk};
use makiba::base::stub::Stub;
use makiba::cli::{Command as Verb, Makiba, request};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// A `state.db` with project `p`, the person's and the operator's keys, and the door served on
/// the test transport, which keeps every request it is sent.
struct Case {
    _door: Arc<Door>,
    tmp: tempfile::TempDir,
    db: PathBuf,
    door_path: PathBuf,
    person_key: PathBuf,
    operator_key: PathBuf,
    person: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Case {
    fn new() -> Case {
        makiba::transport::allow_test_endpoints();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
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
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let keys = tmp.path().join("config");
        std::fs::create_dir_all(&keys).unwrap();
        let person_key = keys.join("person.key");
        std::fs::write(&person_key, format!("{person}\n")).unwrap();
        let operator_key = keys.join("operator.key");
        std::fs::write(&operator_key, format!("{operator}\n")).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let door_path = serve(tmp.path(), door.clone(), requests.clone());
        Case {
            _door: door,
            tmp,
            db,
            door_path,
            person_key,
            operator_key,
            person,
            requests,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// A pending entry of `kind` and `status`, with `context`; its id.
    fn entry(&self, kind: &str, status: &str, question: &str, context: Value) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), ?1, ?2, ?3, ?4)",
            params![kind, question, context.to_string(), status],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    /// A range of `p` with `status`; when proposed, with one complete read.
    fn range(&self, status: &str) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[7, 8]', 1, 1, 'Do it.',
                     'secretary', ?1,
                     CASE WHEN ?1 = 'proposed' THEN NULL ELSE 'human' END,
                     CASE WHEN ?1 = 'proposed' THEN NULL ELSE 'person' END,
                     CASE WHEN ?1 = 'proposed' THEN NULL
                          ELSE strftime('%Y-%m-%dT%H:%M:%fZ','now') END)",
            [status],
        )
        .unwrap();
        let id = c.last_insert_rowid();
        drop(c);
        if status == "proposed" {
            StateWriter::open(&self.db)
                .unwrap()
                .append_event(&NewEvent {
                    kind: "range_read",
                    actor: Some("makibad"),
                    payload: Some(&json!({"range_id": id, "complete": true, "through": 0})),
                    ..Default::default()
                })
                .unwrap();
        }
        id
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }

    /// The `makiba` binary in the person's shell with `input` on its stdin; `env` set over it.
    fn makiba(&self, input: &str, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let mut c = Command::new(MAKIBA);
        c.args(args)
            .env("MAKIBA_STATE_DIR", self.db.parent().unwrap())
            .env("MAKIBA_PERSON_KEY", &self.person_key)
            .env("MAKIBA_OPERATOR_KEY", &self.operator_key)
            .env(
                "MAKIBA_APPROVAL_KEY",
                self.tmp.path().join("config/approval.key"),
            )
            .env("MAKIBA_DOOR", &self.door_path)
            .env("MAKIBA_TEST_TRANSPORT", "tcp")
            .env("XDG_RUNTIME_DIR", self.tmp.path().join("run"))
            .env_remove("MAKIBA_ACTOR")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            c.env(k, v);
        }
        let mut child = c.spawn().unwrap();
        // A command that refuses before it reads may have closed its stdin already: what it
        // refused with is in its output, not in a broken pipe here.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// The door served on the test transport, as tests/range_resume_preview.rs serves it, keeping
/// each request.
fn serve(dir: &Path, door: Arc<Door>, kept: Arc<Mutex<Vec<Value>>>) -> PathBuf {
    let path = dir.join("door.sock");
    let listener = makiba::transport::listen(&path).unwrap();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                return;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            kept.lock().unwrap().push(req.clone());
            let answer = match door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ) {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => json!({"ok": false, "error": {"kind": e.kind.as_str(),
                                 "message": e.message, "hint": e.hint}}),
            };
            let mut s = s;
            let _ = writeln!(s, "{answer}");
        })
    });
    path
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The Command of the person's line `makiba <args>`.
fn line(args: &[&str]) -> Verb {
    Makiba::try_parse_from(std::iter::once("makiba").chain(args.iter().copied()))
        .unwrap()
        .verb
}

/// Walk `items` over `status` with `input`, one line each; the Commands acted and what was
/// printed.
fn walked(status: &Value, items: &[Waiting], input: &[&str]) -> (Vec<Verb>, String) {
    let mut lines = input.iter().map(|l| format!("{l}\n"));
    let mut read = || lines.next();
    let mut out = Vec::new();
    let mut acted = Vec::new();
    walk(status, items, &mut read, &mut out, &mut |c| acted.push(c));
    (acted, String::from_utf8(out).unwrap())
}

/// The seeded case of points 1 to 3: two questions (one escalated), a landing, a hand-merge
/// request, an answered entry, a proposed and an approved range.
struct Seeded {
    case: Case,
    q1: i64,
    q2: i64,
    landing: i64,
    hand: i64,
    range: i64,
}

fn seeded() -> Seeded {
    let case = Case::new();
    let q1 = case.entry("question", "open", "Take the first way?", json!({}));
    let q2 = case.entry(
        "question",
        "escalated",
        "Take the second way?",
        json!({"recommend": "yes", "why": "it is shorter"}),
    );
    let landing = case.entry(
        "merge",
        "open",
        "Approve the merge of o/p#3?",
        json!({"repo": "o/p", "pr": 3, "head": "a".repeat(40), "method": "squash"}),
    );
    let hand = case.entry(
        "merge",
        "open",
        "Merge o/p#4 yourself on GitHub.",
        json!({"repo": "o/p", "pr": 4, "head": "b".repeat(40), "hand": true,
               "cause": "told", "reason": "by hand"}),
    );
    case.entry("question", "answered", "Already answered?", json!({}));
    let range = case.range("proposed");
    case.range("active");
    Seeded {
        case,
        q1,
        q2,
        landing,
        hand,
        range,
    }
}

#[test]
fn the_list_numbers_what_waits_with_its_kind() {
    let s = seeded();
    let items = waiting(&s.case.status());
    let got: Vec<(usize, Kind, i64)> = items.iter().map(|w| (w.number, w.kind, w.id)).collect();
    assert_eq!(
        got,
        vec![
            (1, Kind::Question, s.q1),
            (2, Kind::Question, s.q2),
            (3, Kind::Landing, s.landing),
            (4, Kind::Hand, s.hand),
            (5, Kind::Range, s.range),
        ]
    );
    assert!(items[4].summary.contains("#7, #8"), "{:?}", items[4]);
    assert!(items[1].lines.contains("it is shorter"), "{:?}", items[1]);
}

#[test]
fn yes_no_and_a_note_are_the_existing_answer_lines() {
    let s = seeded();
    let status = s.case.status();
    let items = waiting(&status);
    let (acted, out) = walked(
        &status,
        &items[..3],
        &["y", "a short note", "n", "", "", "q"],
    );
    let q1 = s.q1.to_string();
    let q2 = s.q2.to_string();
    let want = [
        line(&["answer", &q1, "yes", "--note", "a short note"]),
        line(&["answer", &q2, "no"]),
    ];
    assert_eq!(acted.len(), 2, "{acted:?}\n{out}");
    for (got, want) in acted.into_iter().zip(want) {
        assert_eq!(request(got).unwrap(), request(want).unwrap());
    }
    // Left for later: the landing's keys were shown, then `q` ended the walk.
    assert!(out.contains("--- 3/3 ---"), "{out}");
    let (acted, out) = walked(&status, &items, &["", "q"]);
    assert!(acted.is_empty(), "{acted:?}");
    assert!(!out.contains("--- 3/5 ---"), "{out}");
    // End of input ends quietly, with no act.
    let (acted, _) = walked(&status, &items, &["y"]);
    assert!(acted.is_empty(), "{acted:?}");
}

#[test]
fn approvals_are_the_existing_lines_without_yes_and_a_hand_request_shows_its_link() {
    let s = seeded();
    let status = s.case.status();
    let items = waiting(&status);
    let (acted, out) = walked(&status, &items[2..], &["y", "y", "n", "", "y"]);
    let landing = s.landing.to_string();
    let range = s.range.to_string();
    let want = [
        line(&["merge", "approve", &landing]),
        line(&["range", "approve", &range]),
    ];
    assert_eq!(acted.len(), 2, "{acted:?}\n{out}");
    for (got, want) in acted.iter().zip(&want) {
        assert_eq!(format!("{got:?}"), format!("{want:?}"));
    }
    for got in &acted {
        match got {
            Verb::Merge { yes, .. } | Verb::Range { yes, .. } => assert!(!yes, "{got:?}"),
            other => panic!("not an approval: {other:?}"),
        }
    }
    assert!(out.contains("https://github.com/o/p/pull/4"), "{out}");
}

#[test]
fn the_binary_asks_the_ranges_own_question_and_sends_nothing_on_no() {
    let case = Case::new();
    let id = case.range("proposed");
    let o = case.makiba("y\nn\n", &["answer"], &[]);
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(
        stdout.contains(&format!("Approve range {id}? [y/N]")),
        "{}",
        text(&o)
    );
    assert!(case.requests().is_empty(), "{:?}", case.requests());
    let (status,): (String,) = case
        .conn()
        .query_row("SELECT status FROM ranges WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?,))
        })
        .unwrap();
    assert_eq!(status, "proposed");
}

#[test]
fn the_binary_refuses_outside_the_persons_own_shell() {
    let case = Case::new();
    case.entry("question", "open", "Take it?", json!({}));
    let missing = case.tmp.path().join("config/none.key");
    let empty = case.tmp.path().join("config/empty.key");
    std::fs::write(&empty, "").unwrap();
    let denied = ErrorKind::Denied.exit_code();
    for (why, env) in [
        (
            "no key file",
            vec![("MAKIBA_PERSON_KEY", missing.as_path())],
        ),
        ("an empty key", vec![("MAKIBA_PERSON_KEY", empty.as_path())]),
        (
            "the operator",
            vec![("MAKIBA_ACTOR", Path::new("operator"))],
        ),
    ] {
        let o = case.makiba("y\n\n", &["answer"], &env);
        assert_eq!(o.status.code(), Some(denied), "{why}: {}", text(&o));
        assert!(
            !String::from_utf8_lossy(&o.stdout).contains("Take it?"),
            "{why}: {}",
            text(&o)
        );
    }
    let o = case.makiba(
        "y\n\n",
        &["answer"],
        &[("MAKIBA_ACTOR", Path::new("nobody"))],
    );
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Usage.exit_code()),
        "{}",
        text(&o)
    );
    let elsewhere = case.tmp.path().join("unreadable");
    std::fs::create_dir_all(elsewhere.join("state.db")).unwrap();
    let o = case.makiba(
        "y\n\n",
        &["answer"],
        &[("MAKIBA_STATE_DIR", elsewhere.as_path())],
    );
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Unavailable.exit_code()),
        "{}",
        text(&o)
    );
    assert!(case.requests().is_empty(), "{:?}", case.requests());
}

#[test]
fn the_existing_answer_line_is_unchanged() {
    let case = Case::new();
    let id = case.entry("question", "open", "Take it?", json!({}));
    let o = case.makiba("", &["answer", &id.to_string(), "yes", "--note", "x"], &[]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let sent = case.requests();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["verb"], "answer");
    assert_eq!(
        sent[0]["args"],
        json!({"id": id, "answer": "yes", "note": "x", "typed": false})
    );
    assert_eq!(sent[0]["key"], json!(case.person));
    let (status, answer): (String, String) = case
        .conn()
        .query_row(
            "SELECT status, answer FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((status.as_str(), answer.as_str()), ("answered", "yes"));
    // One argument short is still a usage error, and sends nothing.
    let o = case.makiba("", &["answer", &id.to_string()], &[]);
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Usage.exit_code()),
        "{}",
        text(&o)
    );
    assert_eq!(case.requests().len(), 1);
}

#[test]
fn control_and_bidirectional_characters_are_escaped() {
    let case = Case::new();
    let hostile = "Take \u{1b}[2K this \u{9b}2J and \u{202e}that?";
    case.entry(
        "question",
        "open",
        hostile,
        json!({"recommend": "yes \u{1b}[31m", "why": "\u{202e}short"}),
    );
    let status = case.status();
    let items = waiting(&status);
    assert_eq!(items.len(), 1);
    let (_, out) = walked(&status, &items, &["", "q"]);
    for c in ['\u{1b}', '\u{9b}', '\u{202e}'] {
        assert!(!out.contains(c), "{c:?} printed: {out:?}");
    }
    for form in ["\\u{1b}", "\\u{9b}", "\\u{202e}"] {
        assert!(out.contains(form), "{form} missing: {out}");
    }
    assert_eq!(
        escape(&items[0].lines).lines().count(),
        items[0].lines.lines().count()
    );
    assert!(out.contains(&escape(&items[0].lines)), "{out}");
}
