//! Issue 2354, review finding: a rules read that fails right after the mode changed to `limits`
//! must not use up the mode-change read; once the rules can be read again, with no pull request
//! followed, the loss is told once.
//!
//! Set up as `tests/history_limits_2354.rs` (a `gh` stand-in, the interval at zero); the stand-in
//! fails the rules read while `rules.fail` exists. One test, since it changes the environment.

mod common;

use makiba::daemon::required_checks::RequiredChecks;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const STAND_IN: &str = r#"#!/bin/sh
dir="$FAKE_GH_DIR/p"
case "$*" in
  *protection/required_status_checks*)
    echo '{"message":"Branch not protected","status":"404"}'
    echo "gh: Branch not protected (HTTP 404)" >&2; exit 1 ;;
  *rules/branches/*)
    if [ -e "$dir/rules.fail" ]; then
      echo '{"message":"Server Error","status":"500"}'; echo "gh: Server Error (HTTP 500)" >&2; exit 1
    fi
    echo '[]'; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

#[test]
fn a_failed_rules_read_after_the_mode_change_is_retried_until_the_loss_is_told() {
    let home = common::exe::private_folder("history-limits-retry-2354");
    let script = home.path().join("gh");
    common::exe::write(&script, STAND_IN);
    let fail = home.path().join("p").join("rules.fail");
    std::fs::create_dir_all(home.path().join("p")).unwrap();
    // SAFETY: this binary's only test, before any thread of it runs.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("FAKE_GH_DIR", home.path());
        std::env::set_var("MAKIBA_REQUIRED_CHECKS_INTERVAL_MS", "0");
    }
    let state = home.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t-p",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = 'https://github.com/o/p' WHERE slug = 'p'",
            [],
        )
        .unwrap();
    let reads = || -> Vec<Value> {
        let mut st = w
            .conn()
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'required_checks_read' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    };
    let loss = || -> i64 {
        w.conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE sender = 'makibad' AND kind = 'notice'
                 AND body LIKE '%not stopped on GitHub%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let pass_until = |rc: &mut RequiredChecks, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done() {
            rc.pass(&w).unwrap();
            assert!(Instant::now() < deadline, "not within 30 s");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // The mode is limits while the rules cannot be read: a read happens, tells nothing.
    std::fs::write(&fail, "").unwrap();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": "p", "key": "repository_mode", "value": "limits"})),
        ..Default::default()
    })
    .unwrap();
    let mut rc = RequiredChecks::from_env();
    pass_until(&mut rc, &|| !reads().is_empty());
    assert_eq!(loss(), 0);

    // The rules can be read again: the read is retried, and the loss is told once.
    std::fs::remove_file(&fail).unwrap();
    pass_until(&mut rc, &|| {
        reads()
            .last()
            .is_some_and(|r| r["history_limits"] == json!(true))
    });
    assert_eq!(loss(), 1);
    let n = reads().len();
    std::thread::sleep(Duration::from_millis(300));
    rc.pass(&w).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    rc.pass(&w).unwrap();
    assert_eq!(reads().len(), n, "no more reads under limits");
    assert_eq!(loss(), 1);
}
