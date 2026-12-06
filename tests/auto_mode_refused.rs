//! Issue 1473: a step Claude Code's auto mode refused a worker ends in a safe, recorded state, and
//! nothing goes round the refusal.
//!
//! No daemon: the refusal is given to the real `makiba hook auto-refused` as Claude Code gives a
//! `PermissionDenied` hook its payload, the reports and answers go through a `Door` in this
//! process, and the pass, the belt's fill and the parking are called by the test. Nothing reads
//! GitHub, and no assertion waits on time.

use makiba::agents::{self, TaskSettings};
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State};
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::park::Park;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role, TAG_ORG, TAG_SPAWN, TAG_TASK_ID};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const TASK: &str = "r1-5";
const STEP: &str = "git commit -q -F .makiba-keep/msg.txt";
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
        // As a run's repository is: its git folder is named after the task, its hooks are makibad's.
        let (dir, wt) = (state.join("git").join(TASK), worktree.to_str().unwrap());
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
        for task in [TASK, "one-off"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some(if task == TASK { "in_use" } else { "review" }),
                ..Default::default()
            })
            .unwrap();
        }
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
        let payload = json!({
            "session_id": "c1", "transcript_path": "/t.jsonl", "cwd": self.worktree,
            "permission_mode": "auto", "hook_event_name": "PermissionDenied",
            "tool_name": "Bash", "tool_input": {"command": command}, "tool_use_id": id,
            "reason": REASON,
        });
        let out = hook(payload.to_string().as_bytes());
        // Nothing on its output: the event's `retry` is never sent.
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }

    fn records(&self) -> Vec<PathBuf> {
        let dir = self.state.join("git-hooks/auto-refused").join(TASK);
        std::fs::read_dir(dir)
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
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

    /// A refusal of `STEP`, reported, with its stop: the entry's id.
    fn stopped() -> (Org, i64) {
        let mut org = Org::new();
        org.refused("toolu_1", STEP);
        org.blocked(&format!("Auto mode refused: `{STEP}`"));
        org.pass();
        let id = org.entries()[0].0;
        (org, id)
    }
}

#[test]
fn the_hook_only_records() {
    let org = Org::new();
    org.refused("toolu_1", STEP);
    let files = org.records();
    assert_eq!(files.len(), 1, "{files:?}");
    let record: Value = serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
    assert_eq!(
        (&record["tool"], &record["step"], &record["reason"]),
        (&json!("Bash"), &json!(STEP), &json!(REASON))
    );
    let elsewhere = json!({"hook_event_name": "PreToolUse", "cwd": org.worktree,
        "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "toolu_2"});
    for stdin in ["", "not json", "{}", &elsewhere.to_string()] {
        let out = hook(stdin.as_bytes());
        assert!(out.status.success(), "{stdin:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{stdin:?}: {out:?}");
    }
    assert_eq!(org.records().len(), 1);
}

#[test]
fn a_workers_settings_name_the_hook_and_allow_no_more() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    let task = TaskSettings {
        role: Some(agents::Role::Worker),
        write_dirs: vec!["/w".into()],
        deny_dirs: vec![],
        deny_files: vec![],
        deny_write_dirs: vec![],
        deny_write_files: vec![],
        allowed_hosts: None,
    };
    agents::by_name("claude_code")
        .unwrap()
        .write_task_settings(&file, &task)
        .unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let group = &v["hooks"]["PermissionDenied"][0];
    // Every tool: no matcher.
    assert!(group["matcher"].is_null(), "{group}");
    let command = group["hooks"][0]["command"].as_str().unwrap_or_default();
    assert!(command.ends_with(" hook auto-refused"), "{group}");
    for allow in v["permissions"]["allow"].as_array().unwrap() {
        assert!(
            allow.as_str().unwrap().starts_with("mcp__makiba__"),
            "{allow}"
        );
    }
}

#[test]
fn a_reported_refusal_is_one_stop_that_frees_the_slot_and_tells_the_worker_nothing() {
    let mut org = Org::new();
    // The report comes before makibad's first pass after the refusal.
    org.refused("toolu_1", STEP);
    org.blocked(&format!(
        "Auto mode refused: `{STEP}`\n\nThe work is staged."
    ));
    assert!(org.w.transaction(|w| fill(w, "fake")).unwrap().is_empty());
    org.pass();
    assert!(org.records().is_empty(), "taken in");
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'auto_mode_refused'"),
        1
    );

    let entries = org.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (id, status, question, c) = &entries[0];
    assert_eq!(status, "escalated");
    assert_eq!(
        question,
        &format!(
            "Auto mode refused a step of task r1-5: Bash: {STEP}. Should the worker try the same step once more?"
        )
    );
    for (field, want) in [
        (
            "background",
            format!(
                "Claude Code's auto mode refused it with the reason {REASON}; makiba does not know more. The work is kept as it is and the rest of the range goes on."
            ),
        ),
        (
            "if_yes",
            "The worker runs the same step once; auto mode judges it again and may refuse it again."
                .into(),
        ),
        ("if_no", "The task stays held with its work kept.".into()),
        (
            "recommend",
            "None: makiba cannot tell why it was refused.".into(),
        ),
        ("why", "The refusal names only its kind.".into()),
        ("recommend_answer", "none".into()),
        ("stop_line", "auto_mode".into()),
    ] {
        assert_eq!(c[field], json!(want), "{field}");
    }
    assert_eq!(
        org.count(&format!(
            "SELECT count(*) FROM events WHERE kind = 'belt_stopped'
               AND json_extract(payload_json, '$.pending_id') = {id}"
        )),
        1
    );
    // The run stands as it was, and nothing was sent to it.
    assert_eq!(org.status(), "in_use");
    assert!(org.told().is_empty(), "{:?}", org.told());
    // The range goes on.
    assert_eq!(
        org.w.transaction(|w| fill(w, "fake")).unwrap(),
        vec!["r1-6".to_string()]
    );

    // A later pass, the same record again, and a second report of the same refusal add nothing.
    org.pass();
    org.refused("toolu_1", STEP);
    org.blocked(&format!("Auto mode refused: `{STEP}`\n\nStill waiting."));
    org.pass();
    AutoRefused::new(&org.state).pass(&org.w).unwrap();
    assert_eq!(org.entries().len(), 1);
}

#[test]
fn the_stop_is_of_the_refusal_the_report_names() {
    let mut org = Org::new();
    org.refused("toolu_1", STEP);
    org.refused("toolu_2", "rm -rf build");
    org.blocked(&format!("Auto mode refused: {STEP}"));
    org.pass();
    let entries = org.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].2.contains(STEP), "{entries:?}");
}

#[test]
fn neither_a_refusal_nor_the_workers_word_stops_anything_alone() {
    // The refusal of a step the task did not need.
    let mut org = Org::new();
    org.refused("toolu_1", "rm -rf build");
    org.blocked("The design is ready; may I build it?");
    org.pass();
    assert!(org.entries().is_empty(), "{:?}", org.entries());

    // A report with no refusal recorded.
    let mut org = Org::new();
    org.blocked(&format!("Auto mode refused: {STEP}"));
    org.pass();
    assert!(org.entries().is_empty(), "{:?}", org.entries());
}

#[test]
fn only_the_person_answers_and_never_typed() {
    let (org, id) = Org::stopped();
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
    assert_eq!(org.entries()[0].1, "escalated");
    assert!(org.told().is_empty(), "{:?}", org.told());
}

#[test]
fn a_no_keeps_the_run_held_and_a_later_yes_sends_it_back() {
    let (org, id) = Org::stopped();
    org.park();
    assert_eq!(org.status(), "parked");
    org.answer(&org.person, id, "no").unwrap();
    assert_eq!(org.entries()[0].1, "answered");
    assert_eq!(org.status(), "parked", "a no wakes nobody");
    assert!(org.told().is_empty(), "{:?}", org.told());

    org.answer(&org.person, id, "yes").unwrap();
    assert_eq!(org.status(), "suspended", "the run comes back");
    let told = org.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains(STEP) && told[0].ends_with(": yes"),
        "{told:?}"
    );
    // Answered yes, it is answered.
    assert_eq!(org.answer(&org.person, id, "yes"), Err(ErrorKind::Conflict));
}

#[test]
fn a_run_answered_no_before_it_parked_parks_and_stays() {
    let (org, id) = Org::stopped();
    org.answer(&org.person, id, "no").unwrap();
    assert_eq!(org.status(), "in_use");
    for _ in 0..2 {
        org.park();
        assert_eq!(org.status(), "parked");
    }
}

#[test]
fn a_yes_reaches_a_worker_that_is_not_parked() {
    let (org, id) = Org::stopped();
    org.answer(&org.person, id, "yes").unwrap();
    assert_eq!(org.status(), "in_use");
    let told = org.told();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains(STEP) && told[0].ends_with(": yes"),
        "{told:?}"
    );
}

#[test]
fn a_second_refusal_after_a_yes_asks_again() {
    let (mut org, id) = Org::stopped();
    org.answer(&org.person, id, "yes").unwrap();
    org.refused("toolu_2", STEP);
    org.blocked(&format!("Auto mode refused: {STEP}"));
    org.pass();
    let entries = org.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[1].1, "escalated");
}

#[test]
fn a_task_of_no_range_gets_only_a_notice_to_the_secretary() {
    let mut org = Org::new();
    org.w
        .conn()
        .execute("UPDATE runs SET range_id = NULL", [])
        .unwrap();
    org.refused("toolu_1", STEP);
    org.blocked(&format!("Auto mode refused: {STEP}"));
    org.pass();
    org.pass();
    assert!(org.entries().is_empty(), "{:?}", org.entries());
    assert_eq!(
        org.text("SELECT group_concat(body, '|') FROM messages WHERE kind = 'notice' AND recipient = 'secretary'"),
        "Auto mode refused a step of task r1-5 and its worker reported blocked. Keep the task and its work as they are; do not retry it and do not type."
    );
    assert!(org.told().is_empty(), "{:?}", org.told());
}
