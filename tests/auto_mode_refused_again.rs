//! Issue 1500: a step auto mode refused again after the person's yes. The person is asked whether
//! to end the task and build it again as a new one, and that yes never reaches the worker.
//!
//! No daemon, as in tests/auto_mode_refused.rs: the real `makiba hook auto-refused`, a `Door` in
//! this process, and the pass and the parking called by the test. Nothing reads GitHub, and no
//! assertion waits on time: an answer's time is set where it matters.

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State};
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::park::Park;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role, TAG_ORG, TAG_SPAWN, TAG_TASK_ID};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const TASK: &str = "r1-5";
const STEP: &str = "git commit -q -F .makiba-keep/msg.txt";
/// A time before every refusal of these tests.
const BEFORE: &str = "2020-01-01T00:00:00.000Z";
/// What the question that offers another try asks.
const TRY: &str = "Should the worker try the same step once more?";
const REASON: &str = "[Destructive or Unwanted Actions]";

/// The folders a dispatch may write, this test's own, set once for every test of the process.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (var, d) in [
        ("MAKIBA_REPOS_DIR", "repos"),
        ("MAKIBA_WORKERS_DIR", "workers"),
        ("MAKIBA_DOCS_DIR", "docs"),
        ("MAKIBA_KNOWLEDGE_DIR", "knowledge"),
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
        // SAFETY: every test of this file waits for this before it does anything else.
        unsafe { std::env::set_var(var, root.join(d)) };
    }
    unsafe {
        std::env::set_var("MAKIBA_GH", root.join("no-gh"));
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
    }
    tmp
});

/// One organization: an active range of one slot, whose run `TASK` holds it, with Issue 6 left.
struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    worktree: PathBuf,
    w: StateWriter,
    door: Door,
    worker: String,
    secretary: String,
    person: String,
    operator: String,
    pass: AutoRefused,
}

fn git(args: &[&str]) {
    let out = Command::new("git").args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A run's repository: its git folder is named after the task, its hooks are makibad's.
fn repository(state: &Path, task: &str, worktree: &Path) {
    let (dir, wt) = (state.join("git").join(task), worktree.to_str().unwrap());
    git(&[
        "init",
        "-q",
        "--separate-git-dir",
        dir.to_str().unwrap(),
        wt,
    ]);
    let hooks = state.join("git-hooks");
    git(&[
        "-C",
        wt,
        "config",
        "core.hooksPath",
        hooks.to_str().unwrap(),
    ]);
}

/// `makiba hook auto-refused` on `stdin`.
fn hook(stdin: &[u8]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "auto-refused"])
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(stdin).unwrap();
    c.wait_with_output().unwrap()
}

impl Org {
    fn new() -> Org {
        LazyLock::force(&PLACES);
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let state = root.join("state");
        let worktree = root.join("worktree");
        std::fs::create_dir_all(state.join("git")).unwrap();
        repository(&state, TASK, &worktree);

        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approved_by, approved_at)
                 VALUES (?1, '[5,6]', 1, 2, 'Brief head.', 'secretary', 'active', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [project],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        assert_eq!(range, 1);
        let event = |kind: &str, payload: Value| {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap()
        };
        let approved = event("range_approved", json!({"range_id": range}));
        let read = event(
            "range_read",
            json!({"range_id": range, "complete": true, "activation": approved}),
        );
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted) VALUES (?1, ?2, 0, 6, 't', '', 1)",
                params![range, read],
            )
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1 WHERE task_id = ?1", [TASK])
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                         conversation_id, kind)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's1', 'fake', 'b', '/w',
                         'verified', 'c1', 'code')",
                [TASK],
            )
            .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [TASK], |r| {
                r.get(0)
            })
            .unwrap();
        let key = |role, id: &str, run| issue_key(&w, role, id, run, None).unwrap();
        let worker = key(Role::Worker, &format!("w-{TASK}"), Some(run));
        let secretary = key(Role::Secretary, "secretary", None);
        let person = key(Role::Person, "person", None);
        let operator = key(Role::Person, "operator", None);
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let pass = AutoRefused::new(&state);
        Org {
            _tmp: tmp,
            state,
            worktree,
            w,
            door,
            worker,
            secretary,
            person,
            operator,
            pass,
        }
    }

    /// The refusal of `command`, as Claude Code 2.1.337 gives it to a `PermissionDenied` hook.
    fn refused(&self, id: &str, command: &str) {
        self.refused_in(&self.worktree, id, command);
    }

    fn refused_in(&self, worktree: &Path, id: &str, command: &str) {
        let payload = json!({
            "session_id": "c1", "transcript_path": "/t.jsonl", "cwd": worktree,
            "permission_mode": "auto", "hook_event_name": "PermissionDenied",
            "tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id,
            "reason": REASON,
        });
        let out = hook(payload.to_string().as_bytes());
        // Nothing on its output: the event's `retry` is never sent.
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Result<Value, ErrorKind> {
        self.door
            .handle(Some(key), verb, args, None, true)
            .map_err(|e| e.kind)
    }

    fn blocked(&self, text: &str) {
        let args = json!({"state": "blocked", "task": TASK, "text": text});
        self.ask(&self.worker, "report", args).unwrap();
    }

    fn pass(&mut self) {
        self.pass.pass(&self.w).unwrap();
    }

    fn answer(&self, key: &str, id: i64, answer: &str) -> Result<Value, ErrorKind> {
        self.ask(key, "answer", json!({"id": id, "answer": answer}))
    }

    /// The pending entries, oldest first: id, status, question, context.
    fn entries(&self) -> Vec<(i64, String, String, Value)> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT id, status, question, context_json FROM pending ORDER BY id")
            .unwrap();
        q.query_map([], |r| {
            let context: String = r.get(3)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                serde_json::from_str(&context).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn text(&self, sql: &str) -> String {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn status(&self) -> String {
        self.text("SELECT status FROM runs WHERE task_id = 'r1-5'")
    }

    /// What reached the worker, of any kind.
    fn told(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare("SELECT body FROM messages WHERE recipient = 'w-r1-5' ORDER BY id")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The run's terminal seen idle, then one parking pass.
    fn park(&self) {
        self.w
            .conn()
            .execute(
                "INSERT INTO events (kind, run_id, occurred_at, payload_json)
                 VALUES ('terminal_status', (SELECT id FROM runs WHERE task_id = ?1),
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-60 seconds'),
                         json_object('spawn_id', 's1', 'state', 'idle'))",
                [TASK],
            )
            .unwrap();
        let stub = Stub::new();
        let t = stub
            .launch(&LaunchSpec {
                argv: vec![],
                cwd: "/".into(),
                name: "w".into(),
                tags: BTreeMap::from([
                    (TAG_SPAWN.to_string(), "s1".to_string()),
                    (TAG_ORG.to_string(), "/org".to_string()),
                    (TAG_TASK_ID.to_string(), TASK.to_string()),
                ]),
                env: BTreeMap::new(),
                unset: vec![],
            })
            .unwrap();
        stub.set_state(&t, State::Idle);
        Park::new("/org", Duration::ZERO)
            .pass(&self.w, &stub)
            .unwrap();
    }

    /// What reached the secretary as an answer.
    fn secretary_told(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'message'
                   AND body LIKE 'Answer to pending entry %' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The worker reports the refusal of `step`, and makibad's pass reads it: the newest entry.
    fn reported(&mut self, step: &str) -> (i64, String, String, Value) {
        self.blocked(&format!("Auto mode refused: `{step}`"));
        self.pass();
        self.entries().pop().unwrap()
    }

    /// A refusal of `step`, reported, and the person's yes, dated `at`.
    fn tried(step: &str, at: &str) -> Org {
        let mut org = Org::new();
        org.refused("toolu_1", step);
        let (id, _, question, _) = org.reported(step);
        assert!(question.contains(TRY), "{question}");
        org.yes(id, at);
        assert_eq!(org.told().len(), 1, "the yes sends the worker back");
        org
    }

    /// The person's yes to entry `id`, dated `at`, delivered to whom it went.
    fn yes(&self, id: i64, at: &str) {
        self.answer(&self.person, id, "yes").unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE pending SET answered_at = ?2 WHERE id = ?1",
                params![id, at],
            )
            .unwrap();
        // A run parks only once what was sent to it was delivered.
        self.w
            .conn()
            .execute(
                "UPDATE event_deliveries SET status = 'delivered', delivered_at = ?2
                 WHERE recipient = 'w-' || ?1",
                params![TASK, BEFORE],
            )
            .unwrap();
    }

    /// `STEP` refused, tried on the person's yes and refused again: the entry's id.
    fn again() -> (Org, i64) {
        let mut org = Org::tried(STEP, BEFORE);
        org.refused("toolu_2", STEP);
        let (id, ..) = org.reported(STEP);
        assert_eq!(org.entries().len(), 2);
        (org, id)
    }

    /// The newest entry offers another try, and its yes goes to the worker.
    fn offers_a_try(&self, entry: &(i64, String, String, Value)) {
        let (id, status, question, _) = entry;
        assert_eq!(status, "escalated");
        assert!(question.ends_with(TRY), "{question}");
        let told = self.told().len();
        self.yes(*id, BEFORE);
        assert_eq!(self.told().len(), told + 1, "{:?}", self.told());
        assert!(self.secretary_told().is_empty());
    }
}

#[test]
fn a_step_refused_again_after_a_yes_asks_to_end_the_task() {
    for approved in [false, true] {
        let mut org = Org::tried(STEP, BEFORE);
        if approved {
            org.w
                .conn()
                .execute(
                    "INSERT INTO pending (run_id, kind, question, context_json, status, answer)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'Design?',
                             '{\"kind\": \"design\"}', 'answered', 'yes')",
                    [TASK],
                )
                .unwrap();
        }
        org.refused("toolu_2", STEP);
        let (_, status, question, c) = org.reported(STEP);
        let (end, what) = if approved {
            ("build the approved design again", "the approved design")
        } else {
            ("start its work again", "the same work")
        };
        assert_eq!(status, "escalated");
        assert_eq!(
            question,
            format!(
                "Auto mode refused a step of task r1-5 again after your yes: Bash: {STEP}. End this task and {end} as a new task?"
            )
        );
        for (field, want) in [
            (
                "if_yes",
                json!(format!(
                    "The secretary starts a new task for {what} and closes this one; its kept work is removed. No permission changes: auto mode judges the new task afresh and may refuse it too. It is not started a third time by itself."
                )),
            ),
            ("if_no", json!("The task stays held with its work kept.")),
            (
                "background",
                json!(format!(
                    "Claude Code's auto mode refused it with the reason {REASON}; makiba does not know more. The work is kept as it is and the rest of the range goes on."
                )),
            ),
            ("recommend_answer", json!("none")),
            ("owner", json!(true)),
            ("stop_line", json!("auto_mode")),
        ] {
            assert_eq!(c[field], want, "{field}");
        }
        assert_eq!(org.told().len(), 1, "the worker is told nothing more");
    }
}

#[test]
fn its_yes_goes_to_the_secretary_who_starts_one_new_task_and_ends_this_one() {
    let (mut org, id) = Org::again();
    org.park();
    assert_eq!(org.status(), "parked");
    org.answer(&org.person, id, "yes").unwrap();
    assert_eq!(org.told().len(), 1, "{:?}", org.told());
    let told = org.secretary_told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("as a new task?")
            && told[0].starts_with(&format!(
                "Answer to pending entry {id} (quoted below): yes\n"
            )),
        "{told:?}"
    );
    // Held until it is closed.
    org.park();
    assert_eq!(org.status(), "parked");
    assert_eq!(org.told().len(), 1, "{:?}", org.told());

    let dispatch = json!({"kind": "code", "project": "p", "task_id": "again-5", "title": "T",
        "brief": "The approved design.", "issue": 5});
    org.ask(&org.secretary, "dispatch", dispatch).unwrap();
    // The person's own yes to the abandon, which the close names (Issue 2045).
    let abandon = json!({"action": "add", "task": TASK,
        "question": format!("Abandon {TASK} and close it as abandoned"), "why": "refused again"});
    let abandon = org.ask(&org.secretary, "pending", abandon).unwrap()["id"]
        .as_i64()
        .unwrap();
    org.answer(&org.person, abandon, "yes").unwrap();
    let close = json!({"task_id": TASK, "abandon": true, "reason": "refused again",
        "pending": abandon});
    org.ask(&org.secretary, "close", close).unwrap();
    assert_eq!(org.status(), "abandoned");
    assert_eq!(
        org.text("SELECT status FROM runs WHERE task_id = 'again-5'"),
        "queued"
    );

    // The new task, of no range, refused too: the secretary hears of it, and no task is offered.
    org.w
        .conn()
        .execute(
            "UPDATE runs SET status = 'in_use' WHERE task_id = 'again-5'",
            [],
        )
        .unwrap();
    let run: i64 = org.count("SELECT id FROM runs WHERE task_id = 'again-5'");
    let worker = issue_key(&org.w, Role::Worker, "w-again-5", Some(run), None).unwrap();
    let worktree = org.worktree.with_file_name("again");
    repository(&org.state, "again-5", &worktree);
    let (entries, runs) = (org.entries().len(), org.count("SELECT count(*) FROM runs"));
    org.refused_in(&worktree, "toolu_3", STEP);
    let text = format!("Auto mode refused: {STEP}");
    let report = json!({"state": "blocked", "task": "again-5", "text": text});
    org.ask(&worker, "report", report).unwrap();
    org.pass();
    assert_eq!(org.entries().len(), entries);
    assert_eq!(org.count("SELECT count(*) FROM runs"), runs);
    assert_eq!(
        org.count(
            "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
               AND body LIKE 'Auto mode refused a step of task again-5 %'"
        ),
        1
    );
}

#[test]
fn a_run_not_parked_yet_is_held_after_its_yes() {
    let (org, id) = Org::again();
    org.answer(&org.person, id, "yes").unwrap();
    assert_eq!(org.told().len(), 1, "{:?}", org.told());
    for _ in 0..2 {
        org.park();
        assert_eq!(org.status(), "parked");
    }
}

#[test]
fn a_no_holds_it_and_a_later_yes_goes_to_the_secretary() {
    let (org, id) = Org::again();
    org.park();
    org.answer(&org.person, id, "no").unwrap();
    assert_eq!(org.status(), "parked");
    org.answer(&org.person, id, "yes").unwrap();
    assert_eq!(org.status(), "parked");
    assert_eq!(org.told().len(), 1, "{:?}", org.told());
    let told = org.secretary_told();
    assert!(
        told.len() == 2
            && told[0].starts_with(&format!(
                "Answer to pending entry {id} (quoted below): no\n"
            ))
            && told[1].starts_with(&format!(
                "Answer to pending entry {id} (quoted below): yes\n"
            )),
        "{told:?}"
    );
    assert_eq!(org.answer(&org.person, id, "yes"), Err(ErrorKind::Conflict));
}

#[test]
fn only_the_person_answers_it_and_never_typed() {
    let (org, id) = Org::again();
    for (who, key) in [("secretary", &org.secretary), ("operator", &org.operator)] {
        assert_eq!(
            org.answer(key, id, "yes"),
            Err(ErrorKind::Denied),
            "{who} answers"
        );
        assert_eq!(
            org.ask(key, "pending", json!({"action": "withdraw", "id": id})),
            Err(ErrorKind::Denied),
            "{who} withdraws"
        );
    }
    let typed = json!({"id": id, "answer": "yes", "typed": true});
    assert_eq!(
        org.ask(&org.person, "answer", typed),
        Err(ErrorKind::Denied)
    );
    assert_eq!(org.entries()[1].1, "escalated");
}

#[test]
fn another_step_refused_after_a_yes_is_offered_a_try() {
    let mut org = Org::tried(STEP, BEFORE);
    org.refused("toolu_2", "git commit --amend");
    let entry = org.reported("git commit --amend");
    org.offers_a_try(&entry);
}

#[test]
fn a_step_refused_twice_with_no_yes_between_is_offered_a_try() {
    let mut org = Org::new();
    org.refused("toolu_1", STEP);
    let (id, ..) = org.reported(STEP);
    org.answer(&org.person, id, "no").unwrap();
    org.refused("toolu_2", STEP);
    let entry = org.reported(STEP);
    assert_ne!(entry.0, id);
    let (id, status, question, _) = &entry;
    assert_eq!(status, "escalated");
    assert!(question.ends_with(TRY), "{question}");
    org.yes(*id, BEFORE);
    assert_eq!(org.told().len(), 1, "{:?}", org.told());
}

/// A refusal of the time before the yes that is only reported after it, or of its very instant.
#[test]
fn a_refusal_not_after_the_yes_is_offered_a_try() {
    for (later, by) in [("the same instant", 0), ("a second later", 1000)] {
        let mut org = Org::new();
        org.refused("toolu_1", STEP);
        let (id, ..) = org.reported(STEP);
        org.refused("toolu_2", STEP);
        let record = org.state.join("git-hooks/auto-refused/r1-5/toolu_2.json");
        let record: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
        let yes_at = record["at_ms"].as_i64().unwrap() + by;
        let at = org.text(&format!(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', {yes_at} / 1000.0, 'unixepoch')"
        ));
        org.yes(id, &at);
        let entry = org.reported(STEP);
        assert_ne!(entry.0, id, "{later}");
        org.offers_a_try(&entry);
    }
}

/// Steps are compared whole, however long they are.
#[test]
fn long_steps_that_differ_only_at_their_end_are_offered_a_try() {
    let step = |end: &str| format!("git commit -m {}{end}", "x".repeat(2500));
    let mut org = Org::tried(&step("a"), BEFORE);
    org.refused("toolu_2", &step("b"));
    let entry = org.reported(&step("b"));
    org.offers_a_try(&entry);
}

#[test]
fn a_long_step_of_several_lines_refused_again_is_shown_whole() {
    let step = format!("git commit -F - <<'END'\n{}\nEND", "x".repeat(2500));
    let mut org = Org::tried(&step, BEFORE);
    org.refused("toolu_2", &step);
    let (_, status, question, _) = org.reported(&step);
    assert_eq!(status, "escalated");
    assert_eq!(
        question,
        format!(
            "Auto mode refused a step of task r1-5 again after your yes: Bash: the whole step is below. End this task and start its work again as a new task?\n\n{step}\n"
        )
    );
}
