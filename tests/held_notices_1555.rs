//! Issue 1555, first slice: a note that asks nothing of the secretary wakes nobody.
//!
//! A worker's start report, the notice that a pull request was added to the merge queue and the
//! person's yes to a design that already reached the worker are held: no push and no wake line of
//! their own. They go with the next message that does wake the secretary, in the same push, and by
//! themselves after half an hour. Nothing is dropped: `inbox` returns them as any other message.
//! The "rebuild and restart" reminder, held when repeated until Issue 1991, now reaches the
//! secretary neither first nor repeated: it is the person's.
//!
//! Everything runs in this process: the door, the delivery pass with a channel that records its
//! pushes and a clock the test moves, makibad's merge pass with a stand-in `gh`, and the
//! build-behind pass on a local origin. The last two are awaited on what they record; the time cap
//! is only a watchdog.

mod common;

use makiba::agents::Seen;
use makiba::agents::fake::Fake;
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec, State, TerminalRef};
use makiba::daemon::behind::Behind;
use makiba::daemon::delivery::{Channel, Delivery, wrap};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::inbox::inbox;
use makiba::daemon::merge::{self, Merge};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, WAKE_LINE};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WATCHDOG: Duration = Duration::from_secs(60);
const MINUTE: Duration = Duration::from_secs(60);
const SLUG: &str = "p1555";
const HEAD: &str = "1111111111111111111111111111111111111111";

/// The stand-in for `gh`: a pull request open at `HEAD` on a branch with a merge queue, and an
/// enqueue that is accepted.
const STAND_IN: &str = r#"#!/bin/sh
case "$*" in
  *enqueuePullRequest*)
    echo '{"data":{"enqueuePullRequest":{"mergeQueueEntry":{"id":"E","state":"QUEUED","position":1}}}}' ;;
  *graphql*)
    echo '{"data":{"repository":{"pullRequest":{"id":"PR_1","state":"OPEN","headRefOid":"1111111111111111111111111111111111111111","isMergeQueueEnabled":true,"isInMergeQueue":false,"mergeQueueEntry":null,"mergeCommit":null,"mergedAt":null}}}}' ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The stand-in `gh`, a project's clone with its origin, and the environment, once. The base
/// commit of the origin is the commit the build-behind pass says makibad was built at.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        let origin = root.join("origin");
        std::fs::create_dir_all(origin.join("src")).unwrap();
        std::fs::create_dir_all(root.join("repos")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("src/lib.rs"), "// base\n").unwrap();
        git(&origin, &["add", "src/lib.rs"]);
        git(&origin, &["commit", "-q", "-m", "base"]);
        let build = git(&origin, &["rev-parse", "HEAD"]);
        git(
            &root.join("repos"),
            &["clone", "-q", origin.to_str().unwrap(), SLUG],
        );
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_BUILD_COMMIT", &build);
            std::env::set_var("MAKIBA_BUILD_BEHIND_INTERVAL_MS", "20");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// A channel that reaches the recipients named and records what is pushed to them.
struct Recording {
    reaches: Vec<&'static str>,
    pushes: Arc<Mutex<Vec<(String, String)>>>,
}

impl Channel for Recording {
    fn reaches(&self, recipient: &str) -> bool {
        self.reaches.contains(&recipient)
    }

    fn push(&self, recipient: &str, text: &str) -> Result<(), String> {
        self.pushes
            .lock()
            .unwrap()
            .push((recipient.to_string(), text.to_string()));
        Ok(())
    }
}

/// One organization: a project, its run `t1` in use, and the door.
struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    worker: String,
    pushes: Arc<Mutex<Vec<(String, String)>>>,
    /// Issue 2298: what the secretary's conversation shows.
    shown: Arc<Mutex<Vec<Seen>>>,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: SLUG,
            title: Some("A task"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "claude_code".into(),
        );
        Org {
            _tmp: tmp,
            w,
            door,
            person,
            secretary,
            worker,
            pushes: Arc::default(),
            shown: Arc::default(),
        }
    }

    /// A delivery that reaches `reaches`, whose clock is `ahead` of the real one.
    fn delivery(&self, reaches: &[&'static str], ahead: Duration) -> Delivery {
        let shown = Arc::clone(&self.shown);
        Delivery::new(Box::new(Recording {
            reaches: reaches.to_vec(),
            pushes: Arc::clone(&self.pushes),
        }))
        .with_clock(Box::new(move || SystemTime::now() + ahead))
        .with_pass_budget(Duration::MAX)
        // Issue 2298: the secretary's conversation (its key row has no launch identity).
        .with_seen(Box::new(move |spawn| {
            spawn.is_none().then(|| shown.lock().unwrap().clone())
        }))
        .with_agent(Box::new(Fake::new(
            Path::new("agent"),
            Path::new("record"),
            &[],
        )))
    }

    /// What one pass of a delivery that reaches the secretary pushes now.
    fn pushed_now(&self, d: &mut Delivery) -> Vec<String> {
        let before = self.pushes.lock().unwrap().len();
        d.pass(&self.w).unwrap();
        self.pushes.lock().unwrap()[before..]
            .iter()
            .map(|(_, text)| text.clone())
            .collect()
    }

    /// The worker's report; the message's id.
    fn report(&self, state: &str, text: &str) -> i64 {
        let v = self
            .door
            .handle(
                Some(&self.worker),
                "report",
                json!({"task": "t1", "state": state, "text": text}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("report {state}: {e:?}"));
        v["id"].as_i64().unwrap()
    }

    /// The person's `answer` to a new question of `t1`, with the entry's `stop_kind` when given.
    fn answered(&self, question: &str, stop_kind: Option<&str>, answer: &str) {
        let mut args = json!({"action": "add", "task": "t1", "question": question});
        if let Some(kind) = stop_kind {
            args["stop_kind"] = json!(kind);
        }
        let added = self
            .door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .unwrap_or_else(|e| panic!("pending add: {e:?}"));
        self.door
            .handle(
                Some(&self.person),
                "answer",
                json!({"id": added["id"], "answer": answer}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("answer: {e:?}"));
    }

    /// The wrapped text of message `id`, as a push carries it.
    fn wrapped(&self, id: i64) -> String {
        self.w
            .conn()
            .query_row(
                "SELECT sender, kind, body FROM messages WHERE id = ?1",
                [id],
                |r| {
                    Ok(wrap(
                        id,
                        &r.get::<_, String>(0)?,
                        &r.get::<_, String>(1)?,
                        &r.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap()
    }

    fn row(&self, id: i64) -> (String, i64) {
        self.w
            .conn()
            .query_row(
                "SELECT d.status, d.attempt FROM messages m JOIN event_deliveries d
                 ON d.source_event_id = m.event_id AND d.recipient = m.recipient
                 WHERE m.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// Issue 2298: the secretary's conversation shows message `id`, written now.
    fn show(&self, id: i64) {
        let at: String = self
            .w
            .conn()
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                r.get(0)
            })
            .unwrap();
        self.shown.lock().unwrap().push(Seen { id, at });
    }

    /// The secretary's terminal as the monitor records it.
    fn secretary_is(&self, state: &str) {
        self.w
            .append_event(&NewEvent {
                kind: "terminal_status",
                actor: Some("makibad"),
                payload: Some(&json!({
                    "task_id": Value::Null, "role": "secretary", "spawn_id": Value::Null,
                    "state": state, "kind": null, "msg": null,
                })),
                ..Default::default()
            })
            .unwrap();
    }

    fn notices_like(&self, part: &str) -> usize {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                   AND instr(body, ?1) > 0",
                [part],
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as usize
    }
}

/// An idle terminal of the secretary with an empty prompt line.
fn secretary_terminal() -> (Stub, TerminalRef) {
    let base = Stub::scripted(&["> "]);
    let t = base
        .launch(&LaunchSpec {
            argv: Vec::new(),
            cwd: ".".into(),
            name: "secretary".into(),
            tags: BTreeMap::from([("makiba.role".to_string(), "secretary".to_string())]),
            env: BTreeMap::new(),
            unset: Vec::new(),
        })
        .unwrap();
    base.set_state(&t, State::Idle);
    (base, t)
}

fn woken(base: &Stub, t: &TerminalRef) -> bool {
    base.read(t, 20).unwrap().iter().any(|l| l == WAKE_LINE)
}

fn wait_until(what: &str, mut step: impl FnMut() -> bool) {
    let until = Instant::now() + WATCHDOG;
    while !step() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_start_report_is_neither_pushed_nor_a_reason_to_wake() {
    let org = Org::new();
    org.secretary_is("idle");
    let id = org.report("start", "my plan");
    let mut d = org.delivery(&["secretary"], Duration::ZERO);
    assert_eq!(org.pushed_now(&mut d), Vec::<String>::new());
    // Nor where no channel is connected, where the wake line is the only way.
    let (base, t) = secretary_terminal();
    org.delivery(&[], Duration::ZERO)
        .wake_pass(&org.w, &base)
        .unwrap();
    assert!(!woken(&base, &t), "{:?}", base.read(&t, 20));
    assert_eq!(org.row(id), ("pending".to_string(), 0));
}

#[test]
fn the_box_returns_a_held_report() {
    let org = Org::new();
    let id = org.report("start", "my plan");
    org.delivery(&["secretary"], Duration::ZERO)
        .pass(&org.w)
        .unwrap();
    let got = inbox(&org.w, "secretary").unwrap();
    assert_eq!(got.messages.iter().map(|m| m.id).collect::<Vec<_>>(), [id]);
    assert_eq!(org.row(id).0, "delivered");
}

#[test]
fn the_next_message_carries_the_held_one_in_one_push() {
    let org = Org::new();
    org.secretary_is("idle");
    let start = org.report("start", "my plan");
    let mut d = org.delivery(&["secretary"], Duration::ZERO);
    assert_eq!(org.pushed_now(&mut d), Vec::<String>::new());
    let blocked = org.report("blocked", "one question");
    // Issue 1782: a push to the secretary ends with its open duties: the blocked report is one.
    let duties = makiba::daemon::duties::wrapped(org.w.conn())
        .unwrap()
        .unwrap();
    let want = format!("{}\n{}\n{duties}", org.wrapped(start), org.wrapped(blocked));
    assert_eq!(org.pushed_now(&mut d), [want]);
    assert_eq!(org.row(start), ("pending".to_string(), 1));
    assert_eq!(org.row(blocked), ("pending".to_string(), 1));
    // One turn start on the push confirms every message of it: its conversation shows both
    // (Issue 2298).
    org.secretary_is("working");
    org.show(start);
    org.show(blocked);
    assert_eq!(org.pushed_now(&mut d), Vec::<String>::new());
    assert_eq!(org.row(start).0, "delivered");
    assert_eq!(org.row(blocked).0, "delivered");
}

#[test]
fn a_held_message_alone_goes_after_half_an_hour() {
    let org = Org::new();
    let id = org.report("start", "my plan");
    let mut early = org.delivery(&["secretary"], 29 * MINUTE);
    assert_eq!(org.pushed_now(&mut early), Vec::<String>::new());
    let mut late = org.delivery(&["secretary"], 31 * MINUTE);
    assert_eq!(org.pushed_now(&mut late), [org.wrapped(id)]);
}

#[test]
fn after_half_an_hour_the_wake_line_is_typed_where_there_is_no_channel() {
    let org = Org::new();
    org.report("start", "my plan");
    let (base, t) = secretary_terminal();
    org.delivery(&[], 31 * MINUTE)
        .wake_pass(&org.w, &base)
        .unwrap();
    assert!(woken(&base, &t), "{:?}", base.read(&t, 20));
}

#[test]
fn only_a_yes_to_a_design_waits() {
    let org = Org::new();
    let mut d = org.delivery(&["secretary", "w-t1"], Duration::ZERO);
    let to = |org: &Org, who: &str| {
        let all = org.pushes.lock().unwrap();
        all.iter().filter(|(r, _)| r == who).count()
    };
    org.answered("Approve the design?", Some("design"), "yes");
    d.pass(&org.w).unwrap();
    // The worker's own message is never held.
    assert_eq!((to(&org, "w-t1"), to(&org, "secretary")), (1, 0));
    // A no wakes, and carries the held yes with it.
    org.answered("Approve the other design?", Some("design"), "no");
    d.pass(&org.w).unwrap();
    assert_eq!(to(&org, "secretary"), 1);
    let first = org.pushes.lock().unwrap();
    let text = &first.iter().find(|(r, _)| r == "secretary").unwrap().1;
    assert!(
        text.contains("Approve the design?") && text.contains("Approve the other design?"),
        "{text}"
    );
    drop(first);
    // So does a yes to anything else.
    org.answered("Use the cache?", Some("other"), "yes");
    d.pass(&org.w).unwrap();
    assert_eq!(to(&org, "secretary"), 2);
    org.answered("Keep the name?", None, "yes");
    d.pass(&org.w).unwrap();
    assert_eq!(to(&org, "secretary"), 3);
}

#[test]
fn the_merge_queue_notice_waits() {
    let org = Org::new();
    org.w
        .append_event(&NewEvent {
            kind: "merge_attempted",
            actor: Some("secretary"),
            payload: Some(&json!({
                "repo": format!("o/{SLUG}"), "pr": 7, "head": HEAD, "method": "squash",
                "task_id": "t1", "boot": merge::boot(),
            })),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    let mut act = Merge::new();
    wait_until("the enqueue notice", || {
        act.pass(&org.w).unwrap();
        org.notices_like("to the merge queue") == 1
    });
    let mut d = org.delivery(&["secretary"], Duration::ZERO);
    assert_eq!(org.pushed_now(&mut d), Vec::<String>::new());
}

/// Issue 1991: each landing that changes src/ is recorded with the reminder held back for the
/// person, and nothing reaches the secretary, the first or a repeat.
#[test]
fn the_rebuild_reminder_reaches_the_secretary_neither_first_nor_repeated() {
    let org = Org::new();
    let home = init();
    let origin = home.join("origin");
    let land = |name: &str| {
        std::fs::write(origin.join("src").join(name), "// changed\n").unwrap();
        git(&origin, &["add", &format!("src/{name}")]);
        git(&origin, &["commit", "-q", "-m", name]);
    };
    let held_back = || -> i64 {
        org.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'build_behind'
                   AND json_extract(payload_json, '$.suppressed') = 'person_only'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let mut behind = Behind::from_env(home.join("repos"));
    let mut d = org.delivery(&["secretary"], Duration::ZERO);
    land("a.rs");
    wait_until("the first reminder held back", || {
        behind.pass(&org.w).unwrap();
        held_back() == 1
    });
    assert_eq!(org.notices_like("rebuild and restart"), 0);
    assert_eq!(org.pushed_now(&mut d), Vec::<String>::new());
    land("b.rs");
    wait_until("the second reminder held back", || {
        behind.pass(&org.w).unwrap();
        held_back() == 2
    });
    assert_eq!(org.notices_like("rebuild and restart"), 0);
    assert_eq!(org.pushed_now(&mut d), Vec::<String>::new());
}
