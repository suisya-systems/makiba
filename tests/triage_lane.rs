//! Issue 1430, slice 1: a triage lane. The person turns on, with their own key, a range of a kind
//! of its own: beside the project's ordinary range, with one worker on top of
//! `max_concurrent_workers`, taking by itself, unseen, only the Issues that serve a clause of the
//! project's goal ledger, in the ledger's order, and none that must not go in unseen.
//!
//! 1. A lane and an ordinary range sit side by side: each approval replaces only its own kind, and
//!    a `replaces` across kinds is refused before anything is written.
//! 2. With `max_concurrent_workers` 1, an ordinary range and a lane each get a task; the dispatcher
//!    launches both; the lane's run is in neither the ordinary count nor the triage's free
//!    workers. A lane approved after one ended by hand waits for that one's task.
//! 3. A lane whose task stops for the person takes its next candidate; its budget counts every
//!    task it dispatched, follow-ups too; it ends `scan_error` as a range does.
//! 4. An idle lane is not used up: it stays active and takes what comes later.
//! 5. Only the person proposes a lane: not the secretary, not the operator.
//! 6. The goal ledger: none, or one that cannot be read, refuses a lane; a lane admits only what
//!    names a clause of the ledger, by the ledger's order; it follows the ledger as it stands.
//! 7. The four rules of what must not go in unseen.
//! 8. `at_once` is 1.
//! 9. What the person sees: `ranges[].lane`, the tool's schema, and the approval preview.
//!
//! No daemon runs but in 9's schema check: each test opens a state of its own with a project of
//! its own (GitHub `o/<slug>`), the person's, the operator's and the secretary's keys, and a door
//! on the stand-in base. The read is the belt's own pass with `gh` a stand-in script answering
//! from files, so no test reaches the network. `max_concurrent_workers` is 1 in every test.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt, read_ranges};
use makiba::daemon::dispatch::{self, Dispatch};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(60);
const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const SECRETARY_KEY: &str = "5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5";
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

/// An open Issue of the stand-in: `clause` its `Goal clause` section, `extra` more lines.
fn issue(n: i64, clause: Option<u32>, extra: &str, labels: &[&str]) -> Value {
    let mut body = format!("Do {n}.\n{extra}\n");
    if let Some(c) = clause {
        body.push_str(&format!(
            "\n## Goal clause\n\n- G{c} the clause it serves\n"
        ));
    }
    let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
    json!({"number": n, "title": format!("Issue {n}"), "body": body, "labels": labels,
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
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
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let org = Org {
            tmp,
            db,
            slug: slug.into(),
            w,
            door,
            person,
            operator,
            secretary,
        };
        org.issues(&[]);
        let _ = std::fs::remove_file(org.ledger_path());
        org
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The open Issues the stand-in answers for the project.
    fn issues(&self, open: &[Value]) {
        let dir = init().join(format!("answers/o_{}", self.slug));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("issue-open.json"), json!(open).to_string()).unwrap();
    }

    fn ledger_path(&self) -> PathBuf {
        init().join(format!("goals/o/{}.md", self.slug))
    }

    /// The project's goal ledger: `Some(text)` placed, `None` removed.
    fn ledger(&self, text: Option<&str>) {
        match text {
            Some(t) => std::fs::write(self.ledger_path(), t).unwrap(),
            None => std::fs::remove_file(self.ledger_path()).unwrap(),
        }
    }

    fn call(&self, key: &str, args: Value) -> Result<Value, DoorError> {
        self.door.handle(Some(key), "range", args, None, true)
    }

    /// A proposal by `key`: `lane` makes it a triage lane. Its id.
    fn propose(&self, key: &str, issues: &[i64], budget: i64, lane: bool) -> i64 {
        let mut args = json!({"action": "propose", "project": self.slug, "issues": issues,
                              "at_once": 1, "budget_tasks": budget,
                              "brief_head": "The brief head."});
        if lane {
            args["lane"] = json!("triage");
        }
        self.call(key, args)
            .unwrap_or_else(|e| panic!("propose {issues:?} (lane {lane}): {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    fn lane(&self, issues: &[i64], budget: i64) -> i64 {
        self.propose(&self.person, issues, budget, true)
    }

    fn ordinary(&self, issues: &[i64], budget: i64) -> i64 {
        self.propose(&self.secretary, issues, budget, false)
    }

    /// The person approves range `id` on its newest complete read. The answer.
    fn approve(&self, belt: &mut Belt, id: i64) -> Value {
        let read = self.read(belt, id, 0);
        let v = self
            .call(
                &self.person,
                json!({"action": "approve", "id": id, "read": read,
                       "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
            )
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"));
        assert_eq!(v["status"], json!("active"), "{v}");
        v
    }

    /// The id of range `id`'s newest complete read newer than event `after`, if any.
    fn read_after(&self, id: i64, after: i64) -> Option<i64> {
        self.conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?2
                   AND json_extract(payload_json, '$.range_id') = ?1
                   AND json_extract(payload_json, '$.complete') = 1",
                params![id, after],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// One pass of the belt (its reads, its fill).
    fn pass(&self, belt: &mut Belt) {
        self.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    /// The belt's passes run until range `id` has a complete read newer than event `after`.
    fn read(&self, belt: &mut Belt, id: i64, after: i64) -> i64 {
        let start = Instant::now();
        loop {
            self.pass(belt);
            if let Some(read) = self.read_after(id, after) {
                return read;
            }
            assert!(start.elapsed() < WAIT, "watchdog: range {id} was not read");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The belt's passes run until `(range, issue)` is dispatched.
    fn until_dispatched(&self, belt: &mut Belt, range: i64, issue: i64) {
        let start = Instant::now();
        while !self.dispatched().contains(&(range, issue)) {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: #{issue} was not dispatched in {range}: {:?}, {}",
                self.dispatched(),
                self.range(range)
            );
            self.pass(belt);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// One fill, as the belt's pass runs it.
    fn fill(&self) {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    fn newest(&self) -> i64 {
        self.conn()
            .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    fn range(&self, id: i64) -> Value {
        read_ranges(&self.conn())
            .unwrap()
            .into_iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("range {id} not listed"))
    }

    fn state(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn ranges(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM ranges", [], |r| r.get(0))
            .unwrap()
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

    /// The task of `range` for `issue` stops for the person: an escalated pending entry.
    fn stop_for_person(&self, range: i64, issue: i64) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'May I?', 'escalated')",
                [format!("r{range}-{issue}")],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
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

    /// Range `id`'s candidates: (issue, admitted, left out why), in the read's order.
    fn candidates(&self, id: i64) -> Vec<(i64, bool, Option<String>)> {
        self.range(id)["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["issue"].as_i64().unwrap(),
                    c["admitted"] == json!(true),
                    c["left_out_why"].as_str().map(str::to_string),
                )
            })
            .collect()
    }

    /// `makiba range approve <id>` in the person's shell with stdin closed: the preview it prints.
    fn preview(&self, id: i64) -> String {
        let root = self.tmp.path();
        let out = Command::new(MAKIBA)
            .env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root)
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env_remove("MAKIBA_DOOR")
            .env_remove("MAKIBA_PERSON_KEY")
            .args(["range", "approve", &id.to_string()])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

fn denied(r: Result<Value, DoorError>, words: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
            assert!(e.message.contains(words), "{e:?}");
        }
        Ok(v) => panic!("not refused: {v}"),
    }
}

fn refused(r: Result<Value, DoorError>, words: &str) -> DoorError {
    match r {
        Err(e) => {
            assert!(e.message.contains(words), "{words:?}: {e:?}");
            e
        }
        Ok(v) => panic!("not refused ({words}): {v}"),
    }
}

/// 1. Side by side: each approval replaces only its own kind; a `replaces` across kinds is
///    refused before anything is written, and the range it names is as it was.
#[test]
fn a_lane_and_an_ordinary_range_replace_only_their_own_kind() {
    let org = Org::new("side");
    org.ledger(Some(LEDGER));
    // Issue 1776: a read that admits no Issue is not approved, so the ordinary ranges' Issues are
    // open.
    org.issues(&[
        issue(50, None, "", &[]),
        issue(51, None, "", &[]),
        issue(52, None, "", &[]),
    ]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let r = org.ordinary(&[50], 1);
    org.approve(&mut belt, r);
    let l = org.lane(&[60], 1);
    let v = org.approve(&mut belt, l);
    assert_eq!(v["replaced"], json!([]), "the lane ends no range: {v}");
    assert_eq!(org.state(r).0, "active", "R stays active beside the lane");

    let r2 = org.ordinary(&[51], 1);
    let v = org.approve(&mut belt, r2);
    assert_eq!(v["replaced"], json!([r]), "R2 replaces R only: {v}");
    assert_eq!(org.state(l).0, "active");
    let l2 = org.lane(&[61], 1);
    let v = org.approve(&mut belt, l2);
    assert_eq!(v["replaced"], json!([l]), "L2 replaces L only: {v}");
    assert_eq!(org.state(r2).0, "active");

    // A `replaces` across kinds, on an active range and on a draft of each kind.
    let rd = org.ordinary(&[52], 1);
    let ld = org.lane(&[62], 1);
    let before = org.ranges();
    for (key, lane, target, words) in [
        (
            &org.secretary,
            false,
            l2,
            "is a triage lane; only a triage lane replaces it",
        ),
        (
            &org.secretary,
            false,
            ld,
            "is a triage lane; only a triage lane replaces it",
        ),
        (
            &org.person,
            false,
            l2,
            "is a triage lane; only a triage lane replaces it",
        ),
        (
            &org.person,
            true,
            r2,
            "is not a triage lane; a triage lane replaces only a triage lane",
        ),
        (
            &org.person,
            true,
            rd,
            "is not a triage lane; a triage lane replaces only a triage lane",
        ),
        (
            &org.person,
            false,
            ld,
            "is a triage lane; only a triage lane replaces it",
        ),
    ] {
        let state = org.state(target);
        let mut args = json!({"action": "propose", "project": org.slug, "issues": [70],
                              "at_once": 1, "budget_tasks": 1, "brief_head": "b",
                              "replaces": target});
        if lane {
            args["lane"] = json!("triage");
        }
        refused(org.call(key, args), &format!("range {target} {words}"));
        assert_eq!(org.state(target), state, "range {target} is as it was");
    }
    assert_eq!(org.ranges(), before, "no refused proposal wrote a range");
}

/// 2. One worker on top of `max_concurrent_workers` (1 here).
#[test]
fn a_lane_works_one_worker_on_top_of_max_concurrent_workers() {
    let org = Org::new("plus");
    org.ledger(Some(LEDGER));
    org.issues(&[
        issue(1, None, "", &[]),
        issue(2, None, "", &[]),
        issue(3, Some(1), "", &[]),
        issue(4, Some(1), "", &[]),
    ]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let r = org.ordinary(&[1, 2], 5);
    org.approve(&mut belt, r);
    let l = org.lane(&[3, 4], 5);
    org.approve(&mut belt, l);
    org.until_dispatched(&mut belt, r, 1);
    org.until_dispatched(&mut belt, l, 3);
    // Both counts are full now: a read after these dispatches, then a fill, takes no more.
    let since = org.newest();
    org.read(&mut belt, l, since);
    org.read(&mut belt, r, since);
    org.fill();
    let mut all = org.dispatched();
    all.sort();
    let mut want = vec![(r, 1), (l, 3)];
    want.sort();
    assert_eq!(all, want, "one task of each; R's #2 and L's #4 are held");

    // The dispatcher launches both: the lane's run is not in the count of 1.
    let taken = Dispatch::new(1).pass(&org.w).unwrap();
    assert_eq!(taken.len(), 2, "both launched: {taken:?}");
    assert_eq!(dispatch::busy(&org.w).unwrap(), 1, "R's run alone counts");
    let rr = org.range(r);
    assert_eq!(rr["slots"]["busy"], json!(1), "{rr}");
    let lr = org.range(l);
    assert_eq!(lr["slots"]["busy"], json!(1), "{lr}");
    assert_eq!(
        lr["slots"]["in_range"],
        json!(1),
        "the lane's own count: {lr}"
    );
    let four = lr["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["issue"] == json!(4))
        .cloned()
        .unwrap_or_else(|| panic!("no #4 in {lr}"));
    assert_eq!(four["why"], json!("at_once"), "{four}");
    let two = rr["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["issue"] == json!(2))
        .cloned()
        .unwrap();
    assert_eq!(two["why"], json!("at_once"), "{two}");

    // The person ends the lane by hand; its task goes on, and a new lane waits for it.
    org.call(
        &org.person,
        json!({"action": "end", "id": l, "reason": "enough"}),
    )
    .unwrap();
    let l2 = org.lane(&[4], 5);
    org.approve(&mut belt, l2);
    let since = org.newest();
    org.read(&mut belt, l2, since);
    org.fill();
    assert!(
        !org.dispatched().contains(&(l2, 4)),
        "L2 waits for L's task: {:?}",
        org.dispatched()
    );
    org.set_run(l, 3, "completed");
    org.until_dispatched(&mut belt, l2, 4);
}

/// 3. A stopped task frees the lane; the budget counts every task; `scan_error` ends it.
#[test]
fn a_lane_whose_task_stops_takes_the_next_and_spends_its_budget() {
    let org = Org::new("stops");
    org.ledger(Some(LEDGER));
    org.issues(&[
        issue(1, Some(1), "", &[]),
        issue(2, Some(1), "", &[]),
        issue(3, Some(1), "", &[]),
    ]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let l = org.lane(&[], 2);
    org.approve(&mut belt, l);
    org.until_dispatched(&mut belt, l, 1);
    let first = org.stop_for_person(l, 1);
    org.until_dispatched(&mut belt, l, 2);
    org.stop_for_person(l, 2);
    let since = org.newest();
    org.read(&mut belt, l, since);
    org.fill();
    org.fill();
    assert!(!org.dispatched().contains(&(l, 3)), "the budget is spent");
    let stops: i64 = org
        .conn()
        .query_row(
            "SELECT count(*) FROM pending WHERE json_extract(context_json, '$.range_id') = ?1
               AND json_extract(context_json, '$.stop_line') = 'budget'",
            [l],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stops, 1, "the budget stop is written once");
    assert_eq!(org.state(l).0, "active");
    assert_eq!(org.range(l)["slots"]["in_range"], json!(0));
    org.w
        .conn()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'yes' WHERE id = ?1",
            [first],
        )
        .unwrap();
    assert_eq!(
        org.range(l)["slots"]["in_range"],
        json!(1),
        "an answered stop counts again"
    );

    // A follow-up dispatched inside counts toward a lane's budget, not an ordinary range's.
    let r = org.ordinary(&[1], 2);
    for (range, n) in [(l, 7), (r, 8)] {
        let task = format!("r{range}-{n}");
        org.w
            .upsert_run(&RunUpsert {
                task_id: &task,
                project_slug: &org.slug,
                title: Some("A follow-up"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        org.w
            .conn()
            .execute(
                "UPDATE runs SET range_id = ?2 WHERE task_id = ?1",
                params![task, range],
            )
            .unwrap();
        org.w
            .append_event(&NewEvent {
                kind: "belt_dispatched",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": range, "issue": n, "task_id": task,
                                      "follow_up": true})),
                run_task_id: Some(&task),
                ..Default::default()
            })
            .unwrap();
    }
    assert_eq!(
        org.range(l)["used"]["counted"],
        json!(3),
        "{}",
        org.range(l)
    );
    assert_eq!(
        org.range(r)["used"]["counted"],
        json!(0),
        "{}",
        org.range(r)
    );

    // A project with no GitHub repository ends the lane `scan_error`, as a range.
    org.w
        .conn()
        .execute(
            "UPDATE projects SET origin_url = NULL WHERE slug = ?1",
            [&org.slug],
        )
        .unwrap();
    let start = Instant::now();
    while org.state(l).0 != "ended" {
        assert!(start.elapsed() < WAIT, "watchdog: {}", org.range(l));
        org.pass(&mut belt);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(org.state(l), ("ended".into(), Some("scan_error".into())));
}

/// 4. An idle lane stays active, and takes what comes later.
#[test]
fn an_idle_lane_stays_active_and_dispatches_later() {
    let org = Org::new("idle");
    org.ledger(Some(LEDGER));
    org.issues(&[issue(9, None, "", &[])]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let l = org.lane(&[], 3);
    org.approve(&mut belt, l);
    let first = org.read(&mut belt, l, org.newest());
    org.read(&mut belt, l, first);
    org.fill();
    assert_eq!(org.state(l), ("active".into(), None), "not used up");
    org.issues(&[issue(9, Some(2), "", &[])]);
    org.until_dispatched(&mut belt, l, 9);
}

/// 5. Only the person proposes a lane, with the person key.
#[test]
fn only_the_person_proposes_a_lane() {
    let org = Org::new("who");
    org.ledger(Some(LEDGER));
    let lane = |key: &str| {
        org.call(
            key,
            json!({"action": "propose", "project": org.slug, "issues": [], "at_once": 1,
                   "budget_tasks": 1, "brief_head": "b", "lane": "triage"}),
        )
    };
    let before = org.ranges();
    denied(
        lane(&org.secretary),
        "only the person proposes a triage lane, with the person key",
    );
    denied(
        lane(&org.operator),
        "only the person proposes a triage lane, with the person key",
    );
    assert_eq!(org.ranges(), before, "nothing was written");
    org.propose(&org.operator, &[1], 1, false);
    let l = lane(&org.person).unwrap()["id"].as_i64().unwrap();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    org.approve(&mut belt, l);
    org.call(&org.secretary, json!({"action": "pause", "id": l}))
        .unwrap();
    denied(
        org.call(&org.secretary, json!({"action": "resume", "id": l})),
        "only the person may resume a range",
    );
    org.call(&org.secretary, json!({"action": "end", "id": l}))
        .unwrap();
    assert_eq!(org.state(l).0, "ended");
}

/// 6. The goal ledger is the lane's scope and order.
#[test]
fn a_lane_works_toward_the_goal_ledger() {
    let org = Org::new("goals");
    let lane = || {
        org.call(
            &org.person,
            json!({"action": "propose", "project": org.slug, "issues": [], "at_once": 1,
                   "budget_tasks": 5, "brief_head": "b", "lane": "triage"}),
        )
    };
    refused(
        lane(),
        "a triage lane works toward the project's goal ledger, and o/goals has none: place one first (makiba goal place)",
    );
    org.ledger(Some("## G1\n"));
    refused(
        lane(),
        "a triage lane works toward the project's goal ledger, and o/goals's cannot be read: ",
    );
    org.ledger(Some(LEDGER));
    org.issues(&[
        issue(5, Some(2), "", &[]),
        issue(9, Some(1), "", &[]),
        issue(3, None, "", &[]),
        issue(4, Some(7), "", &[]),
    ]);
    let l = lane().unwrap()["id"].as_i64().unwrap();
    let r = org.ordinary(&[5, 9, 3, 4], 5);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    org.read(&mut belt, l, 0);
    org.read(&mut belt, r, 0);
    let c = org.candidates(l);
    let admitted: Vec<i64> = c.iter().filter(|c| c.1).map(|c| c.0).collect();
    assert_eq!(admitted, vec![9, 5], "the ledger's order: {c:?}");
    assert!(
        c.contains(&(3, false, Some("lane (no goal clause)".into()))),
        "{c:?}"
    );
    assert!(
        c.contains(&(4, false, Some("lane (G7 not in the goal ledger)".into()))),
        "{c:?}"
    );
    let o = org.candidates(r);
    assert!(
        o.iter().all(|c| c.1),
        "an ordinary range admits all four: {o:?}"
    );

    let preview = org.preview(l);
    assert!(
        preview.contains("works toward: G1 Ship small; G2 Keep it safe"),
        "{preview}"
    );

    // The ledger gone after the approval: nothing goes in, the lane waits; placed again, it takes.
    org.approve(&mut belt, l);
    org.ledger(None);
    let since = org.newest();
    org.read(&mut belt, l, since);
    org.fill();
    let c = org.candidates(l);
    assert!(
        c.iter()
            .all(|c| !c.1 && c.2.as_deref() == Some("lane (goal ledger: none)")),
        "{c:?}"
    );
    assert!(org.dispatched().is_empty(), "{:?}", org.dispatched());
    assert_eq!(org.state(l).0, "active");
    org.ledger(Some(LEDGER));
    org.until_dispatched(&mut belt, l, 9);
}

/// 7. What must not go in unseen stays out of a lane, each with its reason.
#[test]
fn a_lane_leaves_out_what_must_not_go_in_unseen() {
    let org = Org::new("rules");
    org.ledger(Some(LEDGER));
    org.issues(&[
        issue(11, Some(1), "Test only: the owner decides", &[]),
        issue(12, Some(1), "Triage: backlog", &[]),
        issue(13, Some(1), "", &["backlog"]),
        issue(14, Some(1), "Stop line: merge-gate", &[]),
        issue(15, Some(1), "Needs host: evil.example.com", &[]),
        issue(16, Some(1), "", &[]),
    ]);
    let l = org.lane(&[], 5);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    org.read(&mut belt, l, 0);
    let c = org.candidates(l);
    for (n, why) in [
        (11, "lane (test only)"),
        (12, "lane (backlog)"),
        (13, "lane (backlog)"),
        (14, "lane (ask: stop line merge-gate)"),
        (15, "lane (ask: needs host evil.example.com)"),
    ] {
        assert!(c.contains(&(n, false, Some(why.into()))), "#{n}: {c:?}");
    }
    assert!(c.contains(&(16, true, None)), "{c:?}");
}

/// 8. A lane has `at_once` 1.
#[test]
fn a_lane_has_at_once_one() {
    let org = Org::new("once");
    org.ledger(Some(LEDGER));
    let e = refused(
        org.call(
            &org.person,
            json!({"action": "propose", "project": org.slug, "issues": [], "at_once": 2,
                   "budget_tasks": 1, "brief_head": "b", "lane": "triage"}),
        ),
        "a triage lane has at_once 1",
    );
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert_eq!(org.ranges(), 0);
    org.lane(&[], 1);
}

/// Nine (Issue 2397): an Issue whose line `Needs the person: <what>` stands is taken by no lane
/// and no range, and the lane dispatches the next one in the ledger's order; with the line
/// removed, it is taken in its order.
#[test]
fn a_lane_and_a_range_do_not_take_an_issue_that_needs_the_person() {
    const WHAT: &str = "a capture made on the host, with a comma";
    let org = Org::new("person");
    org.ledger(Some(LEDGER));
    let line = format!("Needs the person: {WHAT}");
    org.issues(&[
        issue(1, Some(1), &line, &[]),
        issue(2, Some(1), "", &[]),
        issue(3, Some(2), "", &[]),
    ]);
    let why = format!("needs the person: {WHAT}");
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let l = org.lane(&[], 5);
    org.approve(&mut belt, l);
    org.until_dispatched(&mut belt, l, 2);
    assert!(
        !org.dispatched().contains(&(l, 1)),
        "{:?}",
        org.dispatched()
    );
    let c = org.candidates(l);
    assert!(c.contains(&(1, false, Some(why.clone()))), "{c:?}");
    assert!(c.contains(&(3, true, None)), "{c:?}");

    // An ordinary range that lists it leaves it out as well.
    let r = org.ordinary(&[1, 3], 5);
    org.read(&mut belt, r, 0);
    let o = org.candidates(r);
    assert!(o.contains(&(1, false, Some(why))), "{o:?}");
    assert!(o.contains(&(3, true, None)), "{o:?}");

    // The line removed once the input is handed over: the next read admits it in its order.
    org.issues(&[
        issue(1, Some(1), "", &[]),
        issue(2, Some(1), "", &[]),
        issue(3, Some(2), "", &[]),
    ]);
    // A read already under way with the old text may finish after this point: read again until
    // the lane's candidates show the new one (a hang watchdog only).
    let start = Instant::now();
    loop {
        let since = org.newest();
        org.read(&mut belt, l, since);
        let c = org.candidates(l);
        if c.contains(&(1, true, None)) {
            break;
        }
        assert!(start.elapsed() < WAIT, "watchdog: {c:?}");
    }
}

/// The daemon, stopped when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The `range` tool as the secretary's `tools/list` shows it, from the real binary.
fn range_tool() -> Value {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // not an executable: the run folder, kept to its owner
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('secretary', 'secretary', ?1)",
            [makiba::daemon::door::sha256_hex(SECRETARY_KEY)],
        )
        .unwrap();
    drop(w);
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            .env("MAKIBA_DOOR", "none");
        for v in [
            "MAKIBA_PERSON_KEY",
            "MAKIBA_SHARE_DIR",
            "MAKIBA_WORKERS_DIR",
            "MAKIBA_DOCS_DIR",
        ] {
            c.env_remove(v);
        }
    });
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut d = Daemon(child);
    let port = door_port(&log, &mut d.0);
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {}}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {SECRETARY_KEY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let r: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"));
    r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list: {r}"))
        .iter()
        .find(|t| t["name"] == "range")
        .cloned()
        .unwrap_or_else(|| panic!("no range tool: {r}"))
}

/// The port makibad's standard error says its agents' door listens on.
fn door_port(log: &Path, child: &mut Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .lines()
            .find_map(|l| l.strip_prefix(SAID))
            .and_then(|p| p.trim().parse().ok())
        {
            return port;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) without naming its port: {text}");
        }
        assert!(Instant::now() < until, "watchdog: no port: {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 9. What the person and the secretary see.
#[test]
fn the_lane_is_shown_on_the_read_surface_the_tool_and_the_preview() {
    let tool = range_tool();
    assert_eq!(
        tool["inputSchema"]["properties"]["lane"],
        json!({"type": "string", "enum": ["triage"]}),
        "{tool}"
    );

    let org = Org::new("seen");
    org.ledger(Some(LEDGER));
    // Issue 1776: a read that admits no Issue is not approved, so #1 is open.
    org.issues(&[issue(1, None, "", &[])]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let r = org.ordinary(&[1], 1);
    org.approve(&mut belt, r);
    let l = org.lane(&[2], 1);
    org.read(&mut belt, l, 0);
    assert_eq!(org.range(l)["lane"], json!("triage"));
    assert_eq!(org.range(r)["lane"], Value::Null);
    let p = org.preview(l);
    for line in [
        "lane: triage (beside the project's range; one worker on top of max_concurrent_workers 1)",
        "works toward: G1 Ship small; G2 Keep it safe",
        "On approval: no other range of the project changes",
    ] {
        assert!(p.contains(line), "{line:?} in:\n{p}");
    }
    org.approve(&mut belt, l);
    let l2 = org.lane(&[3], 1);
    org.read(&mut belt, l2, 0);
    let p = org.preview(l2);
    assert!(
        p.contains(&format!(
            "On approval: range {l} (active) ends as replaced; its running tasks go on to their own end\n"
        )),
        "{p}"
    );
    let r2 = org.ordinary(&[4], 1);
    org.read(&mut belt, r2, 0);
    let p = org.preview(r2);
    assert!(
        p.contains(&format!(
            "On approval: range {r} (active) ends as replaced; its running tasks go on to their own end\n"
        )),
        "{p}"
    );
    assert!(!p.contains("lane: triage"), "{p}");
}
