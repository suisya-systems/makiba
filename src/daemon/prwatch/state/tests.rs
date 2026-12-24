//! Issue 2782: the read of every run's followed pull request (`all_sql`) and the read of one
//! task's (`one_sql`) give the same rows, on a ledger that holds every case the comment of
//! `followed` names.

use super::*;

struct Ledger {
    w: StateWriter,
    _dir: tempfile::TempDir,
}

/// What a run is besides its status: in a range or not, and when it was completed (a modifier of
/// SQLite's `strftime`; none: not completed).
type Close = (bool, Option<&'static str>);
const OPEN: Close = (false, None);
const HOUR: Close = (false, Some("-1 hour"));
const OLD: Close = (false, Some("-90 days"));
const RANGE_OLD: Close = (true, Some("-90 days"));

impl Ledger {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
                 INSERT INTO ranges (id, project_id, at_once, budget_tasks, brief_head, proposed_by)
                 VALUES (1, 1, 1, 1, 'h', 'person');",
            )
            .unwrap();
        Ledger { w, _dir: dir }
    }

    fn run(&self, task: &str, status: &str, (ranged, done): Close) {
        self.w
            .conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status, range_id,
                                   issue_refs, completed_at)
                 VALUES (?1, 1, 'B', 't', ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?5))",
                params![
                    task,
                    status,
                    ranged.then_some(1),
                    format!("[\"p#{task}\"]"),
                    done
                ],
            )
            .unwrap();
    }

    fn event(&self, task: &str, kind: &str, payload: Value) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO events (kind, actor, run_id, payload_json)
                 VALUES (?1, 'makibad', (SELECT id FROM runs WHERE task_id = ?2), ?3)",
                params![kind, task, payload.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// An event of `kind` that names `o/p#pr`.
    fn on(&self, task: &str, kind: &str, pr: i64) -> i64 {
        self.event(task, kind, json!({"repo": "o/p", "pr": pr}))
    }

    /// A run with `o/p#pr` registered.
    fn registered(&self, task: &str, status: &str, close: Close, pr: i64) {
        self.run(task, status, close);
        self.on(task, "pr_opened", pr);
    }

    fn watch(&self, task: &str, pr: i64) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status)
                 VALUES ('o/p', ?1, 'h', (SELECT id FROM runs WHERE task_id = ?2), 'completed')",
                params![pr, task],
            )
            .unwrap();
    }

    /// A request for the hand merge of a run's pull request.
    fn hand(&self, task: &str, context: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, status, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', 'q', 'escalated', ?2)",
                [task, context],
            )
            .unwrap();
    }

    /// The followed pull requests as `task#pr`, with `closed` and `act` where they hold, after
    /// the two reads were found to agree on every run.
    fn followed(&self) -> Vec<String> {
        let c = self.w.conn();
        let all = candidates(c, &all_sql(), params![]).unwrap();
        let slow = candidates(c, &one_sql(), params![None::<&str>]).unwrap();
        assert_eq!(all, slow, "every run, read both ways");
        let list = followed(c, None).unwrap();
        let tasks: Vec<String> = c
            .prepare("SELECT task_id FROM runs")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for t in &tasks {
            let of_all: Vec<_> = list.iter().filter(|f| f.task == *t).cloned().collect();
            assert_eq!(followed(c, Some(t)).unwrap(), of_all, "the read of {t}");
        }
        list.iter()
            .map(|f| {
                let closed = if f.closed { " closed" } else { "" };
                let act = if f.act { " act" } else { "" };
                format!("{}#{}{closed}{act}", f.task, f.pr)
            })
            .collect()
    }
}

#[test]
fn a_run_is_followed_by_its_status_and_its_age() {
    let l = Ledger::new();
    let open = ["queued", "in_use", "review", "suspended", "parked"];
    for (n, status) in open.into_iter().enumerate() {
        l.registered(status, status, OPEN, 1 + n as i64);
    }
    l.registered("failed", "failed", HOUR, 10);
    l.registered("range", "completed", RANGE_OLD, 11);
    l.registered("range-closed", "completed", RANGE_OLD, 12);
    l.on("range-closed", "pr_closed", 12);
    l.registered("hour", "completed", HOUR, 13);
    l.registered("hour-closed", "completed", HOUR, 14);
    l.on("hour-closed", "pr_closed", 14);
    l.registered("old", "completed", OLD, 15);
    l.registered("left-hour", "abandoned", HOUR, 16);
    l.registered("left-closed", "abandoned", HOUR, 17);
    l.on("left-closed", "pr_closed", 17);
    l.registered("left-old", "abandoned", OLD, 18);
    assert_eq!(
        l.followed(),
        [
            "queued#1",
            "in_use#2",
            "review#3",
            "suspended#4",
            "parked#5",
            "range#11",
            "range-closed#12 closed",
            "hour#13",
            "left-hour#16",
        ]
    );
}

#[test]
fn a_run_another_waits_for_is_followed_unless_abandoned() {
    let l = Ledger::new();
    l.run("waits", "in_use", OPEN);
    l.registered("by-task", "completed", OLD, 1);
    l.registered("by-task-left", "abandoned", OLD, 2);
    l.registered("5", "completed", OLD, 3);
    l.registered("6", "completed", OLD, 4);
    l.registered("not-awaited", "completed", OLD, 5);
    l.event(
        "waits",
        "belt_dispatched",
        json!({"design_only": 1, "waits_for": [1, 2, 5],
               "waits_tasks": ["by-task", "by-task-left", null]}),
    );
    l.event("waits", "ahead_extended", json!({"issue": 6}));
    assert_eq!(l.followed(), ["by-task#1", "5#3", "6#4"]);
    l.event("waits", "ahead_settled", json!({}));
    assert!(l.followed().is_empty());
}

#[test]
fn a_landing_ends_the_follow_of_its_own_run_and_pull_request() {
    let l = Ledger::new();
    l.registered("landed", "in_use", OPEN, 1);
    l.on("landed", "pr_merged", 1);
    l.registered("landed-by-another", "in_use", OPEN, 2);
    l.on("landed", "pr_merged", 2);
    l.registered("landed-elsewhere", "in_use", OPEN, 3);
    l.on("landed-elsewhere", "pr_merged", 4);
    l.registered("two-a", "in_use", OPEN, 5);
    l.registered("two-b", "in_use", OPEN, 5);
    l.on("two-a", "pr_merged", 5);
    l.registered("other-case", "in_use", OPEN, 6);
    l.event(
        "other-case",
        "pr_merged",
        json!({"repo": "O/P", "pr": 6, "merge_commit": "c"}),
    );
    assert_eq!(
        l.followed(),
        ["landed-by-another#2", "landed-elsewhere#3", "two-b#5"]
    );
}

#[test]
fn an_act_or_a_hand_merge_keeps_an_old_run_followed() {
    let l = Ledger::new();
    l.registered("attempt", "completed", OLD, 1);
    let a = l.event(
        "attempt",
        "merge_attempted",
        json!({"repo": "O/P", "pr": 1, "head": "h", "task_id": "attempt"}),
    );
    l.event("attempt", "merge_enqueued", json!({"attempt": a}));
    l.registered("taken-out", "abandoned", OLD, 2);
    l.event(
        "taken-out",
        "merge_dequeued",
        json!({"repo": "O/P", "pr": 2, "why": "unmergeable"}),
    );
    l.registered("taken-out-else", "completed", OLD, 3);
    l.event(
        "taken-out-else",
        "merge_dequeued",
        json!({"repo": "o/p", "pr": 3, "why": "closed"}),
    );
    l.registered("hand", "completed", OLD, 4);
    l.hand("hand", r#"{"hand": 1, "repo": "O/P", "pr": 4}"#);
    l.registered("hand-else", "completed", OLD, 5);
    l.hand("hand-else", r#"{"hand": 1, "repo": "o/p", "pr": 4}"#);
    l.registered("not-by-hand", "completed", OLD, 6);
    l.hand("not-by-hand", r#"{"hand": 0, "repo": "o/p", "pr": 6}"#);
    assert_eq!(l.followed(), ["attempt#1 act", "taken-out#2", "hand#4"]);
}

#[test]
fn the_current_pull_request_is_the_newest_registration_else_the_newest_watch() {
    let l = Ledger::new();
    l.run("watched", "in_use", OPEN);
    l.watch("watched", 1);
    l.watch("watched", 2);
    l.registered("both", "in_use", OPEN, 3);
    l.watch("both", 4);
    l.registered("twice", "in_use", OPEN, 5);
    l.on("twice", "fix_pushed", 6);
    l.registered("again", "completed", HOUR, 7);
    l.on("again", "pr_closed", 7);
    l.on("again", "fix_pushed", 7);
    l.registered("reopened", "completed", HOUR, 8);
    l.on("reopened", "pr_closed", 8);
    l.on("reopened", "pr_reopened", 8);
    l.registered("closed-again", "completed", HOUR, 9);
    l.on("closed-again", "pr_reopened", 9);
    l.on("closed-again", "pr_closed", 9);
    // A field missing or null is the watch's; with no watch the run follows nothing.
    l.run("no-number", "in_use", OPEN);
    l.event("no-number", "pr_opened", json!({"repo": "o/p", "pr": null}));
    l.watch("no-number", 10);
    l.run("no-repo", "in_use", OPEN);
    l.event("no-repo", "pr_opened", json!({"pr": 11}));
    l.run("nothing", "in_use", OPEN);
    assert_eq!(
        l.followed(),
        [
            "watched#2",
            "both#3",
            "twice#6",
            "again#7",
            "reopened#8",
            "no-number#10",
        ]
    );
}

#[test]
fn a_hand_merge_entry_that_is_not_json_leaves_the_list_whole() {
    let l = Ledger::new();
    l.registered("broken", "completed", OLD, 1);
    l.hand("broken", "not json");
    l.registered("hand", "completed", OLD, 2);
    l.hand("hand", "{");
    l.hand("hand", r#"{"hand": 1, "repo": "o/p", "pr": 2}"#);
    l.registered("open", "in_use", OPEN, 3);
    assert_eq!(l.followed(), ["hand#2", "open#3"]);
}
