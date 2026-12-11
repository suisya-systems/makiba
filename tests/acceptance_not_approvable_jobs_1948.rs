//! Issue 1948, diff review round 1: with more than one failed `acceptance` job among a result's
//! checks, the one whose log holds `acceptance-check: not approvable` is the one read, whatever
//! comes before it (an approvable log, a log GitHub does not give).

mod common;

use makiba::daemon::prwatch::not_approvable_lines;
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;

/// `gh api repos/o/r/actions/jobs/<id>/logs` prints `<folder>/log.<id>`; anything else fails.
const STAND_IN: &str = r#"#!/bin/sh
case "$2" in
  repos/*/actions/jobs/*/logs) id=${2#repos/*/actions/jobs/}; id=${id%/logs}
    if [ -e "$FAKE_GH_DIR/log.$id" ]; then cat "$FAKE_GH_DIR/log.$id"; exit 0; fi ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

fn job(id: i64) -> Value {
    json!({"name": "acceptance", "status": "completed", "conclusion": "failure", "id": id,
           "app": "github-actions"})
}

#[test]
fn a_later_acceptance_job_with_the_line_is_read() {
    let home = tempfile::tempdir().unwrap();
    let gh = home.path().join("gh");
    common::exe::write(&gh, STAND_IN);
    // SAFETY: the only test of this file, before any thread of its own.
    unsafe { std::env::set_var("FAKE_GH_DIR", home.path()) };
    let stamp = "2026-11-23T10:00:30.0000000Z";
    std::fs::write(
        home.path().join("log.1"),
        format!("{stamp} acceptance-check: approvable changed tests/a.rs\n"),
    )
    .unwrap();
    std::fs::write(
        home.path().join("log.3"),
        format!(
            "{stamp} acceptance-check: kept path tests/k.rs is not an existing test\n\
             {stamp} acceptance-check: not approvable\n"
        ),
    )
    .unwrap();
    let read = not_approvable_lines(
        &gh.display().to_string(),
        "o/r",
        &[job(1), job(2), job(3)],
        &AtomicBool::new(false),
    );
    assert_eq!(
        read,
        Some(vec![
            "acceptance-check: kept path tests/k.rs is not an existing test".to_string(),
            "acceptance-check: not approvable".to_string(),
        ])
    );
}
