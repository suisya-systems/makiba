//! Issue 1971, what the approval goes by beside GitHub's own list of open Issues: a later check
//! outranks the read when GitHub cannot be asked, and a candidate the closing frees is not freed
//! when an open pull request holds it.
//!
//! The range and its read are seeded, the door and the belt's pass run in this process, and `gh`
//! is a stand-in script answering from files; no test reaches the network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::Belt;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `gh issue|pr list` and `gh issue view <n>` from the files of `$FAKE_GH_DIR/<repo name>`; with
/// the file `down` there every call fails.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in "issue view") num=$1; shift ;; esac
repo=
while [ $# -gt 0 ]; do
  case "$1" in --repo) repo=$2 ;; esac
  shift 2
done
dir="$FAKE_GH_DIR/${repo##*/}"
[ -e "$dir/down" ] && { echo "down" >&2; exit 1; }
case "$what" in
  "issue list") cat "$dir/open.json" ;;
  "pr list") if [ -e "$dir/prs.json" ]; then cat "$dir/prs.json"; else echo '[]'; fi ;;
  "issue view") cat "$dir/issue-$num.json" ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
"#;

/// The folder of the stand-in and its answers; the environment is set before any thread starts.
fn home() -> &'static Path {
    static HOME: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &HOME
        .get_or_init(|| {
            let tmp = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(tmp.path()).unwrap();
            common::exe::write(
                &root.join("gh"),
                common::issue_authors::answers(
                    STAND_IN,
                    common::issue_authors::Known::PerRepository,
                ),
            );
            // SAFETY: before this call returns no test of this file has started a thread.
            unsafe {
                std::env::set_var("MAKIBA_GH", root.join("gh"));
                std::env::set_var("FAKE_GH_DIR", &root);
                std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "0");
                std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            }
            (tmp, root)
        })
        .1
}

/// A project `slug` with a proposed range of the Issues of `rows` and one complete read of it,
/// each row an Issue, whether admitted and why left out.
struct Seeded {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    answers: PathBuf,
    id: i64,
    read: i64,
}

impl Seeded {
    fn new(slug: &str, rows: &[(i64, bool, Option<&str>)]) -> Seeded {
        let answers = home().join(slug);
        std::fs::create_dir_all(&answers).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let issues: Vec<i64> = rows.iter().map(|r| r.0).collect();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by)
                 VALUES (?1, ?2, 1, 2, 'Do it.', 'secretary')",
                params![project, json!(issues).to_string()],
            )
            .unwrap();
        let id = w.conn().last_insert_rowid();
        let read = w
            .append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(&json!({"range_id": id, "complete": true, "through": 0,
                                      "repo": format!("o/{slug}")})),
                ..Default::default()
            })
            .unwrap();
        for (position, (issue, admitted, why)) in rows.iter().enumerate() {
            w.conn()
                .execute(
                    "INSERT INTO range_candidates (range_id, read_id, position, issue, title,
                       body, admitted, left_out_why)
                     VALUES (?1, ?2, ?3, ?4, 'T', '', ?5, ?6)",
                    params![id, read, position as i64, issue, admitted, why],
                )
                .unwrap();
        }
        Seeded {
            _tmp: tmp,
            db,
            answers,
            id,
            read,
        }
    }

    fn answer(&self, file: &str, value: Value) {
        std::fs::write(self.answers.join(file), value.to_string()).unwrap();
    }

    fn approve(&self) -> Response {
        let w = StateWriter::open(&self.db).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, std::sync::Arc::new(Stub::new()), "fake".into());
        door.handle(
            Some(&person),
            "range",
            json!({"action": "approve", "id": self.id, "read": self.read,
                   "approval_mode": "human"}),
            None,
            true,
        )
    }

    fn issues(&self) -> String {
        StateWriter::open(&self.db)
            .unwrap()
            .conn()
            .query_row(
                "SELECT issues_json FROM ranges WHERE id = ?1",
                [self.id],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// An Issue the read found closed, reopened and seen open by a later check, stays in the range
/// when GitHub cannot be asked at the approval.
#[test]
fn a_later_check_outranks_the_read_when_github_is_down() {
    let s = Seeded::new("reopened", &[(41, true, None), (42, false, Some("closed"))]);
    s.answer("open.json", json!([{"number": 41}, {"number": 42}]));
    let w = StateWriter::open(&s.db).unwrap();
    let mut belt = Belt::from_env(s.answers.clone());
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        belt.pass(&w).unwrap();
        let checks: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'range_issues_closed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // A check that records nothing leaves no mark, so the wait ends by the cap there.
        if checks > 0 || Instant::now() > until {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(belt);
    std::fs::write(s.answers.join("down"), "").unwrap();
    let done = s.approve().expect("approved");
    assert_eq!(done["closed_left_out"], json!([]), "{done}");
    assert_eq!(s.issues(), "[41,42]");
}

/// A dependency outside the range that closed frees a candidate as one inside does, and is not
/// named as left out of the range.
#[test]
fn a_wait_for_issues_outside_the_range_is_asked_too() {
    let s = Seeded::new(
        "outside",
        &[(41, false, Some("waits_for #42 #43")), (42, true, None)],
    );
    s.answer("open.json", json!([{"number": 41}]));
    s.answer("issue-42.json", json!({"state": "CLOSED"}));
    s.answer("issue-43.json", json!({"state": "CLOSED"}));
    let done = s.approve().expect("#41 is open and waits for nothing");
    assert_eq!(done["closed_left_out"], json!([42]), "{done}");
    assert_eq!(s.issues(), "[41]");
}

/// An Issue the read found closed and a check finds open again has the range read anew, so it is
/// admitted and no longer shown as closed.
#[test]
fn a_reopened_issue_has_the_range_read_again() {
    let s = Seeded::new("back", &[(41, true, None), (42, false, Some("closed"))]);
    s.answer(
        "open.json",
        json!([{"number": 42, "title": "Back", "body": "Something.", "labels": [],
                "comments": [], "createdAt": "2026-11-01T00:00:00Z"}]),
    );
    s.answer(
        "issue-41.json",
        json!({"state": "CLOSED", "title": "Done", "body": ""}),
    );
    let w = StateWriter::open(&s.db).unwrap();
    let mut belt = Belt::from_env(s.answers.clone());
    let row = |issue: i64| -> (bool, Option<String>) {
        w.conn()
            .query_row(
                "SELECT admitted, left_out_why FROM range_candidates
                 WHERE range_id = ?1 AND issue = ?2",
                params![s.id, issue],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    let until = Instant::now() + Duration::from_secs(20);
    while !row(42).0 {
        assert!(Instant::now() < until, "#42 is still {:?}", row(42));
        belt.pass(&w).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(row(41), (false, Some("closed".into())));
}

/// A candidate that waited only for a closed Issue but has an open pull request is admitted by no
/// read, so the approval is refused and names the pull request.
#[test]
fn a_freed_candidate_with_an_open_pull_request_does_not_count() {
    let s = Seeded::new(
        "haspr",
        &[(41, false, Some("waits_for #42")), (42, true, None)],
    );
    s.answer("open.json", json!([{"number": 41}]));
    s.answer("issue-42.json", json!({"state": "CLOSED"}));
    s.answer(
        "prs.json",
        json!([{"number": 9, "closingIssuesReferences": [{"number": 41}]}]),
    );
    let refused = format!("{:?}", s.approve().expect_err("nothing can be dispatched"));
    assert!(
        refused.contains("admits no Issue") && refused.contains("#41: open_pr #9"),
        "{refused}"
    );
}
