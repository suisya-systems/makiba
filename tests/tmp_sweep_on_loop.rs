//! Issue 634: while `makibad` runs, the temporary folder of a launch goes once a later launch of
//! its run is verified, by the rule the start's sweep applies (Issue 243): prepare's pass on the
//! loop runs the sweep, so a run relaunched after the start does not keep its earlier launch's
//! folder until the run's close or the next start.
//!
//! No daemon thread: the test holds the one `Prepare` the loop would hold, with the stand-in
//! base's denies, and drives it by passes. The start's sweep runs first, while no launch is over;
//! then run `tA` is relaunched and its relaunch verified, and run `tB` is relaunched and its
//! relaunch failed after it was launched. After one prepare pass, `tA`'s first folder is gone, and
//! the folder of `tA`'s relaunch, of both of `tB`'s launches and of another run's launch are kept.
//! The sweep decides by the rows alone, so the stages are written as the verification and the
//! failure write them.

use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::launch::add_relaunch;
use makiba::daemon::prepare::{Places, Prepare, tmp_dir};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::json;
use std::path::{Path, PathBuf};

/// A first launch of run `task`, at `verified`.
fn first_launch(w: &StateWriter, task: &str) -> i64 {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'document', 'fake',
                     'the brief', ?3, 'verified')",
            rusqlite::params![task, format!("spawn-{task}"), format!("/nowhere/{task}")],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// A relaunch of launch `from`, moved to `stage`; its row id.
fn relaunch(w: &StateWriter, from: i64, stage: &str) -> i64 {
    let spawn = add_relaunch(w, from, None, "makibad").unwrap();
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = ?2 WHERE spawn_id = ?1",
            rusqlite::params![spawn, stage],
        )
        .unwrap();
    if stage == "failed" {
        // A failure after the process was started: such a launch may keep its terminal.
        w.append_event(&NewEvent {
            kind: "worker_spawn_failed",
            actor: Some("makibad"),
            payload: Some(&json!({"spawn_id": spawn, "stage": "launched", "reason": "a test"})),
            ..Default::default()
        })
        .unwrap();
    }
    w.conn()
        .query_row(
            "SELECT id FROM run_launch WHERE spawn_id = ?1",
            [&spawn],
            |r| r.get(0),
        )
        .unwrap()
}

/// Launch `id`'s temporary folder, made holding a file, as a launch's run leaves it.
fn folder(settings: &Path, id: i64) -> PathBuf {
    let dir = tmp_dir(settings, id);
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target/left-behind"), "a build").unwrap();
    dir
}

#[test]
fn an_earlier_launchs_folder_goes_at_the_next_pass_once_a_later_launch_is_verified() {
    let tmp = tempfile::tempdir().unwrap();
    let state = std::fs::canonicalize(tmp.path()).unwrap().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    let places = Places::from_env(&state);
    let settings = places.settings.clone();

    let a1 = first_launch(&w, "tA");
    let b1 = first_launch(&w, "tB");
    let c1 = first_launch(&w, "tC");
    let (a1_dir, b1_dir, c1_dir) = (
        folder(&settings, a1),
        folder(&settings, b1),
        folder(&settings, c1),
    );

    // makibad's start: no launch is over yet, so the start's sweep keeps every folder.
    let prepare = Prepare::new(places, Stub::new().worker_denies());
    prepare.sweep(&w).unwrap();
    for d in [&a1_dir, &b1_dir, &c1_dir] {
        assert!(d.is_dir(), "the start's sweep removed {}", d.display());
    }

    // In the same process: tA's relaunch is verified, tB's fails after it was launched.
    let a2 = relaunch(&w, a1, "verified");
    let b2 = relaunch(&w, b1, "failed");
    let (a2_dir, b2_dir) = (folder(&settings, a2), folder(&settings, b2));

    prepare.pass(&w).unwrap();

    assert!(
        !a1_dir.exists(),
        "the next pass left the folder of launch {a1}, whose run's later launch {a2} is verified: {}",
        a1_dir.display()
    );
    for (what, d) in [
        ("the verified relaunch's", &a2_dir),
        ("the earlier launch (its later one failed)", &b1_dir),
        ("the failed later launch's", &b2_dir),
        ("another run's", &c1_dir),
    ] {
        assert!(
            d.join("target/left-behind").is_file(),
            "the pass removed {what} folder {}",
            d.display()
        );
    }
    assert!(state.join("tmp").is_dir(), "the pass removed <state>/tmp");
}
