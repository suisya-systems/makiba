//! Issue 840: `makiba range resume <id>` shows what it will replace before the person's key acts,
//! as `range approve` shows its "On approval" line (goal G2: the flow of work does not wait for
//! the person's turn).
//!
//! The real `makiba` binary runs against a `Door` served in this process on the test transport
//! (`MAKIBA_TEST_TRANSPORT=tcp`, as tests/operator_actor.rs does). Project `p` holds paused ranges
//! C1, C2 and B (the one resumed) and active range A, made in that order, so A has the highest id;
//! project `q` holds paused range D.
//!
//! 1. Answered `n`: the range, "On resume:" naming A, C1 and C2 in that order (active first, then
//!    by id, as the door replaces them) and not D, and the question are printed; the answer is
//!    `conflict` "not resumed", and nothing reached the door.
//! 2. Answered `y`: the same preview, then the resume acts: A, C1 and C2 end as replaced, B is
//!    active and D stays paused.
//! 3. `--yes`: the preview is printed, no question is asked, and the resume acts.
//! 4. A project with only the range resumed: "no other range of the project changes".
//! 5. `MAKIBA_ACTOR=operator`: no preview; the door refuses the resume as `denied`, as before.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const TAIL: &str = "ends as replaced; its running tasks go on to their own end";

/// One `state.db` with the ranges of the module doc, the door served on the test transport, and
/// the person's and the operator's keys.
struct Case {
    _door: Arc<Door>,
    tmp: tempfile::TempDir,
    db: PathBuf,
    door_path: PathBuf,
    person_key: PathBuf,
    operator_key: PathBuf,
    a: i64,
    b: i64,
    c1: i64,
    c2: i64,
    d: i64,
    /// The one paused range of project `r`, alone in its project.
    lone: i64,
}

fn range(w: &StateWriter, slug: &str, status: &str) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status, approval_mode, approved_by, approved_at)
             VALUES ((SELECT id FROM projects WHERE slug = ?1), '[5]', 1, 1, 'Do it.',
                     'secretary', ?2, 'human', 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![slug, status],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

impl Case {
    fn new() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for slug in ["p", "q", "r"] {
            w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
                .unwrap();
        }
        let c1 = range(&w, "p", "paused");
        let c2 = range(&w, "p", "paused");
        let b = range(&w, "p", "paused");
        let a = range(&w, "p", "active");
        let d = range(&w, "q", "paused");
        let lone = range(&w, "r", "paused");
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let keys = tmp.path().join("config");
        std::fs::create_dir_all(&keys).unwrap();
        let person_key = keys.join("person.key");
        std::fs::write(&person_key, format!("{person}\n")).unwrap();
        let operator_key = keys.join("operator.key");
        std::fs::write(&operator_key, format!("{operator}\n")).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let door_path = serve(tmp.path(), door.clone());
        Case {
            _door: door,
            tmp,
            db,
            door_path,
            person_key,
            operator_key,
            a,
            b,
            c1,
            c2,
            d,
            lone,
        }
    }

    /// The `makiba` binary in the person's shell, with `input` on its stdin (none: null);
    /// `operator`: with `MAKIBA_ACTOR=operator`.
    fn makiba(&self, operator: bool, input: Option<&str>, args: &[&str]) -> Output {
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
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if operator {
            c.env("MAKIBA_ACTOR", "operator");
        }
        c.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = c.spawn().unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn status(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The "On resume:" line expected when B is resumed.
    fn on_resume_b(&self) -> String {
        format!(
            "On resume: range {} (active) {TAIL}; range {} (paused) {TAIL}; range {} (paused) {TAIL}\n",
            self.a, self.c1, self.c2
        )
    }
}

/// The door served on the test transport, as tests/operator_actor.rs serves it.
fn serve(dir: &Path, door: Arc<Door>) -> PathBuf {
    let path = dir.join("door.sock");
    let listener = makiba::transport::listen(&path).unwrap();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                return;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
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

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn paused() -> (String, Option<String>) {
    ("paused".to_string(), None)
}

fn replaced() -> (String, Option<String>) {
    ("ended".to_string(), Some("replaced".to_string()))
}

/// 1. Answered `n`: the preview is printed and nothing reaches the door.
#[test]
fn a_resume_answered_no_shows_what_it_replaces_and_sends_nothing() {
    let c = Case::new();
    let o = c.makiba(false, Some("n\n"), &["range", "resume", &c.b.to_string()]);
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Conflict.exit_code()),
        "{}",
        text(&o)
    );
    let out = stdout(&o);
    assert!(
        out.starts_with(&format!("Range {} of p (paused)\n{}", c.b, c.on_resume_b())),
        "{}",
        text(&o)
    );
    assert!(
        out.contains(&format!("Resume range {}? [y/N] ", c.b)),
        "{}",
        text(&o)
    );
    assert!(
        !out.contains(&format!("range {} ", c.d)),
        "another project's range is named: {}",
        text(&o)
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("not resumed"),
        "{}",
        text(&o)
    );
    assert_eq!(c.status(c.a), ("active".to_string(), None));
    for id in [c.b, c.c1, c.c2, c.d] {
        assert_eq!(c.status(id), paused(), "range {id}");
    }
    assert_eq!(
        c.count("SELECT count(*) FROM events WHERE kind = 'range_resumed'"),
        0
    );
    assert_eq!(
        c.count("SELECT count(*) FROM commands WHERE verb = 'range'"),
        0,
        "the request reached the door"
    );
}

/// 2. Answered `y`: the preview is printed, then the resume replaces what it named.
#[test]
fn a_resume_answered_yes_replaces_what_it_showed() {
    let c = Case::new();
    let o = c.makiba(false, Some("y\n"), &["range", "resume", &c.b.to_string()]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let out = stdout(&o);
    assert!(
        out.starts_with(&format!(
            "Range {} of p (paused)\n{}Resume range {}? [y/N] ",
            c.b,
            c.on_resume_b(),
            c.b
        )),
        "{}",
        text(&o)
    );
    assert_eq!(c.status(c.b), ("active".to_string(), None));
    for id in [c.a, c.c1, c.c2] {
        assert_eq!(c.status(id), replaced(), "range {id}");
    }
    assert_eq!(c.status(c.d), paused());
}

/// 3. `--yes`: the preview is printed and no question is asked.
#[test]
fn a_resume_with_yes_prints_the_preview_and_does_not_ask() {
    let c = Case::new();
    let o = c.makiba(false, None, &["range", "resume", &c.b.to_string(), "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let out = stdout(&o);
    assert!(
        out.starts_with(&format!("Range {} of p (paused)\n{}", c.b, c.on_resume_b())),
        "{}",
        text(&o)
    );
    assert!(!out.contains("[y/N]"), "{}", text(&o));
    assert_eq!(c.status(c.b), ("active".to_string(), None));
    assert_eq!(c.status(c.a), replaced());
}

/// 4. The only live range of its project: nothing else changes.
#[test]
fn a_resume_alone_in_its_project_says_nothing_else_changes() {
    let c = Case::new();
    let o = c.makiba(
        false,
        Some("y\n"),
        &["range", "resume", &c.lone.to_string()],
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert!(
        stdout(&o).starts_with(&format!(
            "Range {} of r (paused)\nOn resume: no other range of the project changes\n",
            c.lone
        )),
        "{}",
        text(&o)
    );
    assert_eq!(c.status(c.lone), ("active".to_string(), None));
    assert_eq!(c.status(c.a), ("active".to_string(), None));
}

/// 5. The operator's resume: no preview, refused by the door as before.
#[test]
fn the_operators_resume_is_denied_without_a_preview() {
    let c = Case::new();
    let o = c.makiba(true, Some("y\n"), &["range", "resume", &c.b.to_string()]);
    assert_eq!(
        o.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{}",
        text(&o)
    );
    assert!(!stdout(&o).contains("On resume"), "{}", text(&o));
    assert_eq!(c.status(c.b), paused());
    assert_eq!(c.status(c.a), ("active".to_string(), None));
}
