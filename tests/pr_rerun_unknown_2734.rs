//! Issue 2734: what is left after `pr` with `failed_jobs` true could not learn whether GitHub took
//! its rerun.
//!
//! - An acceptance approval the person signs meanwhile is a request of its own. Its steps read the
//!   head's runs anew once the verb has ended: GitHub's list says whether the rerun was taken, and
//!   a run that still shows the old failed attempt is rerun for the approval, once. If they waited
//!   for the verb's rerun instead, an approval whose rerun GitHub never got would wait for good.
//! - What `gh` said is left out of the answer and the record when it holds a private string.
//!
//! The door and the approval's steps are called in this process; `gh` is a stand-in (`MAKIBA_GH`)
//! that logs each call and waits, on a rerun, while the file `hold` is there.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::approved_steps::ApprovedSteps;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::hooks::private_strings::{self, Kind, Known};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const H: &str = "1111111111111111111111111111111111111111";
const SECRET: &str = "quiet-otter-host-77";

/// Repository `o/taken`: GitHub took the verb's rerun, whose answer was lost; `o/lost`: it did not.
const STAND_IN: &str = r#"#!/bin/sh
case "$*" in *o/taken*) name=taken ;; *) name=lost ;; esac
dir="$FAKE_GH_DIR/$name"
case "$*" in
  "pr view"*)
    echo '{"number":7,"url":"https://github.com/o/'$name'/pull/7","baseRefName":"main","headRefOid":"1111111111111111111111111111111111111111","headRefName":"feature"}' ;;
  *rerun-failed-jobs*)
    echo post >> "$dir/calls"
    while [ -e "$dir/hold" ]; do sleep 0.02; done
    if [ ! -e "$dir/answers" ]; then echo "error connecting to quiet-otter-host-77" >&2; exit 1; fi ;;
  *actions/runs*) echo runs >> "$dir/calls"; cat "$dir/runs" ;;
  *comments*) echo '"approved"' ;;
  *) exit 2 ;;
esac
"#;

fn run(attempt: i64, status: &str, end: Option<&str>) -> String {
    let v = json!({"id": 11, "run_attempt": attempt, "status": status, "conclusion": end,
                   "event": "push", "head_sha": H});
    format!("{v}\n")
}

/// The verb's rerun of `o/<name>` ends with no answer, and an approval came while it was sent;
/// then the approval's steps go on, with GitHub's list as `after`. The reruns sent in all.
fn approval_after_an_unknown_outcome(dir: &Path, name: &str, after: &str) -> usize {
    let repo = format!("o/{name}");
    let url = format!("https://github.com/{repo}");
    let (clone, gh) = (dir.join("repos").join(name), dir.join("answers").join(name));
    std::fs::create_dir_all(&clone).unwrap();
    std::fs::create_dir_all(&gh).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["remote", "add", "origin", &url],
    ] {
        let git = Command::new("git").current_dir(&clone).args(args).status();
        assert!(git.unwrap().success());
    }
    let state = dir.join(name);
    std::fs::create_dir_all(&state).unwrap();
    let known = Known {
        kind: Kind::Host,
        value: SECRET.into(),
    };
    private_strings::write(&state.join("git-hooks"), &[known]).unwrap();
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: name,
        title: Some("T"),
        status: Some("in_use"),
        branch: Some("feature"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute("UPDATE projects SET origin_url = ?1", [&url])
        .unwrap();
    prwatch::register(&w, "pr_opened", "t1", &repo, 7, H).unwrap();
    let ended = "UPDATE pr_watches SET status = 'completed',
                   finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')";
    w.conn().execute(ended, []).unwrap();
    let event = |kind: &str, payload: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    };
    event(
        "ci_completed",
        json!({"repo": repo, "pr": 7, "head_oid": H, "status": "failed"}),
    );
    std::fs::write(gh.join("runs"), run(1, "completed", Some("failure"))).unwrap();
    let seen = |kind: &str| {
        let calls = std::fs::read_to_string(gh.join("calls")).unwrap_or_default();
        calls.lines().filter(|l| *l == kind).count()
    };

    let own = StateWriter::open(&db).unwrap();
    let key = issue_key(&own, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(own, Arc::new(Stub::new()), "fake".into());
    let args = json!({"state": "rerun", "repo": repo, "pr": 7, "head": H, "task": "t1",
                      "failed_jobs": true});
    std::fs::write(gh.join("hold"), "").unwrap();
    let e = std::thread::scope(|s| {
        let asked = s.spawn(|| door.handle(Some(&key), "pr", args, Some("a"), true));
        let end = Instant::now() + Duration::from_secs(60);
        while seen("post") == 0 && !asked.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        let approval = json!({"repo": repo, "github_repo": repo, "pr": 7, "head": H,
                              "method": "squash", "pending_id": 41, "comment": "approved",
                              "task_id": "t1"});
        event("acceptance_approved", approval);
        std::fs::remove_file(gh.join("hold")).unwrap();
        asked.join().unwrap().unwrap_err()
    });
    assert_eq!(e.kind, ErrorKind::Unavailable, "{e:?}");
    assert!(e.message.contains("it may have been rerun"), "{e:?}");
    assert!(!e.message.contains(SECRET), "{e:?}");
    let kept: String = w
        .conn()
        .query_row(
            "SELECT (SELECT group_concat(result_json) FROM commands)
                 || (SELECT group_concat(payload_json) FROM events)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(kept.contains("not_known"), "{kept}");
    assert!(!kept.contains(SECRET), "{kept}");

    std::fs::write(gh.join("runs"), after).unwrap();
    std::fs::write(gh.join("answers"), "").unwrap();
    let mut steps = ApprovedSteps::new().again(Duration::ZERO);
    for _ in 0..8 {
        steps.pass(&w).unwrap();
        steps.settle();
    }
    assert!(seen("runs") > 1, "the approval's steps read no list");
    seen("post")
}

#[test]
fn an_approval_goes_by_a_new_list_and_not_by_an_unknown_outcome() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(tmp.path()).unwrap();
    let gh = dir.join("gh");
    common::exe::write(&gh, STAND_IN);
    // SAFETY: the one test of this file, before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_GH", &gh);
        std::env::set_var("FAKE_GH_DIR", dir.join("answers"));
        std::env::set_var("MAKIBA_REPOS_DIR", dir.join("repos"));
    }
    // GitHub took the verb's rerun: its list shows the new attempt, and nothing is sent again.
    let taken = run(2, "in_progress", None);
    assert_eq!(approval_after_an_unknown_outcome(&dir, "taken", &taken), 1);
    // GitHub never got it: the approval's own rerun is sent, once.
    let lost = run(1, "completed", Some("failure"));
    assert_eq!(approval_after_an_unknown_outcome(&dir, "lost", &lost), 2);
}
