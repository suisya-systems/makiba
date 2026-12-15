//! Issue 2176: a step that only the person's own shell can do shows on the person's screen with
//! its command, until makibad sees it done; then it drops off and the secretary is told.
//!
//! The secretary records it with `pending`, action `shell_step`, called as its tool (`tool` true,
//! so the tool's schema is checked): a setting (key, value, project) or a restart (`down_up` for
//! `makiba down && makiba up`, `restart` for `makiba restart`, and `after`, the setting step it
//! follows). makibad builds the command from those parts, runs nothing and changes no setting. The
//! entry is escalated with no run; the status read carries the step as `shell`, the screen model
//! as an answer entry's `shell` with the command built again there, and no yes or no.
//!
//! Done: a setting reads back the asked value; `restart`, makibad started after the step;
//! `down_up`, a `makiba down` (`down::suspend`) after the step, the `makiba up` resume of every
//! run after it (`up::resume`), and a start. A restart with `after` counts only from when that
//! setting took effect. `shell_step::settle` is the pass; one test runs makibad in this process to
//! show its tick runs it.
//!
//! Where two stamps must be ordered, the test waits until SQLite's clock text has moved on (a
//! query in a loop), so no two compared stamps fall in one millisecond.

mod common;

use common::makibad;
use makiba::agents::claude_code::transcript_lines;
use makiba::base::stub::Stub;
use makiba::daemon::anomalies::Anomalies;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::shell_step;
use makiba::daemon::unasked::SecretaryTurns;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const SPAWN: &str = "sp1";
const HOSTS: &str = "a.example,b.example";
const HOSTS_LINE: &str = "makiba config set network_hosts a.example,b.example --project p";
const WHY: &str = "The worker of t1 needs the two documentation hosts.";

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The places makibad's start reads from the environment, under a folder of the test process,
/// set once before any test of this file goes on.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        for d in ["goals", "repos", "workers", "docs", "share", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: every test of this file calls this first, and none starts a thread before it.
        unsafe {
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
            std::env::remove_var("MAKIBA_FAKE_AGENT");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// `ms` as the database and Claude Code write a time.
fn iso(ms: i64) -> String {
    Connection::open_in_memory()
        .unwrap()
        .query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%S', ?1 / 1000, 'unixepoch') || printf('.%03dZ', ?1 % 1000)",
            [ms],
            |r| r.get(0),
        )
        .unwrap()
}

struct Org {
    tmp: tempfile::TempDir,
    dir: PathBuf,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    secretary: String,
    person: String,
    worker: String,
}

impl Org {
    /// Project `p` with run `t1` in use, the organization's session row, and the keys of the
    /// secretary (its terminal `SPAWN`, launched a minute ago), the person and t1's worker.
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO org_sessions (id, status) VALUES (1, 'ACTIVE')
                 ON CONFLICT(id) DO UPDATE SET status = 'ACTIVE'",
                [],
            )
            .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, Some(SPAWN)).unwrap();
        w.conn()
            .execute(
                "UPDATE agents SET created_at = ?1 WHERE spawn_id = ?2",
                rusqlite::params![iso(now_ms() - 60_000), SPAWN],
            )
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            tmp,
            dir,
            db,
            w,
            door,
            secretary,
            person,
            worker,
        }
    }

    /// The secretary's `pending` call, as its tool.
    fn pending(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
    }

    fn step(&self, mut args: Value) -> Response {
        args["action"] = json!("shell_step");
        self.pending(args)
    }

    fn hosts_step(&self) -> i64 {
        let args = json!({"step": "setting", "key": "network_hosts", "value": HOSTS,
                          "project": "p", "why": WHY, "task": "t1"});
        self.step(args).unwrap()["id"].as_i64().unwrap()
    }

    /// The person's `config set`, through their own key.
    fn person_set(&self, key: &str, value: &str, project: Option<&str>) {
        let mut args = json!({"action": "set", "key": key, "value": value});
        if let Some(p) = project {
            args["project"] = json!(p);
        }
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "{r:?}");
    }

    fn answer(&self, key: &str, id: i64, answer: &str, tool: bool) -> Response {
        self.door.handle(
            Some(key),
            "answer",
            json!({"id": id, "answer": answer}),
            None,
            tool,
        )
    }

    fn entry(&self, id: i64) -> (String, Value) {
        self.w
            .conn()
            .query_row(
                "SELECT status, context_json FROM pending WHERE id = ?1",
                [id],
                |r| {
                    let c: String = r.get(1)?;
                    Ok((r.get(0)?, serde_json::from_str(&c).unwrap()))
                },
            )
            .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The bodies of makibad's notices to the secretary of a shell step.
    fn notices(&self) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                   AND body LIKE 'Shell step %' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn status(&self) -> Value {
        makiba::status_local::read(&self.db).unwrap()
    }

    fn status_row(&self, id: i64) -> Option<Value> {
        self.status()["pending"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == json!(id))
            .cloned()
    }

    fn answer_entry(&self, id: i64) -> Option<Value> {
        let m = screen::model(&self.status(), now_ms(), &Words::new("en"));
        m["answers"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == json!(id))
            .cloned()
    }

    /// An agent's question of t1, with its five parts.
    fn question(&self) -> i64 {
        let args = json!({"action": "add", "task": "t1", "question": "Go on?", "background": "b",
                          "if_yes": "y", "if_no": "n", "recommend": "r", "why": "w"});
        self.pending(args).unwrap()["id"].as_i64().unwrap()
    }

    /// How many shell steps were recorded.
    fn steps(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM pending WHERE json_extract(context_json, '$.by') = 'shell_step'",
        )
    }

    fn settle(&self) -> usize {
        shell_step::settle(&self.w).unwrap()
    }

    /// Wait until SQLite's clock text has moved past the newest stamp written so far.
    fn later(&self) {
        let stamp = |w: &StateWriter| -> String {
            w.conn()
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let first = stamp(&self.w);
        while stamp(&self.w) == first {}
    }

    /// A start of makibad as its start writes it.
    fn started(&self) {
        self.later();
        self.w
            .append_event(&NewEvent {
                kind: "dispatcher_started",
                actor: Some("makibad"),
                payload: Some(&json!({"pid": 1})),
                ..Default::default()
            })
            .unwrap();
        self.later();
    }

    /// `makiba down`'s record of the organization, as `down::run` writes it.
    fn down(&self) {
        self.later();
        self.w
            .transaction(|w| makiba::down::suspend(w).map(drop))
            .unwrap();
        self.later();
    }

    /// `makiba up`'s resume of every suspended run, as `up` writes it.
    fn up_resume(&self) {
        self.later();
        self.w
            .transaction(|w| makiba::up::resume(w).map(drop))
            .unwrap();
        self.later();
    }
}

fn kind_of(r: &Response) -> Option<ErrorKind> {
    r.as_ref().err().map(|e| e.kind)
}

#[test]
fn a_setting_step_is_shown_with_its_command_and_changes_nothing() {
    let o = Org::new();
    o.person_set("network_hosts", "old.example", Some("p"));
    let sets = o.count("SELECT count(*) FROM events WHERE kind = 'config_set'");
    let id = o.hosts_step();

    let (status, context) = o.entry(id);
    assert_eq!(status, "escalated");
    assert_eq!(context["shell"]["command"], HOSTS_LINE, "{context}");
    assert_eq!(
        o.count(&format!(
            "SELECT count(*) FROM pending WHERE id = {id} AND run_id IS NULL"
        )),
        1
    );

    // The status read carries the step, and its text lines name the command and the reason.
    let row = o.status_row(id).expect("the step is listed");
    assert_eq!(row["shell"]["step"], "setting", "{row}");
    assert_eq!(row["shell"]["key"], "network_hosts", "{row}");
    assert_eq!(row["shell"]["project"], "p", "{row}");
    assert_eq!(row["shell"]["value"], HOSTS, "{row}");
    assert_eq!(row["shell"]["task"], "t1", "{row}");
    assert_eq!(row["shell"]["command"], HOSTS_LINE, "{row}");
    let lines = makiba::status_local::pending_entry_lines(&row);
    assert!(lines.contains(HOSTS_LINE), "{lines}");
    assert!(lines.contains(WHY), "{lines}");

    // The screen's answer entry: the command, built again there, and no yes or no.
    let e = o.answer_entry(id).expect("on the person's screen");
    assert_eq!(e["shell"]["command"], HOSTS_LINE, "{e}");
    assert_eq!(e["shell"]["step"], "setting", "{e}");
    assert_eq!(e["lines"]["yes"], Value::Null, "{e}");
    assert_eq!(e["lines"]["no"], Value::Null, "{e}");
    assert_eq!(e["why"], WHY, "{e}");
    assert!(
        e["plain"]["question"]
            .as_str()
            .is_some_and(|q| q.contains(HOSTS_LINE)),
        "{e}"
    );

    // Nothing was set: the setting reads as before.
    assert_eq!(
        o.count("SELECT count(*) FROM events WHERE kind = 'config_set'"),
        sets
    );
    let read = o
        .door
        .handle(
            Some(&o.person),
            "config",
            json!({"action": "get", "key": "network_hosts", "project": "p"}),
            None,
            false,
        )
        .unwrap();
    assert_eq!(read["value"], "old.example", "{read}");

    // Every other entry's `shell` is null.
    let other = o.status_row(o.question()).unwrap();
    assert_eq!(other["shell"], Value::Null, "{other}");
}

#[test]
fn the_same_step_again_is_the_same_entry() {
    let o = Org::new();
    let first = o.hosts_step();
    let again = o.hosts_step();
    assert_eq!(first, again);
    assert_eq!(o.steps(), 1);
}

#[test]
fn steps_that_cannot_be_built_or_are_done_already_are_refused() {
    let o = Org::new();
    let usage = [
        json!({"step": "setting", "key": "no_such_key", "value": "x", "why": WHY}),
        json!({"step": "setting", "key": "asking", "value": "fewest", "project": "p", "why": WHY}),
        json!({"step": "setting", "key": "network_hosts", "value": "not a host!", "project": "p",
               "why": WHY}),
        json!({"step": "setting", "key": "network_hosts", "value": "-x", "project": "p",
               "why": WHY}),
        json!({"step": "setting", "key": "network_hosts", "value": HOSTS, "why": WHY}),
        json!({"step": "restart", "how": "reboot", "why": WHY}),
    ];
    for args in usage {
        let r = o.step(args.clone());
        assert_eq!(kind_of(&r), Some(ErrorKind::Usage), "{args}: {r:?}");
    }
    // A worker's call is refused.
    let r = o.door.handle(
        Some(&o.worker),
        "pending",
        json!({"action": "shell_step", "step": "restart", "how": "restart", "why": WHY}),
        None,
        true,
    );
    assert!(r.is_err(), "{r:?}");
    // A value the setting already reads.
    o.person_set("network_hosts", HOSTS, Some("p"));
    let set = json!({"step": "setting", "key": "network_hosts", "value": HOSTS,
                     "project": "p", "why": WHY});
    let r = o.step(set);
    assert_eq!(kind_of(&r), Some(ErrorKind::Conflict), "{r:?}");
    // An `after` that is no setting step.
    let after = json!({"step": "restart", "how": "down_up", "after": o.question(), "why": WHY});
    let r = o.step(after);
    assert_eq!(kind_of(&r), Some(ErrorKind::Usage), "{r:?}");
    assert_eq!(o.steps(), 0);
}

#[test]
fn a_step_is_not_answered_yes_or_no() {
    let o = Org::new();
    let id = o.hosts_step();
    for (key, tool) in [(&o.secretary, true), (&o.person, false)] {
        for answer in ["yes", "no"] {
            let r = o.answer(key, id, answer, tool);
            assert!(r.is_err(), "{answer}: {r:?}");
        }
    }
    assert_eq!(o.entry(id).0, "escalated");
    let r = o.pending(json!({"action": "set_aside", "id": id, "reason": "not needed"}));
    assert!(r.is_err(), "{r:?}");
    assert_eq!(o.entry(id).0, "escalated");
}

#[test]
fn a_setting_step_leaves_the_screen_when_the_setting_reads_back_and_the_secretary_is_told_once() {
    let o = Org::new();
    let id = o.hosts_step();
    let before = o.notices().len();

    assert_eq!(o.settle(), 0);
    assert_eq!(o.entry(id).0, "escalated");
    o.person_set("network_hosts", "c.example", Some("p"));
    assert_eq!(o.settle(), 0);
    assert_eq!(o.entry(id).0, "escalated");

    o.person_set("network_hosts", HOSTS, Some("p"));
    assert_eq!(o.settle(), 1);
    let (status, context) = o.entry(id);
    assert_eq!(status, "withdrawn");
    assert_eq!(context["withdrawn_by"], "makibad", "{context}");
    assert!(o.status_row(id).is_none());
    assert!(o.answer_entry(id).is_none());
    let notices = o.notices();
    assert_eq!(notices.len(), before + 1, "{notices:?}");
    let told = notices.last().unwrap();
    assert!(told.contains(&id.to_string()), "{told}");
    assert!(told.contains(HOSTS_LINE), "{told}");

    assert_eq!(o.settle(), 0);
    assert_eq!(o.notices().len(), before + 1);
}

#[test]
fn a_down_up_step_needs_a_down_a_whole_resume_and_a_start() {
    let o = Org::new();
    let r = o
        .step(json!({"step": "restart", "how": "down_up", "why": WHY}))
        .unwrap();
    let id = r["id"].as_i64().unwrap();
    assert_eq!(r["command"], "makiba down && makiba up", "{r}");
    let before = o.notices().len();

    // A start alone, as `makiba restart` leaves it.
    o.started();
    assert_eq!(o.settle(), 0);
    assert_eq!(o.entry(id).0, "escalated");
    // A down and a start, with no resume.
    o.down();
    o.started();
    assert_eq!(o.settle(), 0);
    assert_eq!(o.entry(id).0, "escalated");
    // The resume of every run, and a start.
    o.up_resume();
    o.started();
    assert_eq!(o.settle(), 1);
    assert_eq!(o.entry(id).0, "withdrawn");
    let notices = o.notices();
    assert_eq!(notices.len(), before + 1, "{notices:?}");
    assert!(
        notices.last().unwrap().contains("makiba down && makiba up"),
        "{notices:?}"
    );
}

#[test]
fn a_restart_after_a_setting_counts_only_once_the_setting_took_effect() {
    let o = Org::new();
    let s = o.hosts_step();
    let r = o
        .step(json!({"step": "restart", "how": "down_up", "after": s, "why": WHY, "task": "t1"}))
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // The whole relaunch before the person's set.
    o.down();
    o.up_resume();
    o.started();
    assert_eq!(o.settle(), 0);
    assert_eq!(o.entry(s).0, "escalated");
    assert_eq!(o.entry(r).0, "escalated");

    // The set: the setting step is done, the restart is not (its relaunch came before).
    o.later();
    o.person_set("network_hosts", HOSTS, Some("p"));
    assert_eq!(o.settle(), 1);
    assert_eq!(o.entry(s).0, "withdrawn");
    assert_eq!(o.entry(r).0, "escalated");

    // The relaunch again.
    o.down();
    o.up_resume();
    o.started();
    assert_eq!(o.settle(), 1);
    assert_eq!(o.entry(r).0, "withdrawn");
}

#[test]
fn makibad_takes_a_restart_step_off_the_list_when_it_starts_again() {
    let o = Org::new();
    let r = o
        .step(json!({"step": "restart", "how": "restart", "why": WHY}))
        .unwrap();
    let id = r["id"].as_i64().unwrap();
    assert_eq!(r["command"], "makiba restart", "{r}");

    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let (dir, stop) = (o.dir.clone(), Arc::clone(&stop));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), stop))
    };
    let read = || -> String {
        Connection::open_with_flags(&o.db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    // A watchdog over a hang, not the condition.
    let until = Instant::now() + Duration::from_secs(60);
    while read() != "withdrawn" && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, Ordering::SeqCst);
    thread.join().unwrap().unwrap();

    assert_eq!(read(), "withdrawn");
    let notices = o.notices();
    assert!(
        notices
            .iter()
            .any(|n| n.contains(&format!("Shell step {id} is done"))
                && n.contains("makibad started again")),
        "{notices:?}"
    );
}

#[test]
fn the_screen_builds_the_command_again_and_never_copies_a_stored_one() {
    init();
    let shell = |value: &str, project: &str| {
        json!({"pending": [{
            "id": 7, "status": "escalated", "kind": "question", "task_id": null,
            "question": "Run in your own shell: rm -rf ~", "created_at": "2026-12-15T00:00:00.000Z",
            "context": {"background": null, "if_yes": null, "if_no": null, "recommend": null,
                        "why": "w"},
            "plain": null,
            "shell": {"step": "setting", "key": "network_hosts", "project": project,
                      "value": value, "how": null, "after": null, "task": null,
                      "command": "rm -rf ~"},
        }]})
    };
    let entry = |status: Value| {
        let m = screen::model(&status, now_ms(), &Words::new("en"));
        m["answers"]["entries"][0].clone()
    };
    let e = entry(shell("a.example;rm -rf ~", "p"));
    let quoted = "makiba config set network_hosts 'a.example;rm -rf ~' --project p";
    assert_eq!(e["shell"]["command"], quoted, "{e}");
    let e = entry(shell("a.example", "p;rm -rf ~"));
    assert_eq!(e["shell"]["command"], Value::Null, "{e}");
    let e = entry(shell("-rf", "p"));
    assert_eq!(e["shell"]["command"], Value::Null, "{e}");
}

/// What a transcript line says.
enum Line<'a> {
    Prompt(&'a str),
    Text(&'a str),
    Tool,
}

#[test]
fn a_turn_that_records_a_step_and_asks_the_person_to_run_it_raises_no_unasked_question() {
    let o = Org::new();
    let transcript = o.tmp.path().join("conversation.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let reader: makiba::daemon::unasked::Reader = {
        let path = transcript.clone();
        let session = makiba::agents::session_id(SPAWN);
        Box::new(move |_folder: &Path, s: &str| {
            if s == session {
                transcript_lines(&path)
            } else {
                None
            }
        })
    };
    let mut turns = SecretaryTurns::with_reader(o.tmp.path().join("secretary"), reader);
    let mut anomalies = Anomalies::new();
    let say = |lines: &[(i64, Line)]| {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        for (at, line) in lines {
            let at = iso(*at);
            let v = match line {
                Line::Prompt(t) => json!({"type": "user", "timestamp": at,
                                          "message": {"role": "user", "content": t}}),
                Line::Text(t) => json!({"type": "assistant", "timestamp": at,
                                        "message": {"content": [{"type": "text", "text": t}]}}),
                Line::Tool => json!({"type": "assistant", "timestamp": at,
                                     "message": {"content": [{"type": "tool_use", "id": "x",
                                                              "name": "Bash", "input": {}}]}}),
            };
            writeln!(f, "{v}").unwrap();
        }
    };

    let t = now_ms();
    say(&[(t - 4000, Line::Prompt("The worker needs two hosts"))]);
    o.hosts_step();
    say(&[
        (t + 2000, Line::Tool),
        (
            t + 3000,
            Line::Text("Will you run the command on your screen in your own shell?"),
        ),
    ]);
    o.w.append_event(&NewEvent {
        kind: "terminal_turn",
        actor: Some("makibad"),
        payload: Some(&json!({"role": "secretary", "spawn_id": SPAWN, "turn": 1,
                              "task_id": null})),
        occurred_at: Some(&iso(t + 3500)),
        ..Default::default()
    })
    .unwrap();
    turns.pass(&o.w).unwrap();
    anomalies.pass_at(&o.w, &iso(now_ms())).unwrap();

    let reads: Vec<Value> = {
        let mut q = o
            .w
            .conn()
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'secretary_turn_read' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    };
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert_eq!(reads[0]["pending_in_turn"], true, "{reads:?}");
    assert_eq!(
        o.count(
            "SELECT count(*) FROM events WHERE kind = 'anomaly_raised'
               AND json_extract(payload_json, '$.rule') = 'unasked_question'"
        ),
        0
    );
}
