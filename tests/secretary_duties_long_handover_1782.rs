//! Issue 1782: a renewal whose handover is as long as `renew` takes still hands the new secretary
//! its open duties: the cut of a long brief takes the handover and the records, never the duties.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::secretary::{HANDOVER_MAX, Secretary};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

fn call(door: &Door, key: &str, verb: &str, args: Value) -> Value {
    door.handle(Some(key), verb, args, None, true)
        .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
}

#[test]
fn a_renewal_with_a_handover_of_the_largest_size_keeps_the_duties() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = dir.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("A task"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let run: i64 = w
        .conn()
        .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, Some("old")).unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), Some("spawn-t1")).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    call(
        &door,
        &worker,
        "report",
        json!({"state": "done", "task": "t1", "text": "Done."}),
    );

    let handover = "h".repeat(HANDOVER_MAX - 16);
    call(&door, &secretary, "renew", json!({"handover": handover}));
    let mut s = Secretary::from_env(dir);
    let base = Stub::new();
    for _ in 0..3 {
        s.pass(&w, &base).unwrap();
    }
    let brief: String = w
        .conn()
        .query_row(
            "SELECT brief FROM run_launch WHERE role = 'secretary' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("no secretary launch was added");

    assert!(brief.len() <= HANDOVER_MAX, "{}", brief.len());
    let line = brief
        .lines()
        .find(|l| l.starts_with("- t1: done report (event "))
        .unwrap_or_else(|| {
            panic!(
                "no duty of t1 in the brief's tail: {}",
                &brief[brief.len() - 600..]
            )
        });
    assert!(line.contains(". Ends when you push its head"), "{line}");
}
