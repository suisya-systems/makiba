//! Issue 2151: the triage lane is a setting the person switches on and off, per project, in their
//! own shell (`makiba config set triage_lane on|off --project <slug>`) or from the screen's
//! settings, which run the same line.
//!
//! 1. Only the person sets it: the door refuses `config` to the secretary, a worker and the
//!    operator; a bad value and an unknown project are refused; it is `off`
//!    until set. With no goal ledger `on` is stored and held, and told once; the lane starts once
//!    the ledger reads.
//! 2. `on` starts one active lane with no `range approve`: its approval names the setting, and its
//!    tasks get the built-in brief head.
//! 3. A spent budget ends the lane with no question to the person, and makibad starts the next
//!    lane in the same fill, which takes up after the Issues the earlier lane took.
//! 4. `off` ends the lane; its running task goes on; nothing new starts.
//! 5. The hand path is as it was; a hand end stops the restarts until the person sets `on` again,
//!    a repeated `on` included.
//! 6. The setting fixes the merge approval mode it was made under.
//! 7. The status read and the screen show it, in English and Japanese.
//!
//! No daemon runs: each test opens a state of its own with a project of its own (GitHub
//! `o/<slug>`), the person's, the operator's, the secretary's and a worker's keys, and a door on the
//! stand-in base. The belt's own pass reads with `gh` a stand-in script answering from files, so no
//! test reaches the network. `max_concurrent_workers` is 1 in every test.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt, SETTING_LANE_BUDGET, setting_lane_head};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::screen::{self, Words};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(60);
const KEY: &str = "triage_lane";
const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n\n## G2 Keep it safe\n\n- unmet if: a gate is open\n";

/// `gh issue|pr list --repo github.com/<o>/<n> --state <s> ...`: the file `<what>-<state>.json`
/// of the repository's folder, else `[]`; `gh issue|pr view <n> ...`: the file `<what>-<n>.json`,
/// else a failure. Anything else is refused.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
repo=; state=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
else
  f="$dir/${what%% *}-$state.json"
  if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the stand-in, its answers, the goal ledgers, the clones and the
/// workplaces. Each test has a project of its own, so their answers and ledgers do not meet.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in ["answers", "goals/o", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// An open Issue of the stand-in that serves clause G`clause` of the ledger.
fn issue(n: i64, clause: u32) -> Value {
    let body = format!("Do {n}.\n\n## Goal clause\n\n- G{clause} the clause it serves\n");
    json!({"number": n, "title": format!("Issue {n}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
    worker: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        // The operator's row as `makiba approval-key --operator` writes it (Issue 1201).
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let org = Org {
            _tmp: tmp,
            db,
            slug: slug.into(),
            w,
            door,
            person,
            operator,
            secretary,
            worker,
        };
        org.issues(&[]);
        let _ = std::fs::remove_file(org.ledger_path());
        org
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn issues(&self, open: &[Value]) {
        let dir = init().join(format!("answers/o_{}", self.slug));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("issue-open.json"), json!(open).to_string()).unwrap();
    }

    fn ledger_path(&self) -> PathBuf {
        init().join(format!("goals/o/{}.md", self.slug))
    }

    fn ledger(&self) {
        std::fs::write(self.ledger_path(), LEDGER).unwrap();
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        setting: &str,
        value: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, DoorError> {
        let args = json!({"action": action, "key": setting, "value": value, "project": project});
        self.door.handle(Some(key), "config", args, None, false)
    }

    /// The person sets `triage_lane` of the project. The answer.
    fn set(&self, value: &str) -> Value {
        self.config(&self.person, "set", KEY, Some(value), Some(&self.slug))
            .unwrap_or_else(|e| panic!("set {value}: {e:?}"))
    }

    fn get(&self) -> Value {
        self.config(&self.person, "get", KEY, None, Some(&self.slug))
            .unwrap_or_else(|e| panic!("get: {e:?}"))["value"]
            .clone()
    }

    fn range_call(&self, key: &str, args: Value) -> Result<Value, DoorError> {
        self.door.handle(Some(key), "range", args, None, true)
    }

    fn pass(&self, belt: &mut Belt) {
        self.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    fn fill(&self) {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The ranges of the project, oldest first: (id, status, ended reason).
    fn ranges(&self) -> Vec<(i64, String, Option<String>)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT id, status, ended_reason FROM ranges ORDER BY id")
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn state(&self, id: i64) -> (String, Option<String>) {
        let r = self.ranges().into_iter().find(|r| r.0 == id).unwrap();
        (r.1, r.2)
    }

    /// The only range of the project that is not ended.
    fn live(&self) -> i64 {
        let live: Vec<i64> = self
            .ranges()
            .into_iter()
            .filter(|r| r.1 != "ended")
            .map(|r| r.0)
            .collect();
        assert_eq!(live.len(), 1, "{:?}", self.ranges());
        live[0]
    }

    /// The (range, issue) of each `belt_dispatched`, oldest first.
    fn dispatched(&self) -> Vec<(i64, i64)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.range_id'), json_extract(payload_json, '$.issue')
                 FROM events WHERE kind = 'belt_dispatched' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn until_dispatched(&self, belt: &mut Belt, range: i64, issue: i64) {
        let start = Instant::now();
        while !self.dispatched().contains(&(range, issue)) {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: #{issue} was not dispatched in {range}: {:?}",
                self.dispatched()
            );
            self.pass(belt);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn set_run(&self, range: i64, issue: i64, status: &str) {
        self.w
            .conn()
            .execute(
                "UPDATE runs SET status = ?2 WHERE task_id = ?1",
                params![format!("r{range}-{issue}"), status],
            )
            .unwrap();
    }

    fn run_status(&self, range: i64, issue: i64) -> String {
        self.conn()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [format!("r{range}-{issue}")],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The notices to the secretary whose body holds `words`.
    fn notices(&self, words: &str) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND instr(body, ?1) > 0
                 ORDER BY id",
            )
            .unwrap();
        q.query_map([words], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn held(&self, reason: &str) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'triage_lane_held'
                   AND json_extract(payload_json, '$.reason') = ?1",
                [reason],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn config_sets(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'config_set'")
    }

    fn settings_entry(&self, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        let model = screen::model(&status, 0, &Words::new(lang));
        model["settings"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["project"] == json!(self.slug))
            .and_then(|g| {
                g["main"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["key"] == KEY)
                    .cloned()
            })
            .unwrap_or_else(|| panic!("no {KEY} entry of {} ({lang})", self.slug))
    }

    fn status_row(&self) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        status["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == KEY && s["project"] == json!(self.slug))
            .cloned()
            .unwrap_or_else(|| panic!("no {KEY} row: {}", status["settings"]))
    }
}

fn denied(r: Result<Value, DoorError>, words: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
            assert!(e.message.contains(words), "{words:?}: {e:?}");
        }
        Ok(v) => panic!("not refused: {v}"),
    }
}

/// 1. Only the person sets it; with no goal ledger `on` is held until the ledger reads.
#[test]
fn only_the_person_sets_it_and_a_missing_ledger_holds_it() {
    let org = Org::new("who");
    org.issues(&[issue(1, 1)]);
    assert_eq!(org.get(), json!("off"), "off until set");
    let before = org.config_sets();
    let r = org.config(&org.secretary, "set", KEY, Some("on"), Some(&org.slug));
    assert_eq!(r.map_err(|e| e.kind).unwrap_err(), ErrorKind::Denied);
    let r = org.config(&org.worker, "set", KEY, Some("on"), Some(&org.slug));
    assert!(r.is_err(), "a worker set it: {r:?}");
    // The door keeps `config` from the operator (Issue 1201); the handler would refuse it too.
    denied(
        org.config(&org.operator, "set", KEY, Some("on"), Some(&org.slug)),
        "the person keeps it",
    );
    for (value, project) in [("yes", Some("who")), ("on", Some("nosuch")), ("on", None)] {
        let r = org.config(&org.person, "set", KEY, Some(value), project);
        assert!(r.is_err(), "{value} {project:?}: {r:?}");
    }
    assert_eq!(org.config_sets(), before, "nothing refused was written");
    assert!(org.ranges().is_empty());

    // No goal ledger: stored, held, told once.
    let v = org.set("on");
    assert_eq!(v["value"], json!("on"), "{v}");
    assert!(
        v["held"]
            .as_str()
            .is_some_and(|h| h.contains("goal ledger")),
        "{v}"
    );
    assert_eq!(org.get(), json!("on"));
    for _ in 0..3 {
        org.fill();
    }
    assert!(org.ranges().is_empty(), "no lane without a ledger");
    assert_eq!(org.held("ledger"), 1);
    assert_eq!(org.notices("holds the triage lane").len(), 1);

    org.ledger();
    org.fill();
    let l = org.live();
    assert_eq!(org.state(l), ("active".into(), None));
}

/// 2. `on` starts one active lane with no `range approve`, and its tasks get the built-in head.
#[test]
fn on_starts_a_lane_with_the_built_in_head_and_no_approval() {
    let org = Org::new("start");
    org.ledger();
    org.issues(&[issue(1, 2), issue(2, 1)]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let v = org.set("on");
    assert!(v["held"].is_null(), "{v}");
    let setting: i64 = org.count(
        "SELECT max(id) FROM events WHERE kind = 'config_set'
           AND json_extract(payload_json, '$.key') = 'triage_lane'",
    );
    let l = org.live();
    let (at_once, approved_by, head, budget): (i64, String, String, i64) = org
        .conn()
        .query_row(
            "SELECT at_once, approved_by, brief_head, budget_tasks FROM ranges WHERE id = ?1",
            [l],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(org.state(l), ("active".into(), None));
    assert_eq!((at_once, approved_by.as_str()), (1, "person"));
    assert_eq!(budget, SETTING_LANE_BUDGET);
    let repo = "o/start";
    assert_eq!(head, setting_lane_head(repo));
    for words in [
        repo,
        "taken by the triage lane from the goal ledger's order",
        "report your design blocked before your test commit",
        "report blocked with the options and your recommendation",
        "Draft any follow-up Issue as a file in .makiba-keep/drafts/",
        "AGENTS.md or CLAUDE.md",
    ] {
        assert!(head.contains(words), "{words:?} in {head}");
    }
    assert_eq!(
        setting_lane_head("x/y").replace("x/y", repo),
        head,
        "the same head for every project"
    );
    let lane: bool = org
        .conn()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'range_proposed'
               AND json_extract(payload_json, '$.range_id') = ?1
               AND json_extract(payload_json, '$.lane') = 'triage'
               AND json_extract(payload_json, '$.setting') = ?2)",
            params![l, setting],
            |r| r.get(0),
        )
        .unwrap();
    assert!(lane, "a triage lane started under the setting");
    let approval: Value = org
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'range_approved'
               AND json_extract(payload_json, '$.range_id') = ?1",
            [l],
            |r| r.get::<_, String>(0),
        )
        .map(|p| serde_json::from_str(&p).unwrap())
        .unwrap();
    assert_eq!(approval["setting"], json!(setting), "{approval}");
    assert_eq!(approval["approved_by"], json!("person"), "{approval}");
    assert_eq!(approval["set_by"], json!("person"), "{approval}");
    assert!(approval["set_at"].is_string(), "{approval}");
    assert_eq!(
        org.count("SELECT count(*) FROM pending"),
        0,
        "nothing asked"
    );
    let started = org.notices("started triage lane");
    assert_eq!(started.len(), 1, "{started:?}");
    assert!(
        started[0].contains(&format!("started triage lane {l} of project start")),
        "{started:?}"
    );

    // The ledger's order: G1 before G2.
    org.until_dispatched(&mut belt, l, 2);
    let brief: String = org
        .conn()
        .query_row(
            "SELECT brief FROM run_launch WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            [format!("r{l}-2")],
            |r| r.get(0),
        )
        .unwrap();
    assert!(brief.starts_with(head.trim_end()), "{brief}");
    // A second `on` while the lane runs starts no other.
    org.set("on");
    org.fill();
    assert_eq!(org.live(), l);
}

/// 3. A spent budget ends the lane with no question, and the next lane follows in the same fill.
#[test]
fn a_spent_budget_restarts_the_lane_after_the_issues_it_took() {
    let org = Org::new("budget");
    org.ledger();
    let n = SETTING_LANE_BUDGET;
    let open: Vec<Value> = (1..=n + 1).map(|i| issue(i, 1)).collect();
    org.issues(&open);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    org.set("on");
    let l = org.live();
    for i in 1..=n {
        org.until_dispatched(&mut belt, l, i);
        // The task closes; its Issue stays open on the stand-in.
        org.set_run(l, i, "completed");
    }
    org.fill();
    assert_eq!(org.state(l), ("ended".into(), Some("budget_tasks".into())));
    assert_eq!(
        org.count("SELECT count(*) FROM pending"),
        0,
        "no budget stop"
    );
    let l2 = org.live();
    assert!(l2 > l);
    assert_eq!(org.state(l2), ("active".into(), None));
    let replaces: Option<i64> = org
        .conn()
        .query_row("SELECT replaces FROM ranges WHERE id = ?1", [l2], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(replaces, Some(l));
    assert_eq!(org.notices("restarted").len(), 1);
    org.until_dispatched(&mut belt, l2, n + 1);
    let again: Vec<(i64, i64)> = org
        .dispatched()
        .into_iter()
        .filter(|(r, _)| *r == l2)
        .collect();
    assert_eq!(
        again,
        vec![(l2, n + 1)],
        "none of the first lane's Issues again"
    );
}

/// 4. `off` ends the lane; its running task goes on; nothing new starts.
#[test]
fn off_ends_the_lane_and_its_task_goes_on() {
    let org = Org::new("off");
    org.ledger();
    org.issues(&[issue(1, 1), issue(2, 1)]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    org.set("on");
    let l = org.live();
    org.until_dispatched(&mut belt, l, 1);
    let status = org.run_status(l, 1);
    org.set("off");
    assert_eq!(org.get(), json!("off"));
    assert_eq!(org.state(l), ("ended".into(), Some("person".into())));
    assert_eq!(org.run_status(l, 1), status, "the task goes on");
    assert_eq!(
        org.notices(&format!("Range {l} of project off ended"))
            .len(),
        1
    );
    org.set_run(l, 1, "completed");
    for _ in 0..3 {
        org.pass(&mut belt);
        org.fill();
    }
    assert_eq!(org.dispatched(), vec![(l, 1)], "nothing new goes in");
    assert_eq!(org.ranges().len(), 1, "no lane starts");
}

/// 5. The hand path is as it was; a hand end stops the restarts until `on` is set again.
#[test]
fn the_hand_path_stays_and_a_hand_end_holds_until_on_again() {
    let org = Org::new("hand");
    org.ledger();
    org.issues(&[issue(1, 1)]);
    // With the setting off, a lane proposed by hand waits for `range approve`.
    let h = org
        .range_call(
            &org.person,
            json!({"action": "propose", "project": org.slug, "issues": [], "at_once": 1,
                   "budget_tasks": 2, "brief_head": "By hand.", "lane": "triage"}),
        )
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    org.fill();
    assert_eq!(org.state(h), ("proposed".into(), None));
    org.range_call(&org.person, json!({"action": "end", "id": h}))
        .unwrap();

    org.set("on");
    let l = org.live();
    org.set("on");
    org.range_call(
        &org.person,
        json!({"action": "end", "id": l, "reason": "enough"}),
    )
    .unwrap();
    assert_eq!(org.state(l), ("ended".into(), Some("person".into())));
    for _ in 0..3 {
        org.fill();
    }
    assert!(
        org.ranges().iter().all(|r| r.1 == "ended"),
        "a hand end holds: {:?}",
        org.ranges()
    );
    org.set("on");
    let l2 = org.live();
    assert!(l2 > l);
}

/// 6. The setting fixes the merge approval mode it was made under.
#[test]
fn the_setting_fixes_its_merge_approval_mode() {
    let org = Org::new("mode");
    org.issues(&[issue(1, 1)]);
    // Set with no ledger: held; then the mode changes; then the ledger reads.
    org.set("on");
    let now = makiba::daemon::gate::merge_approval_mode();
    let other = if now == "human" {
        "acceptance"
    } else {
        "human"
    };
    org.config(
        &org.person,
        "set",
        "merge_approval_mode",
        Some(other),
        Some(&org.slug),
    )
    .unwrap();
    org.ledger();
    for _ in 0..3 {
        org.fill();
    }
    assert!(org.ranges().is_empty(), "no lane under another mode");
    assert_eq!(org.held("mode"), 1);
    assert_eq!(
        org.notices(&format!("merge approval mode {other}")).len(),
        1
    );
    // Set again under the mode in force: the lane starts, approved under it.
    org.set("on");
    let l = org.live();
    let mode: String = org
        .conn()
        .query_row("SELECT approval_mode FROM ranges WHERE id = ?1", [l], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(mode, other);
}

/// 7. The status read and the screen show the setting, its two lines and its words.
#[test]
fn status_and_screen_show_the_setting() {
    let org = Org::new("shown");
    org.ledger();
    let row = org.status_row();
    assert_eq!((&row["value"], &row["set"]), (&json!("off"), &json!(false)));
    let e = org.settings_entry("en");
    assert_eq!(e["kind"], json!("choice"), "{e}");
    let choices = e["choices"].as_array().unwrap();
    let values: Vec<&Value> = choices.iter().map(|c| &c["value"]).collect();
    assert_eq!(values, [&json!("on"), &json!("off")]);
    for c in choices {
        let v = c["value"].as_str().unwrap();
        assert_eq!(
            c["line"],
            json!(format!("makiba config set triage_lane {v} --project shown"))
        );
        assert_eq!(c["loosens"], json!(v == "on"), "{c}");
        assert_eq!(c["confirm_words"].is_string(), v == "on", "{c}");
    }
    let j = org.settings_entry("ja");
    for (en, ja) in [
        (&e["name"], &j["name"]),
        (&e["does"], &j["does"]),
        (&e["choices"][0]["words"], &j["choices"][0]["words"]),
        (&e["choices"][1]["words"], &j["choices"][1]["words"]),
        (
            &e["choices"][0]["confirm_words"],
            &j["choices"][0]["confirm_words"],
        ),
    ] {
        let (en, ja) = (en.as_str().unwrap(), ja.as_str().unwrap());
        assert_ne!(en, ja, "a Japanese row of {en:?}");
        for w in [en, ja] {
            assert!(!w.starts_with("setting"), "a missing row: {w}");
        }
    }

    // The screen's line, as the person runs it.
    let line = e["choices"][0]["line"].as_str().unwrap().to_string();
    let words: Vec<&str> = line.split(' ').collect();
    assert_eq!(words[..4], ["makiba", "config", "set", KEY]);
    org.set(words[4]);
    let row = org.status_row();
    assert_eq!((&row["value"], &row["set"]), (&json!("on"), &json!(true)));
    assert_eq!(org.settings_entry("en")["choices"][0]["now"], json!(true));
}
