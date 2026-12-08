//! Issue 1576: each curator cycle is given an account of the closed tasks (every closer since
//! Issue 1617), from the first one on, and its rules say what to do with it.
//!
//! In process: a state database and a knowledge folder of its own and the stub base. Each pass is
//! a fresh `Curator`, so no test waits on the once-a-second throttle or any other clock.

use makiba::agents::{Role, place_skills, plugin_dir, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::curator::{Curator, TIMEOUT};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};

const ACCOUNT: &str = "closed-tasks.md";
const SLUG: &str = "p1576";
const TEST_HEAD: &str = "1111111111111111111111111111111111111111";
const LATER_HEAD: &str = "2222222222222222222222222222222222222222";

struct Org {
    knowledge: tempfile::TempDir,
    _db: tempfile::TempDir,
    w: StateWriter,
    notes: u32,
}

impl Org {
    fn new() -> Org {
        let knowledge = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(knowledge.path().join("raw")).unwrap();
        let db = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&db.path().join("state.db")).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        Org {
            knowledge,
            _db: db,
            w,
            notes: 0,
        }
    }

    fn event(&self, task: &str, kind: &str, actor: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some(actor),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
    }

    fn run(&self, task: &str) -> i64 {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: SLUG,
                title: Some(task),
                status: Some("completed"),
                issue_refs: Some(&["p1576#7"]),
                ..Default::default()
            })
            .unwrap()
    }

    /// The `run_closed` of `task`, as `actor` closed it: its event id.
    fn close(&self, task: &str, actor: &str) -> i64 {
        self.event(task, "run_closed", actor, json!({"task_id": task}))
    }

    fn message(&self, run: Option<i64>, from: &str, kind: &str, body: &str) {
        let event = self
            .w
            .append_event(&NewEvent {
                kind: "message_sent",
                actor: Some(from),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
                 VALUES (?1, ?2, 'secretary', ?3, ?4, ?5)",
                params![event, from, kind, run, body],
            )
            .unwrap();
    }

    /// A task with everything the account holds; `mark` is in each of its texts.
    fn history(&self, task: &str, mark: &str) {
        let run = self.run(task);
        let worker = format!("w-{task}");
        self.message(
            Some(run),
            &worker,
            "report_blocked",
            &format!("{mark}-blocked: which base?"),
        );
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, status, answer, answered_by)
                 VALUES (?1, 'question', ?2, 'answered', ?3, 'person')",
                params![
                    run,
                    format!("{mark}-question?"),
                    format!("{mark}-answer-of-the-person")
                ],
            )
            .unwrap();
        let review = json!({"status": "ok", "result": {"kind": "diff", "round": 1,
            "findings": {"blocker": 0, "major": 1, "minor": 0},
            "text": format!("{mark}-finding: a lock is not released")}});
        self.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                params![worker, review.to_string()],
            )
            .unwrap();
        self.event(
            task,
            "branch_pushed",
            "makibad",
            json!({"task_id": task, "head": TEST_HEAD, "test_commit": true}),
        );
        for (head, excerpt) in [(TEST_HEAD, "declared"), (LATER_HEAD, "other")] {
            self.event(
                task,
                "ci_completed",
                "makibad",
                json!({"repo": "o/p1576", "pr": 3, "head_oid": head, "status": "failed",
                       "fail_count": 1, "total_checks": 4}),
            );
            self.message(
                Some(run),
                "makibad",
                "notice",
                &format!(
                    "CI failed for o/p1576#3 at {}: 1 of 4 checks failed.\n{mark}-{excerpt}-excerpt",
                    &head[..7]
                ),
            );
        }
        self.event(
            task,
            "acceptance_gate",
            "secretary",
            json!({"repo": "o/p1576", "pr": 3, "head": LATER_HEAD, "allow": false,
                   "verdict": "refused", "reason": format!("{mark}-gate-reason")}),
        );
        self.event(
            task,
            "pr_merged",
            "makibad",
            json!({"repo": "o/p1576", "pr": 3, "merged_via": "gate"}),
        );
    }

    /// Five new raw notes, then one pass of a fresh curator: the newest curator launch's brief
    /// and the `closed_through` of its count.
    fn cycle(&mut self) -> (String, Option<i64>) {
        for _ in 0..5 {
            self.notes += 1;
            std::fs::write(
                self.knowledge
                    .path()
                    .join("raw")
                    .join(format!("n{}.md", self.notes)),
                "note",
            )
            .unwrap();
        }
        let before = self.launches();
        Curator::new("org", self.knowledge.path().into(), TIMEOUT, "fake".into())
            .pass(&self.w, &Stub::new())
            .unwrap();
        assert_eq!(self.launches(), before + 1, "one curator launch is added");
        let brief: String = self
            .w
            .conn()
            .query_row(
                "SELECT brief FROM run_launch WHERE role = 'curator' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let counted: String = self
            .w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'curator_counted'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let counted: Value = serde_json::from_str(&counted).unwrap();
        (brief, counted["closed_through"].as_i64())
    }

    fn launches(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM run_launch WHERE role = 'curator'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The launch under way ends: `reported` says whether its curator sent its report.
    fn end(&self, reported: bool) {
        let stage = if reported { "verified" } else { "failed" };
        self.w
            .conn()
            .execute(
                "UPDATE run_launch SET stage = ?1 WHERE role = 'curator'
                 AND stage NOT IN ('verified', 'failed')",
                [stage],
            )
            .unwrap();
        if reported {
            self.message(None, "curator", "message", "the cycle's report");
        }
    }

    fn account(&self) -> String {
        std::fs::read_to_string(self.knowledge.path().join(ACCOUNT)).expect("the account")
    }
}

#[test]
fn the_account_holds_what_happened_in_every_closed_task() {
    let mut org = Org::new();
    org.history("mine", "alpha");
    org.history("theirs", "beta");
    org.close("mine", "makibad");
    let theirs = org.close("theirs", "secretary");

    let (brief, through) = org.cycle();

    assert!(
        brief.contains(ACCOUNT),
        "the brief names no account: {brief}"
    );
    assert_eq!(through, Some(theirs));
    let account = org.account();
    for part in [
        "mine",
        "p1576#7",
        "alpha-blocked",
        "alpha-question",
        "alpha-finding",
        "alpha-declared-excerpt",
        "alpha-other-excerpt",
        "alpha-gate-reason",
        "merged_via gate",
        "theirs",
        "beta-blocked",
    ] {
        assert!(account.contains(part), "{part} is missing:\n{account}");
    }
    assert!(!account.contains("answer-of-the-person"), "{account}");
    // Only the failure at the head pushed as the test commit is the expected one, in each task.
    let marked: Vec<&str> = account.lines().filter(|l| l.contains("expected")).collect();
    assert_eq!(marked.len(), 2, "{account}");
    assert!(
        marked.iter().all(|l| l.contains(&TEST_HEAD[..7])),
        "{account}"
    );
}

#[test]
fn a_task_is_given_until_a_cycle_reports_and_not_after() {
    let mut org = Org::new();
    org.run("first");
    let first = org.close("first", "makibad");

    assert_eq!(org.cycle().1, Some(first));
    org.end(false);
    assert_eq!(org.cycle().1, Some(first));
    assert!(org.account().contains("## first"), "{}", org.account());

    org.end(true);
    org.run("second");
    let second = org.close("second", "makibad");
    assert_eq!(org.cycle().1, Some(second));
    let account = org.account();
    assert!(account.contains("## second"), "{account}");
    assert!(!account.contains("## first"), "{account}");

    // Nothing left to give: the file of the cycle before is not named, and nothing moves.
    org.end(true);
    let (brief, through) = org.cycle();
    assert!(!brief.contains(ACCOUNT), "{brief}");
    assert_eq!(through, Some(second));
}

#[test]
fn an_account_that_cannot_be_written_is_not_named_and_not_counted_as_given() {
    let mut org = Org::new();
    org.run("first");
    let first = org.close("first", "makibad");
    // A folder with something in it cannot be replaced by the account.
    std::fs::create_dir_all(org.knowledge.path().join(ACCOUNT).join("in-the-way")).unwrap();

    let (brief, through) = org.cycle();
    assert!(!brief.contains(ACCOUNT), "{brief}");
    assert_eq!(through, Some(0));

    org.end(true);
    std::fs::remove_dir_all(org.knowledge.path().join(ACCOUNT)).unwrap();
    let (brief, through) = org.cycle();
    assert!(brief.contains(ACCOUNT), "{brief}");
    assert_eq!(through, Some(first));
}

#[test]
fn a_backlog_is_given_oldest_first_twenty_at_a_time() {
    let mut org = Org::new();
    let closes: Vec<i64> = (1..=21)
        .map(|i| {
            let task = format!("t{i:02}");
            org.run(&task);
            org.close(&task, "makibad")
        })
        .collect();

    assert_eq!(org.cycle().1, Some(closes[19]));
    let account = org.account();
    assert!(
        account.contains("## t01") && account.contains("## t20"),
        "{account}"
    );
    assert!(!account.contains("## t21"), "{account}");

    org.end(true);
    assert_eq!(org.cycle().1, Some(closes[20]));
    let account = org.account();
    assert!(account.contains("## t21"), "{account}");
    assert!(!account.contains("## t20"), "{account}");
}

#[test]
fn the_placed_rules_and_skill_say_what_is_done_with_the_account() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the other tests of this file read no environment variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Curator).unwrap();
    place_skills().unwrap();
    let words = |p: std::path::PathBuf| {
        std::fs::read_to_string(p)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let rules = words(rules_path(Role::Curator));
    for part in [
        ACCOUNT,
        "curated/looked-back.md",
        "proposed Issue",
        "3 or more different Issues",
        "nothing of another project's questions or findings",
    ] {
        assert!(rules.contains(part), "the curator's rules lack {part:?}");
    }
    let curate = words(plugin_dir().join("skills/curate/SKILL.md"));
    for part in [
        "proposed Issue",
        "nothing of another project's questions or findings",
    ] {
        assert!(curate.contains(part), "the curate skill lacks {part:?}");
    }
}
