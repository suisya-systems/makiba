//! Issue 1770: a run in review whose newest done report names a head that is not at origin 10
//! minutes after that report is an open anomaly `unpushed_head`, told to the secretary and listed
//! by status with its head; it clears when the head is recorded at origin or a newer done report
//! names another head, and it reads back the same after makibad restarts.
//!
//! No daemon, no base and no real clock: times are seconds after `T0`, and `Anomalies::pass_at`
//! is called with an explicit `now`.

use makiba::daemon::anomalies::Anomalies;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use tempfile::TempDir;

const RULE: &str = "unpushed_head";
const H1: &str = "1111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222";

struct Db {
    w: StateWriter,
    dir: TempDir,
}

fn ts(secs: i64) -> String {
    let s = 10 * 3600 + secs;
    format!(
        "2026-12-02T{:02}:{:02}:{:02}.000Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

fn db() -> Db {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    Db { w, dir }
}

fn event(w: &StateWriter, kind: &str, task: &str, at: i64, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        occurred_at: Some(&ts(at)),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
}

/// A run in `status`, launched as a code run at `T0`.
fn run(w: &StateWriter, task: &str, status: &str) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some(status),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, created_at)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'fake', 'b', '/w', ?3)",
            rusqlite::params![task, format!("spawn-{task}"), ts(0)],
        )
        .unwrap();
}

/// The worker's done report at `at`, with the head it names when there is one.
fn done(w: &StateWriter, task: &str, at: i64, head: Option<&str>) {
    let mut p = json!({"task": task, "state": "done", "review": null});
    if let Some(h) = head {
        p["head"] = json!(h);
    }
    event(w, "worker_reported", task, at, p);
}

/// A head recorded at origin, by the record kind named.
fn at_origin(w: &StateWriter, task: &str, how: &str, head: &str, at: i64) {
    match how {
        "branch_pushed" => event(w, how, task, at, json!({"branch": "b", "head": head})),
        "branch_updated" => event(w, how, task, at, json!({"branch": "b", "new": head})),
        "pr_opened" | "fix_pushed" => event(w, how, task, at, json!({"head_oid": head})),
        "pr_watches" => {
            w.conn()
                .execute(
                    "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                     VALUES ('o/p', 1, ?1, (SELECT id FROM runs WHERE task_id = ?2))",
                    rusqlite::params![head, task],
                )
                .unwrap();
        }
        other => panic!("{other}"),
    }
}

fn pass(a: &mut Anomalies, w: &StateWriter, at: i64) {
    a.pass_at(w, &ts(at)).unwrap();
}

/// `<task>:<head or ->` of each event of `kind`, in order, for the rule.
fn of(w: &StateWriter, kind: &str) -> Vec<String> {
    let mut q = w
        .conn()
        .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
        .unwrap();
    q.query_map([kind], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(|p| {
            let p: Value = serde_json::from_str(&p.unwrap()).unwrap();
            (p["rule"] == RULE).then(|| {
                format!(
                    "{}:{}",
                    p["task_id"].as_str().unwrap_or("-"),
                    p["head"].as_str().unwrap_or("-")
                )
            })
        })
        .collect()
}

fn raised(w: &StateWriter) -> Vec<String> {
    of(w, "anomaly_raised")
}

fn cleared(w: &StateWriter) -> Vec<String> {
    of(w, "anomaly_cleared")
}

/// One run `t1` in review, its done report naming `H1` at 100 s.
fn scene() -> Db {
    let d = db();
    run(&d.w, "t1", "review");
    done(&d.w, "t1", 100, Some(H1));
    d
}

#[test]
fn raised_at_eleven_minutes_with_its_head_in_status_and_told_to_the_secretary() {
    let d = scene();
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 660);
    assert_eq!(raised(&d.w), [format!("t1:{H1}")]);
    let st = makiba::status_local::read(&d.dir.path().join("state.db")).unwrap();
    let open: Vec<&Value> = st["anomalies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["rule"] == RULE)
        .collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["task_id"], "t1");
    assert_eq!(open[0]["head"], H1);
    let body: String =
        d.w.conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'notice' AND recipient = 'secretary'
             AND body LIKE 'Anomaly unpushed_head%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
    assert!(body.contains("t1") && body.contains(H1), "{body}");
}

#[test]
fn not_raised_at_five_minutes_nor_for_a_run_not_in_review() {
    let d = scene();
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 300);
    pass(&mut a, &d.w, 100 + 599);
    assert_eq!(raised(&d.w), Vec::<String>::new());
    let d = db();
    run(&d.w, "t1", "in_use");
    done(&d.w, "t1", 100, Some(H1));
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 660);
    assert_eq!(raised(&d.w), Vec::<String>::new());
}

#[test]
fn not_raised_once_the_head_is_recorded_at_origin() {
    for how in [
        "branch_pushed",
        "branch_updated",
        "pr_opened",
        "fix_pushed",
        "pr_watches",
    ] {
        let d = scene();
        at_origin(&d.w, "t1", how, H1, 200);
        let mut a = Anomalies::new();
        pass(&mut a, &d.w, 100 + 660);
        assert_eq!(raised(&d.w), Vec::<String>::new(), "{how}");
    }
    // Another head at origin does not stand for the reported one.
    let d = scene();
    at_origin(&d.w, "t1", "branch_pushed", H2, 200);
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 660);
    assert_eq!(raised(&d.w), [format!("t1:{H1}")]);
}

#[test]
fn a_run_with_no_report_and_a_headless_report_raise_nothing_and_stop_no_other_run() {
    let d = db();
    run(&d.w, "t0", "review");
    run(&d.w, "t2", "review");
    done(&d.w, "t2", 100, None);
    run(&d.w, "t1", "review");
    done(&d.w, "t1", 100, Some(H1));
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 660);
    assert_eq!(raised(&d.w), [format!("t1:{H1}")]);
}

#[test]
fn a_newer_report_replaces_the_head_and_raises_its_own() {
    let d = scene();
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 660);
    done(&d.w, "t1", 800, Some(H2));
    pass(&mut a, &d.w, 801);
    assert_eq!(cleared(&d.w), [format!("t1:{H1}")]);
    pass(&mut a, &d.w, 800 + 300);
    assert_eq!(raised(&d.w), [format!("t1:{H1}")]);
    pass(&mut a, &d.w, 800 + 660);
    assert_eq!(raised(&d.w), [format!("t1:{H1}"), format!("t1:{H2}")]);
    // A newer report with no head clears it and raises nothing.
    done(&d.w, "t1", 2000, None);
    pass(&mut a, &d.w, 2001);
    assert_eq!(cleared(&d.w), [format!("t1:{H1}"), format!("t1:{H2}")]);
}

#[test]
fn cleared_when_the_head_is_pushed() {
    let d = scene();
    let mut a = Anomalies::new();
    pass(&mut a, &d.w, 100 + 660);
    at_origin(&d.w, "t1", "branch_pushed", H1, 800);
    pass(&mut a, &d.w, 801);
    assert_eq!(cleared(&d.w), [format!("t1:{H1}")]);
    pass(&mut a, &d.w, 2000);
    assert_eq!(raised(&d.w), [format!("t1:{H1}")]);
}

#[test]
fn the_same_open_set_after_a_new_anomalies_reads_the_ledger() {
    let d = scene();
    pass(&mut Anomalies::new(), &d.w, 100 + 660);
    let notices = |w: &StateWriter| -> i64 {
        w.conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap()
    };
    let before = notices(&d.w);
    let mut again = Anomalies::new();
    pass(&mut again, &d.w, 100 + 700);
    assert_eq!(raised(&d.w), [format!("t1:{H1}")]);
    assert_eq!(cleared(&d.w), Vec::<String>::new());
    assert_eq!(notices(&d.w), before);
    let st = makiba::status_local::read(&d.dir.path().join("state.db")).unwrap();
    assert_eq!(
        st["anomalies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["rule"] == RULE && a["head"] == H1)
            .count(),
        1
    );
}
