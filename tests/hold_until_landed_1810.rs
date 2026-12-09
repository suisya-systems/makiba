//! Issue 1810: a hold until another change lands names that pull request (or Issue), and makibad
//! lifts it when that change lands.
//!
//! `merge` `hold` takes `after_pr` or `after_issue` (of the held task's repository), as `merge`
//! `order` does. When the PR watch records the landing of the pull request it names (or of the
//! current pull request of a run that builds the Issue), makibad lifts the hold and tells the
//! secretary. A hold that names nothing stays as today; a hold for the person's answer cannot name
//! one and is not lifted by the landing.
//!
//! Everything runs in this process on a state database of its own: the door and the PR watch.
//! `gh` is a stand-in script. The PR watch is awaited on the landing it records; the time cap is
//! only a watchdog.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(60);
const HEAD: &str = "1111111111111111111111111111111111111111";
const SLUG: &str = "p1810";
const LANDS: i64 = 2;

/// The PR watch's read of a merged pull request, and CI reads of one check still running.
const STAND_IN: &str = r#"#!/bin/sh
case "$*" in
  *timelineItems*)
    echo '{"data":{"repository":{"pullRequest":{"state":"MERGED","mergedAt":"2026-12-10T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}}}}' ;;
  "pr view"*)
    echo '{"state":"MERGED","mergedAt":"2026-12-10T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}' ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in `gh` and the environment, once.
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
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    watch: PrWatch,
    secretary: String,
}

impl Org {
    /// Project `p1810` with runs `lands` (pull request 2, which builds Issue 7), and `a`, `c`,
    /// `d`, `e` and `x`, none with a pull request yet.
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        for task in ["lands", "a", "c", "d", "e", "x"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: SLUG,
                title: Some(task),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "UPDATE runs SET issue_refs = ?1 WHERE task_id = 'lands'",
                [json!([format!("{SLUG}#7")]).to_string()],
            )
            .unwrap();
        prwatch::register(&w, "pr_opened", "lands", &format!("o/{SLUG}"), LANDS, HEAD).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            w,
            door,
            watch: PrWatch::from_env(),
            secretary,
        }
    }

    fn merge(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), "merge", args, None, true)
    }

    fn hold(&self, task: &str, more: Value) -> Response {
        let mut args = json!({"action": "hold", "task": task, "reason": "B lands first"});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.merge(args)
    }

    fn hold_for_person(&self, task: &str, more: Value) -> Response {
        let mut args = json!({"for_person": true, "reason": "Land it once you checked it?",
               "background": "The pull request is ready.",
               "if_yes": "makibad asks for its merge.", "if_no": "It stays held.",
               "recommend": "Yes.", "why": "The check passed."});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.hold(task, args)
    }

    fn lift(&self, task: &str) -> Response {
        self.merge(json!({"action": "lift", "task": task}))
    }

    /// Run the PR watch until the landing of pull request 2 is recorded.
    fn land(&mut self) {
        let until = Instant::now() + WATCHDOG;
        while self.count("SELECT count(*) FROM events WHERE kind = 'pr_merged'") == 0 {
            self.watch.pass(&self.w).unwrap();
            assert!(Instant::now() < until, "no landing recorded");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The `merge_hold_lifted` events of `task`'s run that makibad wrote.
    fn lifted_by_makibad(&self, task: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
                 WHERE r.task_id = ?1 AND e.kind = 'merge_hold_lifted' AND e.actor = 'makibad'",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The notices to the secretary about `task`'s run that tell a lifted hold.
    fn lift_notices(&self, task: &str) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE r.task_id = ?1 AND m.recipient = 'secretary' AND m.kind = 'notice'
                   AND instr(m.body, 'lifted the hold') > 0",
            )
            .unwrap();
        q.query_map(params![task], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn kind(r: &Response) -> Option<ErrorKind> {
    r.as_ref().err().map(|e| e.kind)
}

#[test]
fn a_named_hold_is_lifted_at_the_landing_and_the_secretary_is_told() {
    let mut org = Org::new();
    let held = org.hold("a", json!({"after_pr": LANDS})).unwrap();
    assert_eq!(held["status"], "held", "{held}");
    assert_eq!(held["until"]["after"], "pr", "{held}");
    assert_eq!(held["until"]["number"], LANDS, "{held}");
    let by_issue = org.hold("e", json!({"after_issue": 7})).unwrap();
    assert_eq!(by_issue["until"]["after"], "issue", "{by_issue}");
    assert_eq!(by_issue["until"]["number"], 7, "{by_issue}");
    // Exactly one of the two, as an order takes it.
    let both = org.hold("x", json!({"after_pr": LANDS, "after_issue": 7}));
    assert_eq!(kind(&both), Some(ErrorKind::Usage), "{both:?}");
    assert_eq!(org.lifted_by_makibad("a"), 0);

    org.land();

    for task in ["a", "e"] {
        assert_eq!(org.lifted_by_makibad(task), 1, "{task}");
        let r = org.lift(task);
        assert_eq!(
            kind(&r),
            Some(ErrorKind::NotFound),
            "{task}: no hold stands: {r:?}"
        );
        let told = org.lift_notices(task);
        assert_eq!(told.len(), 1, "{task}: {told:?}");
        assert!(
            told[0].contains(&format!("task {task}")) && told[0].contains("landed"),
            "{}",
            told[0]
        );
    }
    assert!(org.lift_notices("a")[0].contains(&format!("o/{SLUG}#{LANDS}")));
    assert!(org.lift_notices("e")[0].contains(&format!("o/{SLUG}#7")));

    // A hold that names a change already landed is refused: nothing would lift it.
    let late = org.hold("x", json!({"after_pr": LANDS}));
    assert_eq!(kind(&late), Some(ErrorKind::Conflict), "{late:?}");
    assert_eq!(
        org.count(
            "SELECT count(*) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE r.task_id = 'x' AND e.kind = 'merge_held'"
        ),
        0
    );
}

/// The step left the prompts: the pull-request skill tells the secretary to name what a hold waits
/// for and that makibad lifts it, not to lift it on the other pull request's landing notice.
#[test]
fn the_pull_request_skill_leaves_the_lift_at_a_landing_to_makibad() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md");
    let text = std::fs::read_to_string(&p).unwrap();
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !flat.contains("once the other pull request's landing notice came"),
        "the skill still tells the secretary to lift a hold at another landing"
    );
    for phrase in ["`after_pr`", "`after_issue`", "lifts that hold itself"] {
        assert!(flat.contains(phrase), "the skill lacks {phrase:?}");
    }
}

#[test]
fn a_hold_with_no_name_stays_at_another_landing() {
    let mut org = Org::new();
    org.hold("c", json!({})).unwrap();
    org.land();
    assert_eq!(org.lifted_by_makibad("c"), 0);
    assert!(org.lift_notices("c").is_empty());
    let r = org.lift("c").unwrap();
    assert_eq!(r["status"], "lifted", "the hold stood until this lift: {r}");
}

#[test]
fn a_hold_for_the_persons_answer_is_not_lifted_by_the_landing() {
    let mut org = Org::new();
    // A hold for the person waits for the person's answer, not for a landing: it names none.
    let named = org.hold_for_person("d", json!({"after_pr": LANDS}));
    assert_eq!(kind(&named), Some(ErrorKind::Usage), "{named:?}");
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'merge_held'"),
        0
    );
    assert_eq!(org.count("SELECT count(*) FROM pending"), 0);

    let asked = org.hold_for_person("d", json!({})).unwrap();
    let entry = asked["pending_id"].as_i64().unwrap();
    // An ordinary hold beside it, named: the landing lifts that one alone.
    org.hold("d", json!({"after_pr": LANDS})).unwrap();

    org.land();

    assert_eq!(org.lifted_by_makibad("d"), 1);
    let status: String = org
        .w
        .conn()
        .query_row("SELECT status FROM pending WHERE id = ?1", [entry], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "escalated");
    let r = org.lift("d");
    assert_eq!(
        kind(&r),
        Some(ErrorKind::Denied),
        "still held for the person: {r:?}"
    );
    let msg = r.unwrap_err().message;
    assert!(msg.contains(&format!("pending entry {entry}")), "{msg}");
}
