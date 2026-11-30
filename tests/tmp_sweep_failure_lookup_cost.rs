//! Issue 920: the tmp sweep runs on every tick (Issue 634), and for a present folder of a launch
//! of a run that failed after it was launched it looks up the run's `worker_spawn_failed`. That
//! lookup is narrowed to the launch's run, so its cost does not grow with the failure history of
//! other runs or of launches without a run.
//!
//! The cost is counted deterministically: SQLite's progress handler, called at every virtual
//! machine step, counts the steps of one sweep over the same present folders, once with a short
//! unrelated failure history and once with a long one. The counts are equal; the folder stays
//! (its launch failed after the process was started, so it may keep its terminal).

use makiba::daemon::prepare::{Places, Prepare, tmp_dir};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A run `task` in project `p`.
fn run(w: &StateWriter, task: &str) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
}

/// A launch of run `task` (or of no run), failed after it was launched, with the failure's
/// event as the failure path writes it; its row id.
fn failed_launch(w: &StateWriter, task: Option<&str>, spawn: &str) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, role, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'worker', 'document', 'fake',
                     'the brief', '/nowhere', 'failed')",
            rusqlite::params![task, spawn],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    w.append_event(&NewEvent {
        kind: "worker_spawn_failed",
        actor: Some("makibad"),
        payload: Some(&json!({"spawn_id": spawn, "stage": "launched", "reason": "a test"})),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
    id
}

/// `n` more unrelated failures: half of them of run `tB`, half of launches without a run.
fn history(w: &StateWriter, from: usize, n: usize) {
    for i in from..from + n {
        let task = (i % 2 == 0).then_some("tB");
        w.append_event(&NewEvent {
            kind: "worker_spawn_failed",
            actor: Some("makibad"),
            payload: Some(&json!({"spawn_id": format!("old-{i}"), "stage": "launched"})),
            run_task_id: task,
            ..Default::default()
        })
        .unwrap();
    }
}

/// The SQLite virtual machine steps of one sweep.
fn steps(w: &mut StateWriter, prepare: &Prepare) -> u64 {
    let count = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&count);
    w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    prepare.sweep(w).unwrap();
    w.conn_mut()
        .progress_handler(1, None::<fn() -> bool>)
        .unwrap();
    count.load(Ordering::Relaxed)
}

#[test]
fn the_failure_lookup_of_a_runs_launch_does_not_grow_with_unrelated_failure_history() {
    let tmp = tempfile::tempdir().unwrap();
    let state = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let mut w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    let places = Places::from_env(&state);
    let settings = places.settings.clone();
    run(&w, "tA");
    run(&w, "tB");
    let a = failed_launch(&w, Some("tA"), "spawn-tA");
    let dir = tmp_dir(&settings, a);
    std::fs::create_dir_all(&dir).unwrap();
    let prepare = Prepare::new(places, Default::default());

    history(&w, 0, 20);
    let short = steps(&mut w, &prepare);
    history(&w, 20, 1000);
    let long = steps(&mut w, &prepare);

    assert!(
        dir.is_dir(),
        "the sweep removed the folder of launch {a}, which failed after it was launched"
    );
    assert_eq!(
        short, long,
        "one sweep over the same folder took {short} SQLite steps with 20 unrelated failures and \
         {long} with 1020: its failure lookup reads other runs' failures"
    );
}

/// The narrowed lookup still finds the failure of a run's launch failed while it was prepared:
/// its folder goes, among a failure history of other runs.
#[test]
fn a_runs_launch_failed_while_prepared_still_loses_its_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let state = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    let places = Places::from_env(&state);
    let settings = places.settings.clone();
    run(&w, "tA");
    run(&w, "tB");
    history(&w, 0, 10);
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, role, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = 'tA'), 'spawn-early', 'worker',
                     'document', 'fake', 'the brief', '/nowhere', 'failed')",
            [],
        )
        .unwrap();
    let a = w.conn().last_insert_rowid();
    w.append_event(&NewEvent {
        kind: "worker_spawn_failed",
        actor: Some("makibad"),
        payload: Some(&json!({"spawn_id": "spawn-early", "stage": "worktree_ready"})),
        run_task_id: Some("tA"),
        ..Default::default()
    })
    .unwrap();
    history(&w, 10, 10);
    let dir = tmp_dir(&settings, a);
    std::fs::create_dir_all(&dir).unwrap();

    Prepare::new(places, Default::default()).sweep(&w).unwrap();

    assert!(
        !dir.exists(),
        "the sweep left the folder of launch {a}, which failed while it was prepared"
    );
}
