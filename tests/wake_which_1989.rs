//! Issue 1989: a CI-passed notice whose merge sentence leaves the secretary nothing to do wakes
//! nobody by itself; one that needs its judgment still does.
//!
//! After a head's CI passed, makibad judges whether it can be queued and tells the secretary (or
//! asks for the merge itself). The CI-passed notice names the merge state of the head: `ready`,
//! `behind` and `unknown` (not read, or not computed yet) are held, that is pushed only with the
//! next message that wakes the secretary or after the held age. `blocked`, `conflict`, `draft`
//! and a pull request not followed need its judgment and are pushed at once.
//!
//! Everything runs in this process on a state database of its own: the PR watch with a stand-in
//! `gh` that answers the state read of each repository from a file, and the delivery pass with a
//! channel that records its pushes and a clock the test moves.

mod common;

use makiba::agents::fake::Fake;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WAIT: Duration = Duration::from_secs(30);
const MINUTE: Duration = Duration::from_secs(60);

const STAND_IN: &str = r#"#!/bin/sh
all="$*"
case "$1 $2" in
  "pr view")
    num=$3; shift 3; repo=
    while [ $# -gt 0 ]; do
      case "$1" in
        --repo) repo=${2#github.com/}; shift 2 ;;
        --json) shift 2 ;;
        *) echo "unexpected argument: $1" >&2; exit 2 ;;
      esac
    done ;;
  "api --paginate")
    path=$3
    rest=${path#repos/}
    owner=${rest%%/*}; rest=${rest#*/}
    repo="$owner/${rest%%/*}" ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
esac
dir="$FAKE_GH_DIR/${repo%%/*}_${repo#*/}"
mkdir -p "$dir"
case "$all" in
  "pr view"*)
    f="$dir/pr-$num.json"
    if [ -e "$f" ]; then sleep 0.3; cat "$f"; else echo "not found" >&2; exit 1; fi ;;
  *check-runs*) echo '{"name":"ci","status":"completed","conclusion":"success"}' ;;
  */status*) ;;
  *actions/runs*) echo completed ;;
  *) echo "unexpected call: $all" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();

fn answers() -> PathBuf {
    HOME.get_or_init(|| {
        let home = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        let answers = root.join("answers");
        std::fs::create_dir_all(&answers).unwrap();
        // SAFETY: set once, before any test of this file starts a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", &answers);
            // A passed result waits three intervals for a read of its head. The stand-in answers
            // the state read 0.3 s late (a loaded runner does as much), so the wait outlasts it.
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "1000");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "3000");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
        (home, answers)
    })
    .1
    .clone()
}

struct Recording(Arc<Mutex<Vec<String>>>);

impl Channel for Recording {
    fn reaches(&self, recipient: &str) -> bool {
        recipient == "secretary"
    }

    fn push(&self, _recipient: &str, text: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

fn open(head: &str, status: &str, draft: bool) -> Value {
    let mergeable = if status == "DIRTY" {
        "CONFLICTING"
    } else {
        "MERGEABLE"
    };
    json!({"state": "OPEN", "mergedAt": null, "mergedBy": null, "headRefOid": head,
           "mergeCommit": null, "title": "T", "mergeable": mergeable,
           "mergeStateStatus": status, "isDraft": draft})
}

/// The result of one case: the CI-passed notice, whether it is held, what a delivery pass pushed
/// at once, and what one 31 minutes later pushed.
struct Seen {
    body: String,
    held: bool,
    now: String,
    late: String,
}

/// A pull request of its own repository at a head whose CI passed and whose merge state is
/// `status` (`None`: no state poller reads it, the pull request is not followed). The one notice
/// to the secretary is awaited, then the delivery pass runs.
fn case(name: &str, status: Option<(&str, bool)>) -> Seen {
    let answers = answers();
    let repo = format!("o/{name}");
    let head = "3".repeat(40);
    let dir = answers.join(repo.replace('/', "_"));
    std::fs::create_dir_all(&dir).unwrap();
    if let Some((status, draft)) = status {
        let tmp = dir.join("pr-5.json.tmp");
        std::fs::write(&tmp, open(&head, status, draft).to_string()).unwrap();
        std::fs::rename(&tmp, dir.join("pr-5.json")).unwrap();
    }
    let db = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&db.path().join("state.db")).unwrap();
    let project = w
        .ensure_project("p", None, Some(&format!("https://github.com/{repo}")))
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO runs (task_id, project_id, pattern, title, status)
             VALUES ('t', ?1, 'B', 't', 'review')",
            [project],
        )
        .unwrap();
    prwatch::register(&w, "pr_opened", "t", &repo, 5, &head).unwrap();
    let mut watch = PrWatch::from_env();
    let prefix = format!("CI passed for {repo}#5 at {}:", &head[..7]);
    let until = Instant::now() + WAIT;
    let row = loop {
        watch.pass(&w).unwrap();
        let row: Option<(String, bool)> = w
            .conn()
            .query_row(
                "SELECT m.body, COALESCE(json_extract(e.payload_json, '$.held'), 0)
                 FROM messages m JOIN events e ON e.id = m.event_id
                 WHERE m.recipient = 'secretary' AND m.kind = 'notice'
                   AND instr(m.body, ?1) = 1",
                [&prefix],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        if let Some(row) = row {
            break row;
        }
        assert!(Instant::now() < until, "{name}: no CI-passed notice");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        status.is_none() || !row.0.contains("(not read)"),
        "{name}: written before the merge state was read: {}",
        row.0
    );
    let pushes: Arc<Mutex<Vec<String>>> = Arc::default();
    let delivery = |ahead: Duration| {
        Delivery::new(Box::new(Recording(Arc::clone(&pushes))))
            .with_clock(Box::new(move || SystemTime::now() + ahead))
            .with_agent(Box::new(Fake::new(
                Path::new("agent"),
                Path::new("record"),
                &[],
            )))
    };
    delivery(Duration::ZERO).pass(&w).unwrap();
    let now = pushes.lock().unwrap().join("\n");
    pushes.lock().unwrap().clear();
    delivery(31 * MINUTE).pass(&w).unwrap();
    let late = pushes.lock().unwrap().join("\n");
    Seen {
        body: row.0,
        held: row.1,
        now,
        late,
    }
}

/// A head the secretary has nothing to do about wakes nobody by itself, and is not lost: it goes
/// once the held age is over.
fn assert_held(name: &str, status: Option<(&str, bool)>) {
    let s = case(name, status);
    assert!(s.held, "{name}: {}", s.body);
    assert!(
        !s.now.contains("CI passed for"),
        "{name}: pushed at once: {}",
        s.now
    );
    assert!(
        s.late.contains("CI passed for"),
        "{name}: never pushed: {}",
        s.late
    );
}

/// A head that needs the secretary's judgment is pushed at once.
fn assert_wakes(name: &str, status: Option<(&str, bool)>) {
    let s = case(name, status);
    assert!(!s.held, "{name}: {}", s.body);
    assert!(
        s.now.contains("CI passed for"),
        "{name}: not pushed: {}",
        s.now
    );
}

#[test]
fn a_passed_head_needs_the_secretary_only_where_its_merge_state_asks_for_judgment() {
    assert_held("clean", Some(("CLEAN", false)));
    assert_held("behind", Some(("BEHIND", false)));
    assert_held("unknown", Some(("UNKNOWN", false)));
    assert_wakes("dirty", Some(("DIRTY", false)));
    assert_wakes("blocked", Some(("BLOCKED", false)));
    assert_wakes("draft", Some(("CLEAN", true)));
}
