//! Issue 1557: makibad saves a worker's lesson note and use record from its done report, and
//! closes a landed task, however it landed, when the worker declared nothing left open.
//!
//! Everything runs in this process on a state database of its own: the door, the PR watch, the
//! merge act and the delivery pass with a channel that records its pushes and a clock the test
//! moves. `gh` is a stand-in script. The PR watch and the merge act are awaited on what they
//! record; the time cap is only a watchdog.

mod common;

use makiba::agents::fake::Fake;
use makiba::base::stub::Stub;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::merge::{self, Merge};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WATCHDOG: Duration = Duration::from_secs(60);
const MINUTE: Duration = Duration::from_secs(60);
const HEAD: &str = "1111111111111111111111111111111111111111";
const MERGE: &str = "2222222222222222222222222222222222222222";
const SLUG: &str = "p1557";

const NOTE: &str =
    "## Facts\na fact\n## Judgment\na judgment\n## Grounds\na ground\n## Where it applies\nhere";
const LESSONS: &str = "Lessons: none matched";

const CLOSED: &str = "makibad closed the task: nothing is left open.";
const LEFT: &str = "): close the task.";
const NOT_SAVED: &str = "[makiba] could not save the note: save it with mcp__makiba__note.";

/// The merge act's read of an open pull request with no merge queue, its REST landing, the PR
/// watch's read of a merged one, and CI reads of one check still running.
const STAND_IN: &str = r#"#!/bin/sh
case "$*" in
  *timelineItems*)
    echo '{"data":{"repository":{"pullRequest":{"state":"MERGED","mergedAt":"2026-12-08T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}}}}' ;;
  "pr view"*)
    echo '{"state":"MERGED","mergedAt":"2026-12-08T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}' ;;
  "api graphql"*)
    echo '{"data":{"repository":{"pullRequest":{"id":"PR_1","state":"OPEN","headRefOid":"1111111111111111111111111111111111111111","isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"mergeCommit":null,"mergedAt":null}}}}' ;;
  "api --include -X PUT"*)
    printf 'HTTP/2.0 200 OK\n\n{"merged":true,"sha":"2222222222222222222222222222222222222222","message":"merged"}\n' ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in `gh`, the knowledge folder and the environment, once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
            std::env::set_var("MAKIBA_LANDING_RETRY_MS", "0");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// The raw notes of `task`: their file names and texts.
fn notes_of(task: &str) -> Vec<(String, String)> {
    let raw = init().join("knowledge").join("raw");
    let first = format!("Task: {task}\n");
    let mut found: Vec<(String, String)> = std::fs::read_dir(raw)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let e = e.unwrap();
            let text = std::fs::read_to_string(e.path()).ok()?;
            text.starts_with(&first)
                .then(|| (e.file_name().to_string_lossy().into_owned(), text))
        })
        .collect();
    found.sort();
    found
}

struct Recording(Arc<Mutex<Vec<(String, String)>>>);

impl Channel for Recording {
    fn reaches(&self, recipient: &str) -> bool {
        recipient == "secretary"
    }

    fn push(&self, recipient: &str, text: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((recipient.to_string(), text.to_string()));
        Ok(())
    }
}

struct Org {
    tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    watch: PrWatch,
    person: String,
    secretary: String,
}

/// One task of an organization, with its worker's key and its pull request number.
struct Task {
    name: &'static str,
    run: i64,
    key: String,
    pr: i64,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            tmp,
            w,
            door,
            watch: PrWatch::from_env(),
            person,
            secretary,
        }
    }

    fn repo(&self) -> String {
        format!("o/{SLUG}")
    }

    /// A code run in use with a launch whose work tree does not exist.
    fn task(&self, name: &'static str, pr: i64) -> Task {
        let run = self
            .w
            .upsert_run(&RunUpsert {
                task_id: name,
                project_slug: SLUG,
                title: Some(name),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', '', ?3, 'verified')",
                rusqlite::params![
                    run,
                    format!("s-{name}"),
                    self.workplace(name).to_str().unwrap()
                ],
            )
            .unwrap();
        let key = issue_key(&self.w, Role::Worker, &format!("w-{name}"), Some(run), None).unwrap();
        Task { name, run, key, pr }
    }

    fn workplace(&self, task: &str) -> PathBuf {
        self.tmp.path().join("work").join(task)
    }

    fn report(&self, t: &Task, state: &str, text: &str, more: Value) -> Response {
        let mut args = json!({"task": t.name, "state": state, "text": text});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.door.handle(Some(&t.key), "report", args, None, true)
    }

    /// A done report that declares nothing left open.
    fn declare(&self, t: &Task) {
        self.report(
            t,
            "done",
            "finished",
            json!({"nothing_open": true, "lessons": LESSONS}),
        )
        .unwrap();
    }

    fn event(&self, t: &Task, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(t.name),
                ..Default::default()
            })
            .unwrap()
    }

    fn register(&self, t: &Task) {
        prwatch::register(&self.w, "pr_opened", t.name, &self.repo(), t.pr, HEAD).unwrap();
    }

    fn attempted(&self, t: &Task) -> i64 {
        self.event(
            t,
            "merge_attempted",
            json!({"repo": self.repo(), "pr": t.pr, "head": HEAD, "method": "squash",
                   "task_id": t.name, "boot": merge::boot()}),
        )
    }

    /// makibad's merge, as the act records it.
    fn merged_by_makibad(&self, t: &Task) {
        let attempt = self.attempted(t);
        self.event(
            t,
            "merge_done",
            json!({"attempt": attempt, "merge_commit": MERGE}),
        );
    }

    /// Run the PR watch until the landing of `t` is recorded.
    fn land(&mut self, t: &Task) {
        let until = Instant::now() + WATCHDOG;
        while self.count_events(t, "pr_merged") == 0 {
            self.watch.pass(&self.w).unwrap();
            assert!(Instant::now() < until, "no landing of {}", t.name);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn count_events(&self, t: &Task, kind: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE run_id = ?1 AND kind = ?2",
                rusqlite::params![t.run, kind],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn status(&self, t: &Task) -> String {
        self.w
            .conn()
            .query_row("SELECT status FROM runs WHERE id = ?1", [t.run], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The one notice to the secretary about `t` that begins with `start`: its body and whether it
    /// is held.
    fn notice(&self, t: &Task, start: &str) -> (String, bool) {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT m.body, COALESCE(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.run_id = ?1 AND m.recipient = 'secretary' AND m.kind = 'notice'
                   AND instr(m.body, ?2) = 1",
            )
            .unwrap();
        let mut found: Vec<(String, bool)> = q
            .query_map(rusqlite::params![t.run, start], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(found.len(), 1, "{start}: {found:?}");
        found.remove(0)
    }

    fn landing_notice(&self, t: &Task) -> (String, bool) {
        self.notice(t, &format!("Pull request {}#{} of task", self.repo(), t.pr))
    }

    fn assert_closed(&self, t: &Task) {
        assert_eq!(self.status(t), "completed", "{}", t.name);
        let by: String = self
            .w
            .conn()
            .query_row(
                "SELECT actor FROM events WHERE run_id = ?1 AND kind = 'run_closed'",
                [t.run],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(by, "makibad", "{}", t.name);
        let command: (String, String) = self
            .w
            .conn()
            .query_row(
                "SELECT actor, status FROM commands
                 WHERE verb = 'close' AND json_extract(args_json, '$.task_id') = ?1",
                [t.name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(command, ("makibad".to_string(), "accepted".to_string()));
        let (body, held) = self.landing_notice(t);
        assert!(body.contains(CLOSED) && !body.contains(LEFT), "{body}");
        assert!(held, "{body}");
    }

    fn assert_left(&self, t: &Task) {
        assert_eq!(self.status(t), "review", "{}", t.name);
        assert_eq!(self.count_events(t, "run_closed"), 0, "{}", t.name);
        let (body, held) = self.landing_notice(t);
        assert!(body.contains(LEFT) && !body.contains(CLOSED), "{body}");
        assert!(!held, "{body}");
    }

    fn report_body(&self, t: &Task) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT body FROM messages WHERE run_id = ?1 AND kind LIKE 'report_%'
                 ORDER BY id DESC LIMIT 1",
                [t.run],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn reports(&self, t: &Task) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE run_id = ?1 AND kind LIKE 'report_%'",
                [t.run],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn pending(&self, t: &Task, kind: &str, status: &str, context: Value) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES (?1, ?2, 'q?', ?3, ?4)",
                rusqlite::params![t.run, kind, context.to_string(), status],
            )
            .unwrap();
    }

    fn fail_inserts(&self, name: &str, table: &str, when: &str) {
        self.w
            .conn()
            .execute_batch(&format!(
                "CREATE TRIGGER {name} BEFORE INSERT ON {table} WHEN {when}
                 BEGIN SELECT RAISE(ABORT, 'the test fails this insert'); END"
            ))
            .unwrap();
    }
}

fn full() -> Value {
    json!({"note": NOTE, "note_topic": "a-lesson", "lessons": LESSONS, "nothing_open": true})
}

#[test]
fn a_done_report_saves_the_note_and_the_use_record_and_names_them() {
    let org = Org::new();
    let t = org.task("save", 1);
    org.report(&t, "done", "finished", full()).unwrap();
    let notes = notes_of("save");
    assert_eq!(notes.len(), 2, "{notes:?}");
    let note = notes.iter().find(|(f, _)| f.contains("a-lesson")).unwrap();
    assert!(note.1.contains(NOTE), "{}", note.1);
    let used = notes
        .iter()
        .find(|(f, _)| f.contains("lesson-use"))
        .unwrap();
    assert!(
        used.1.contains(&format!("## Facts\n{LESSONS}\n"))
            && used.1.contains("a use record (Issue 330)"),
        "{}",
        used.1
    );
    let body = org.report_body(&t);
    assert!(body.contains(NOTE) && body.contains(LESSONS), "{body}");
    for (file, _) in &notes {
        assert!(
            body.contains(&format!("[makiba] saved raw/{file}")),
            "{body}"
        );
    }
    assert_eq!(org.count_events(&t, "raw_note_saved"), 2);
}

#[test]
fn a_refused_report_saves_nothing() {
    let org = Org::new();
    let t = org.task("refused", 1);
    let refused = [
        ("done", "x", json!({"note": NOTE})),
        (
            "done",
            "x",
            json!({"note_topic": "a-lesson", "lessons": LESSONS}),
        ),
        (
            "done",
            "x",
            json!({"note": "## Facts\n", "note_topic": "a-lesson", "lessons": LESSONS}),
        ),
        (
            "done",
            "x",
            json!({"note": NOTE, "note_topic": "Not Kebab"}),
        ),
        ("done", "x", json!({"lessons": "none matched"})),
        ("done", "x", json!({"lessons": "Lessons: a\nmore"})),
        ("blocked", "x", json!({"nothing_open": true})),
        ("start", "x", json!({"lessons": LESSONS})),
        // Declared with the note or the line left in the text only.
        ("done", NOTE, json!({"nothing_open": true})),
        (
            "done",
            "done\nLessons: none matched",
            json!({"nothing_open": true}),
        ),
    ];
    for (state, text, more) in refused {
        let e = org.report(&t, state, text, more.clone()).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Usage, "{state} {more}: {e:?}");
    }
    assert!(notes_of("refused").is_empty());
    assert_eq!(org.reports(&t), 0);
}

#[test]
fn a_failed_save_keeps_the_report_and_leaves_the_task_to_the_secretary() {
    let mut org = Org::new();
    let t = org.task("nosave", 1);
    org.fail_inserts("no_note", "events", "new.kind = 'raw_note_saved'");
    org.report(&t, "done", "finished", full()).unwrap();
    let body = org.report_body(&t);
    assert!(body.contains(NOT_SAVED), "{body}");
    assert!(notes_of("nosave").is_empty());
    org.register(&t);
    org.merged_by_makibad(&t);
    org.land(&t);
    org.assert_left(&t);
}

#[test]
fn a_report_that_cannot_be_recorded_leaves_no_file() {
    let org = Org::new();
    let t = org.task("unrecorded", 1);
    org.fail_inserts("no_command", "commands", "new.verb = 'report'");
    org.report(&t, "done", "finished", full()).unwrap_err();
    assert!(notes_of("unrecorded").is_empty());
    assert_eq!(org.reports(&t), 0);
}

#[test]
fn a_landed_task_is_closed_however_it_landed_and_whatever_was_resolved() {
    let mut org = Org::new();
    for (name, pr, by_makibad) in [("gate", 1, true), ("hand", 2, false)] {
        let t = org.task(name, pr);
        // Resolved before the declaration: a question, a review major and a failed check.
        let added = org
            .door
            .handle(
                Some(&org.secretary),
                "pending",
                json!({"action": "add", "task": name, "question": "Approve the design?",
                       "stop_kind": "design"}),
                None,
                true,
            )
            .unwrap();
        org.door
            .handle(
                Some(&org.person),
                "answer",
                json!({"id": added["id"], "answer": "yes"}),
                None,
                false,
            )
            .unwrap();
        org.report(&t, "blocked", "a question", json!({})).unwrap();
        org.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json)
                 VALUES (?1, 'review', '{}', 'done', ?2)",
                rusqlite::params![
                    format!("w-{name}"),
                    json!({"result": {"kind": "diff", "verdict": "passed",
                                      "findings": {"blocker": 0, "major": 1, "minor": 0}}})
                    .to_string()
                ],
            )
            .unwrap();
        org.register(&t);
        org.event(
            &t,
            "ci_completed",
            json!({"repo": org.repo(), "pr": pr, "head_oid": HEAD, "status": "failed"}),
        );
        org.declare(&t);
        // A request to merge by hand, which the landing itself closes.
        org.pending(
            &t,
            "merge",
            "escalated",
            json!({"hand": 1, "repo": org.repo(), "pr": pr, "head": HEAD}),
        );
        if by_makibad {
            org.merged_by_makibad(&t);
        }
        org.land(&t);
        org.assert_closed(&t);
    }
}

#[test]
fn what_is_left_open_keeps_the_task_for_the_secretary() {
    let mut org = Org::new();
    let names = [
        "undeclared",
        "later-done",
        "later-blocked",
        "question",
        "stop",
        "unsaved",
    ];
    for (pr, name) in (1..).zip(names) {
        let t = org.task(name, pr);
        org.register(&t);
        if name == "undeclared" {
            org.report(&t, "done", "finished", json!({"lessons": LESSONS}))
                .unwrap();
        } else {
            org.declare(&t);
        }
        match name {
            "later-done" => {
                org.report(&t, "done", "one follow-up", json!({"lessons": LESSONS}))
                    .unwrap();
            }
            "later-blocked" => {
                // A blocked report does not move the run out of review.
                org.report(&t, "blocked", "a question", json!({})).unwrap();
            }
            "question" => org.pending(&t, "question", "open", json!({})),
            "stop" => org.pending(&t, "question", "escalated", json!({"by": "makibad"})),
            // A work tree makibad cannot read as saved.
            "unsaved" => std::fs::create_dir_all(org.workplace(name)).unwrap(),
            _ => {}
        }
        org.merged_by_makibad(&t);
        org.land(&t);
        org.assert_left(&t);
    }
}

#[test]
fn a_closed_task_wakes_nobody_at_its_landing() {
    let mut org = Org::new();
    let t = org.task("quiet", 1);
    let left = org.task("loud", 2);
    org.register(&t);
    org.register(&left);
    org.declare(&t);
    org.declare(&left);
    std::fs::create_dir_all(org.workplace("loud")).unwrap();

    let pushes: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let delivery = |ahead: Duration, pushes: &Arc<Mutex<Vec<(String, String)>>>| {
        Delivery::new(Box::new(Recording(Arc::clone(pushes))))
            .with_clock(Box::new(move || SystemTime::now() + ahead))
            .with_pass_budget(Duration::MAX)
            .with_agent(Box::new(Fake::new(
                Path::new("agent"),
                Path::new("record"),
                &[],
            )))
    };
    let mut now = delivery(Duration::ZERO, &pushes);
    now.pass(&org.w).unwrap();
    let mut seen = pushes.lock().unwrap().len();
    let mut pushed = |d: &mut Delivery, w: &StateWriter| -> String {
        d.pass(w).unwrap();
        let all = pushes.lock().unwrap();
        let new = all[seen..]
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        seen = all.len();
        new
    };

    // The closed task: the merge act's notice and the landing's, neither pushed.
    org.attempted(&t);
    let mut act = Merge::new();
    let until = Instant::now() + WATCHDOG;
    while org.count_events(&t, "merge_done") == 0 {
        act.pass(&org.w).unwrap();
        assert!(Instant::now() < until, "no merge outcome");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(org.notice(&t, "makibad merged").1);
    org.land(&t);
    org.land(&left);
    org.assert_closed(&t);
    org.assert_left(&left);

    // The other task's notice goes at once, and carries the held ones with it.
    let text = pushed(&mut now, &org.w);
    assert!(
        text.contains("of task loud") && text.contains(LEFT),
        "{text}"
    );
    assert!(text.contains(CLOSED), "{text}");

    // Alone, the closed task's notices wait for the held age.
    let alone = org.task("alone", 3);
    org.register(&alone);
    org.declare(&alone);
    pushed(&mut now, &org.w);
    org.attempted(&alone);
    let until = Instant::now() + WATCHDOG;
    while org.count_events(&alone, "merge_done") == 0 {
        act.pass(&org.w).unwrap();
        assert!(Instant::now() < until, "no merge outcome");
        std::thread::sleep(Duration::from_millis(10));
    }
    org.land(&alone);
    org.assert_closed(&alone);
    assert_eq!(pushed(&mut now, &org.w), "");
    let late = pushed(&mut delivery(31 * MINUTE, &pushes), &org.w);
    assert!(
        late.contains("makibad merged") && late.contains("of task alone"),
        "{late}"
    );
}
