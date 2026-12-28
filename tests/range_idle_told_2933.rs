//! Issue 2933: an active range in which nothing starts and nothing runs is told to the secretary
//! once, with each Issue's reason, and later put to the person once.
//!
//! 1. The secretary is told after the first time and the person asked after the second, each once,
//!    also over a restart in between; more Issues under a told reason tell nobody again, a new
//!    reason does.
//! 2. A range that waits only for a free place, or whose task waits for the grant of the full
//!    suite, tells nobody; nor does the time a task dispatched by hand has one of its Issues.
//! 3. A start, the end and a pause of the range take the entry away.
//! 4. A project the triage scan asks about itself (Issue 2399) is not asked about twice.
//! 5. Both times are settings.
//!
//! The belt's pass and the door run in this process and `gh` is a stand-in that answers from
//! files. No test waits for time to pass: `Org::later` moves every recorded time back.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(60);
const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n";

/// `gh issue|pr list`: the file `<what>-<state>.json` of the repository's folder, else `[]`;
/// `gh issue|pr view <n>`: the file `<what>-<n>.json`, else a failure.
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
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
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

fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in [
            "answers", "goals/o", "repos", "workers", "docs", "share", "config",
        ] {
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_DOOR", "none");
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// An open Issue of the stand-in that serves the clause, with `extra` lines in its body.
fn issue(n: i64, extra: &str) -> Value {
    let body = format!("Do {n}.\n\n{extra}\n\n## Goal clause\n\n- G1 the clause it serves\n");
    json!({"number": n, "title": format!("Issue {n}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    belt: Belt,
    person: String,
    /// What the triage scan finds of the project.
    starved: bool,
}

impl Org {
    fn new(slug: &str, open: &[Value]) -> Org {
        let root = init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        std::fs::write(root.join(format!("goals/o/{slug}.md")), LEDGER).unwrap();
        let belt = Belt::from_env(tmp.path().join("clones"));
        let org = Org {
            tmp,
            db,
            slug: slug.into(),
            w,
            door,
            belt,
            person,
            starved: false,
        };
        org.issues(open);
        org
    }

    /// The project's open Issues from now on.
    fn issues(&self, open: &[Value]) {
        let dir = init().join(format!("answers/o_{}", self.slug));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("issue-open.json"), json!(open).to_string()).unwrap();
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn ok(&self, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(&self.person), verb, args.clone(), None, false)
            .unwrap_or_else(|e| panic!("{verb} {args}: {e:?}"))
    }

    /// One pass as makibad makes it: in no transaction of the caller's, so that a pass that writes
    /// runs twice (`StateWriter::transaction_read_first`).
    fn pass(&mut self) {
        self.belt
            .pass(&self.w)
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    /// Passes until range `id` has `n` more reads, also failed ones, and one pass after them.
    fn reads(&mut self, id: i64, n: i64) -> i64 {
        let count = |o: &Org| -> (i64, i64) {
            o.conn()
                .query_row(
                    "SELECT count(*), coalesce(max(id), 0) FROM events WHERE kind = 'range_read'
                       AND json_extract(payload_json, '$.range_id') = ?1",
                    [id],
                    |r| r.try_into(),
                )
                .unwrap()
        };
        let (before, start) = (count(self).0, Instant::now());
        while count(self).0 < before + n {
            assert!(start.elapsed() < WAIT, "watchdog: range {id} was not read");
            self.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
        self.pass();
        count(self).1
    }

    /// An approved range that is read: a triage lane, or one of the Issues `issues`.
    fn active(&mut self, issues: &[i64]) -> i64 {
        let mut args = json!({"action": "propose", "project": self.slug, "issues": issues,
                              "at_once": 1, "budget_tasks": 5, "brief_head": "The brief head."});
        if issues.is_empty() {
            args["lane"] = json!("triage");
        }
        let id = self.ok("range", args)["id"].as_i64().unwrap();
        let read = self.reads(id, 1);
        self.ok(
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        );
        self.reads(id, 2);
        id
    }

    /// `minutes` pass, with a triage scan as makibad makes one each half hour. Then range `id` is
    /// read again.
    fn later(&mut self, id: i64, minutes: i64) {
        self.scanned();
        self.unscanned_later(id, minutes);
    }

    /// A triage scan of all closes so far, which finds the project starved or not (`starved`).
    fn scanned(&self) {
        let starved: &[&str] = if self.starved { &[&self.slug] } else { &[] };
        let through: Option<i64> = self
            .conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'run_closed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        self.w
            .append_event(&NewEvent {
                kind: "work_discovery_scanned",
                actor: Some("makibad"),
                payload: Some(&json!({"starved": starved, "through_close_id": through})),
                ..Default::default()
            })
            .unwrap();
    }

    /// `later` with no scan: every recorded time is `minutes` older.
    fn unscanned_later(&mut self, id: i64, minutes: i64) {
        self.w
            .conn()
            .execute(
                "UPDATE events SET occurred_at =
                   strftime('%Y-%m-%dT%H:%M:%fZ', occurred_at, ?1)",
                [format!("-{minutes} minutes")],
            )
            .unwrap();
        self.reads(id, 2);
    }

    /// makibad ends and starts again on the same records.
    fn restart(&mut self) {
        self.belt = Belt::from_env(self.tmp.path().join("clones"));
        self.w
            .append_event(&NewEvent {
                kind: "dispatcher_started",
                actor: Some("makibad"),
                payload: Some(&json!({"pid": 1})),
                ..Default::default()
            })
            .unwrap();
    }

    /// The notices to the secretary that a range stands still.
    fn told(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary'
                   AND instr(body, 'stands still') > 0 ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// How many notices about a range that stands still wait for the secretary to take them.
    fn to_deliver(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM event_deliveries d
                 JOIN messages m ON m.event_id = d.source_event_id
                 WHERE d.status = 'pending' AND m.recipient = 'secretary'
                   AND (instr(m.body, 'stands still') > 0 OR instr(m.body, 'line idle') > 0)",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The status of each entry that asks the person about a range that stands still.
    fn asked(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT status FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'idle' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// A run of the project `slug` that no range started, on the Issues `refs`.
    fn by_hand(&self, task: &str, slug: &str, refs: &[&str]) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: slug,
                status: Some("in_use"),
                issue_refs: Some(refs),
                ..Default::default()
            })
            .unwrap();
    }

    fn set_run(&self, task: &str, status: &str) {
        let n = self
            .w
            .conn()
            .execute(
                "UPDATE runs SET status = ?2 WHERE task_id = ?1",
                params![task, status],
            )
            .unwrap();
        assert_eq!(n, 1, "{task}");
    }

    /// Passes until task `r<range>-<issue>` is there.
    fn started(&mut self, range: i64, issue: i64) -> String {
        let (task, start) = (format!("r{range}-{issue}"), Instant::now());
        loop {
            let there: bool = self
                .conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM runs WHERE task_id = ?1)",
                    [&task],
                    |r| r.get(0),
                )
                .unwrap();
            if there {
                return task;
            }
            assert!(start.elapsed() < WAIT, "watchdog: {task} was not started");
            self.pass();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The screen's text in `lang`.
    fn screen(&self, lang: &str) -> String {
        let status = makiba::status_local::read(&self.db).unwrap();
        screen::model(&status, 0, &Words::new(lang)).to_string()
    }

    /// A range of the Issues `open` told to the secretary and put to the person.
    fn asked_about(slug: &str, open: &[Value]) -> (Org, i64) {
        let mut org = Org::new(slug, open);
        let id = org.active(&[]);
        org.later(id, 61);
        org.later(id, 181);
        assert_eq!(org.asked(), ["escalated"], "{:?}", org.told());
        (org, id)
    }
}

/// 1. Each once, in order, with the reasons; a restart in between changes nothing.
#[test]
fn an_idle_range_tells_the_secretary_once_and_the_person_once() {
    let mut org = Org::new(
        "once",
        &[
            issue(1, "Triage: backlog"),
            issue(2, "Triage: backlog"),
            issue(3, "Stop line: irreversible"),
        ],
    );
    let id = org.active(&[]);
    org.later(id, 50);
    assert!(org.told().is_empty(), "before the first time");
    org.restart();
    org.later(id, 11);
    let told = org.told();
    assert_eq!(told.len(), 1, "the time goes on over a restart: {told:?}");
    for words in [
        format!("Range {id} of project once stands still"),
        "idle for 1 h 1 min".into(),
        "lane (backlog): #1, #2".into(),
        "lane (ask: stop line irreversible): #3".into(),
    ] {
        assert!(told[0].contains(&words), "{words:?} in {}", told[0]);
    }
    assert!(org.asked().is_empty(), "before the second time");

    org.later(id, 170);
    org.restart();
    org.reads(id, 2);
    assert!(org.asked().is_empty(), "before the second time");
    org.later(id, 11);
    assert_eq!(org.asked(), ["escalated"]);
    let en = org.screen("en");
    for words in [
        &format!("Approved work #{id} of project once has started no task since "),
        "Set aside for later: #1, #2. Waiting for a decision from you: #3.",
    ] {
        assert!(en.contains(words), "{words:?} in {en}");
    }
    let ja = org.screen("ja");
    for words in [
        "\u{5f8c}\u{56de}\u{3057}\u{306b}\u{3057}\u{3066}\u{3042}\u{308a}\u{307e}\u{3059}: #1, #2",
        "\u{3042}\u{306a}\u{305f}\u{306e}\u{5224}\u{65ad}\u{3092}\u{5f85}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}: #3",
    ] {
        assert!(ja.contains(words), "{words:?} in {ja}");
    }

    org.restart();
    org.later(id, 1000);
    assert_eq!((org.told().len(), org.asked().len()), (1, 1), "each once");
    org.issues(&[
        issue(2, "Triage: backlog"),
        issue(3, "Stop line: irreversible"),
        issue(4, "Triage: backlog"),
    ]);
    org.later(id, 1000);
    assert_eq!(
        (org.told().len(), org.asked().len()),
        (1, 1),
        "same reasons"
    );
    let en = org.screen("en");
    let words = "Set aside for later: #2, #4. Waiting for a decision from you: #3.";
    assert!(en.contains(words), "the card says them as they are: {en}");

    // A new reason: the secretary is told, and the question still open says it from then on.
    org.issues(&[issue(2, "Depends on #9")]);
    org.later(id, 1);
    assert_eq!(org.told().len(), 2, "a new reason: {:?}", org.told());
    let en = org.screen("en");
    assert!(
        en.contains("Waiting for other work to finish: #2."),
        "the one card says it: {en}"
    );
    org.later(id, 1000);
    assert_eq!(org.asked(), ["escalated"], "one question, not two");
    assert_eq!(org.to_deliver(), 2, "only the newest of each");
    org.issues(&[issue(2, "")]);
    org.started(id, 2);
    assert_eq!(org.asked(), ["withdrawn"]);
    assert_eq!(org.to_deliver(), 0, "none of all these is given late");
}

/// 1. Other text after the same reason is not another reason.
#[test]
fn a_reason_with_other_text_is_the_same_reason() {
    let mut org = Org::new("text", &[issue(1, "Depends on the first thing")]);
    let id = org.active(&[]);
    org.later(id, 61);
    let told = org.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("first thing"), "{}", told[0]);
    org.issues(&[issue(1, "Depends on some other matter")]);
    org.later(id, 1);
    assert_eq!(org.told().len(), 1, "{:?}", org.told());
}

/// 2. A wait for a free place or for the grant is not idle.
#[test]
fn a_range_that_waits_for_a_place_or_the_grant_tells_nobody() {
    let mut org = Org::new("place", &[issue(1, ""), issue(2, "")]);
    org.w
        .ensure_project("other", None, Some("https://github.com/o/other"))
        .unwrap();
    org.by_hand("other-1", "other", &[]);
    let id = org.active(&[1, 2]);
    org.later(id, 1000);
    assert!(org.told().is_empty(), "it waits for a place");
    org.set_run("other-1", "completed");
    let task = org.started(id, 1);
    org.set_run(&task, "in_use");
    org.w
        .append_event(&NewEvent {
            kind: "suite_refused",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": task})),
            run_task_id: Some(&task),
            ..Default::default()
        })
        .unwrap();
    org.later(id, 1000);
    assert!(org.told().is_empty(), "its task waits for the grant");
    assert!(org.asked().is_empty());

    // The same range with neither: its task is over and its other Issue may not start.
    org.issues(&[issue(2, "Depends on #9")]);
    org.reads(id, 2);
    org.set_run(&task, "completed");
    org.reads(id, 2);
    org.later(id, 61);
    assert_eq!(org.told().len(), 1, "it stands still now");
}

/// 2. A candidate an older read left does not wait for a place once the read fails: the range
///    stands still, and the failed read is why.
#[test]
fn a_failed_read_is_told_though_a_candidate_is_left() {
    let mut org = Org::new("unread", &[issue(1, "")]);
    org.w
        .ensure_project("other", None, Some("https://github.com/o/other"))
        .unwrap();
    org.by_hand("other-1", "other", &[]);
    let id = org.active(&[1]);
    let file = init().join("answers/o_unread/issue-open.json");
    std::fs::write(file, "no list").unwrap();
    org.reads(id, 2);
    org.later(id, 61);
    let told = org.told();
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("read failed"), "{}", told[0]);
}

/// 2. A lane whose next Issue waits because three designs of an ended lane wait for the person's
///    yes tells nobody: these are on the person's screen already.
#[test]
fn a_lane_that_waits_for_designs_asked_already_tells_nobody() {
    let decision = |n| issue(n, "Stop line: decision");
    let mut org = Org::new(
        "designs",
        &[decision(1), decision(2), decision(3), decision(4)],
    );
    let secretary = issue_key(&org.w, Role::Secretary, "secretary", None, None).unwrap();
    let first = org.active(&[]);
    for n in 1..=3 {
        let task = org.started(first, n);
        org.set_run(&task, "in_use");
        let ask = |args: Value| {
            org.door
                .handle(Some(&secretary), "pending", args.clone(), None, true)
                .unwrap_or_else(|e| panic!("{args}: {e:?}"))
        };
        let entry = ask(json!({"action": "add", "task": task,
            "question": format!("Approve the design of {task}?"), "background": "b",
            "if_yes": "it is built", "if_no": "it is changed", "recommend": "yes", "why": "w",
            "stop_kind": "design", "recommend_answer": "yes"}));
        ask(json!({"action": "escalate", "id": entry["id"]}));
    }
    org.ok(
        "range",
        json!({"action": "end", "id": first, "reason": "enough"}),
    );
    let id = org.active(&[]);
    org.later(id, 1000);
    assert!(org.told().is_empty(), "{:?}", org.told());
    // Its one Issue is set aside: now it stands still whatever the designs wait for.
    org.issues(&[issue(4, "Triage: backlog")]);
    org.reads(id, 2);
    org.later(id, 61);
    assert_eq!(org.told().len(), 1);
}

/// 2. The time a task dispatched by hand has one of the range's Issues is not counted; a task on
///    anything else changes nothing.
#[test]
fn a_task_by_hand_on_an_issue_of_the_range_holds_the_time() {
    let mut org = Org::new("hand", &[issue(1, "Triage: backlog")]);
    let id = org.active(&[]);
    org.by_hand("by-hand", "hand", &["hand#1"]);
    org.reads(id, 1);
    org.later(id, 1000);
    assert!(org.told().is_empty(), "the Issue is worked on");
    org.set_run("by-hand", "completed");
    org.by_hand("elsewhere", "hand", &["hand#77"]);
    org.reads(id, 1);
    org.later(id, 50);
    assert!(org.told().is_empty(), "the time held is not counted");
    org.later(id, 11);
    assert_eq!(org.told().len(), 1);
}

/// 3. What ends the standstill takes the entry away, and a new standstill is counted anew.
#[test]
fn a_start_takes_it_away() {
    let (mut org, id) = Org::asked_about("start", &[issue(1, "Triage: backlog")]);
    org.issues(&[issue(1, "")]);
    let task = org.started(id, 1);
    org.pass();
    assert_eq!(org.asked(), ["withdrawn"]);
    org.issues(&[issue(2, "Triage: backlog")]);
    org.set_run(&task, "completed");
    org.reads(id, 2);
    org.later(id, 50);
    assert_eq!(org.told().len(), 1, "counted anew");
    org.later(id, 11);
    assert_eq!(org.told().len(), 2, "a new standstill is told");
}

#[test]
fn the_end_and_a_pause_take_it_away() {
    for (slug, action) in [("end", "end"), ("pause", "pause")] {
        let (org, id) = Org::asked_about(slug, &[issue(1, "Triage: backlog")]);
        org.ok(
            "range",
            json!({"action": action, "id": id, "reason": "enough"}),
        );
        // At once, with no pass of the belt between.
        assert_eq!(org.asked(), ["withdrawn"], "{action}");
        assert_eq!(org.to_deliver(), 0, "{action}: nothing late is given");
    }
}

/// 3. A no holds over a hold and a resume, for the reasons on the card that was answered: one that
///    had left the card before is asked about when it comes back. The secretary, who works on a
///    resumed range anew, is told.
#[test]
fn a_no_holds_for_the_reasons_answered_over_a_hold_and_a_resume() {
    let both = [issue(1, "Triage: backlog"), issue(2, "Depends on #9")];
    let (mut org, id) = Org::asked_about("no", &both);
    org.issues(&both[..1]);
    org.reads(id, 2);
    let en = org.screen("en");
    assert!(en.contains("Set aside for later: #1."), "{en}");
    assert!(!en.contains("Waiting for other work to finish"), "{en}");
    let entry: i64 = org
        .conn()
        .query_row("SELECT max(id) FROM pending", [], |r| r.get(0))
        .unwrap();
    org.ok("answer", json!({"id": entry, "answer": "no"}));
    for action in ["pause", "resume"] {
        org.ok(
            "range",
            json!({"action": action, "id": id, "reason": "a while"}),
        );
    }
    org.reads(id, 2);
    org.later(id, 61);
    org.later(id, 1000);
    assert_eq!(org.told().len(), 2, "the secretary is told anew");
    assert_eq!(org.asked(), ["answered"], "the person said no to it");
    org.issues(&both);
    org.later(id, 1);
    org.later(id, 181);
    assert_eq!(org.told().len(), 3);
    assert_eq!(org.asked(), ["answered", "escalated"], "not answered yet");
}

/// 4. The entry of Issue 2399 stands alone.
#[test]
fn a_starved_project_is_not_asked_about_twice() {
    let mut org = Org::new("starved", &[issue(1, "Triage: backlog")]);
    let id = org.active(&[]);
    org.starved = true;
    org.later(id, 61);
    org.later(id, 181);
    assert_eq!(org.told().len(), 1, "the secretary still hears why");
    assert!(org.asked().is_empty(), "the project's entry asks already");
    // makibad starts again and its first scan is not done yet: it may find the project starved.
    org.starved = false;
    org.restart();
    org.unscanned_later(id, 30);
    assert!(org.asked().is_empty(), "no scan says so yet");
    org.scanned();
    org.pass();
    assert_eq!(org.asked(), ["escalated"]);
}

/// 4. A scan that never comes, whatever holds it, does not hold the question for ever.
#[test]
fn a_scan_that_does_not_come_holds_the_question_an_hour_at_most() {
    let mut org = Org::new("noscan", &[issue(1, "Triage: backlog")]);
    let id = org.active(&[]);
    org.unscanned_later(id, 61);
    assert_eq!(org.told().len(), 1);
    org.unscanned_later(id, 181);
    org.restart();
    org.unscanned_later(id, 50);
    assert!(org.asked().is_empty(), "a scan may still come");
    org.restart();
    org.unscanned_later(id, 11);
    assert_eq!(org.asked(), ["escalated"]);
}

/// 4. The same with makibad itself, whose first triage scan finds the project starved while the
///    question about the range is due.
#[test]
fn the_scan_that_asks_about_the_project_takes_the_range_s_question_away() {
    let mut org = Org::new("scan", &[issue(1, "Triage: backlog")]);
    let id = org.active(&[]);
    org.later(id, 61);
    assert_eq!(org.told().len(), 1);
    org.later(id, 179);
    assert!(org.asked().is_empty());
    org.w
        .conn()
        .execute(
            "UPDATE events SET occurred_at =
               strftime('%Y-%m-%dT%H:%M:%fZ', occurred_at, '-2 minutes')",
            [],
        )
        .unwrap();
    // A close makes the scan due at once.
    org.by_hand("closer", "scan", &[]);
    org.set_run("closer", "completed");
    org.w
        .append_event(&NewEvent {
            kind: "run_closed",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": "closer"})),
            run_task_id: Some("closer"),
            ..Default::default()
        })
        .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop) = (org.tmp.path().to_path_buf(), stop.clone());
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), stop))
    };
    let start = Instant::now();
    let seen = |sql: &str| -> bool { org.conn().query_row(sql, [], |r| r.get(0)).unwrap_or(false) };
    // The scan's entry is there, and the range was read again after it.
    while !seen(
        "SELECT EXISTS (SELECT 1 FROM events r WHERE r.kind = 'range_read'
           AND r.id > (SELECT min(s.id) FROM events s WHERE s.kind = 'work_discovery_scanned'))
         AND EXISTS (SELECT 1 FROM pending
                     WHERE json_extract(context_json, '$.stop_line') = 'starved_project')",
    ) && start.elapsed() < WAIT
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();
    let live: Vec<String> = org
        .conn()
        .prepare(
            "SELECT json_extract(context_json, '$.stop_line') FROM pending
             WHERE status = 'escalated'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(live, ["starved_project"], "one question, not two");
    assert!(org.asked().is_empty(), "nor was the other asked before it");
}

/// 5. The person changes both times.
#[test]
fn both_times_are_settings() {
    let mut org = Org::new("times", &[issue(1, "Triage: backlog")]);
    let id = org.active(&[]);
    for (key, v) in [
        ("range_idle_minutes", "10"),
        ("range_idle_person_minutes", "20"),
    ] {
        let set = org.door.handle(
            Some(&org.person),
            "config",
            json!({"action": "set", "key": key, "value": v}),
            None,
            false,
        );
        assert!(set.is_ok(), "{key}: {set:?}");
    }
    org.later(id, 11);
    assert_eq!((org.told().len(), org.asked().len()), (1, 0));
    org.later(id, 21);
    assert_eq!((org.told().len(), org.asked().len()), (1, 1));
}
