//! Issue 1571: a ready note that makibad will act on wakes nobody.
//!
//! The "can be queued" notice of a head makibad is going to ask the merge of is held (Issue 1555):
//! no push and no wake line of its own. It is pushed as any other when the task is held, when a
//! merge request already names the head, and for every other verdict. The notice of makibad's own
//! request is held only when the answer is `accepted`.
//!
//! Everything runs in this process: the PR watch's pass on a local origin with a stand-in `gh`
//! (`MAKIBA_GH`), the pass of makibad's own merge requests over a request already recorded, and the
//! delivery pass with a channel that records its pushes and a clock the test moves. Waits are on
//! what is recorded; the time cap is only a watchdog.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::delivery::{Channel, Delivery};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WATCHDOG: Duration = Duration::from_secs(60);
const HALF_HOUR_AND_MORE: Duration = Duration::from_secs(31 * 60);
const PR: i64 = 7;
const HEAD: &str = "1111111111111111111111111111111111111111";
const READY: &str = "can be queued";
const ASKED: &str = "makibad asked for the merge of";

/// The stand-in for `gh`: `pr view` answers the file `pr.json` of the repository's folder; the CI
/// reads of any head are passed and finished.
const STAND_IN: &str = r#"#!/bin/sh
case "$1 $2" in
  "pr view") repo=${5#github.com/} ;;
  "api --paginate") rest=${3#repos/}; owner=${rest%%/*}; rest=${rest#*/}; repo="$owner/${rest%%/*}" ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
case "$*" in
  "pr view"*) cat "$FAKE_GH_DIR/${repo#*/}/pr.json" ;;
  *check-runs*) echo '{"name":"ci","status":"completed","conclusion":"success"}' ;;
  */status*) ;;
  *actions/runs*) echo completed ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in `gh`, the folders and the environment, once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        for d in ["repos", "origins", "answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A channel that reaches the secretary and records what is pushed.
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

/// One organization: a project named `slug` and its run `t1` in use.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    slug: &'static str,
    repo: String,
}

impl Org {
    fn new(slug: &'static str) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let repo = format!("o/{slug}");
        w.ensure_project(slug, None, Some(&format!("https://github.com/{repo}")))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: slug,
            status: Some("review"),
            branch: Some("makiba/t1"),
            ..Default::default()
        })
        .unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            slug,
            repo,
        }
    }

    fn door(&self) -> Door {
        Door::new(
            StateWriter::open(&self.db).unwrap(),
            Arc::new(Stub::new()),
            "claude_code".into(),
        )
    }

    /// The project's repository and origin, and the run's pull request recorded at a head that
    /// holds the base, which `gh` reads open with the merge state `status`. The head.
    fn opened(&self, status: &str) -> String {
        let home = init();
        let origin = home.join("origins").join(self.slug);
        let repo = home.join("repos").join(self.slug);
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        let commit = |name: &str| {
            std::fs::write(repo.join(name), "x\n").unwrap();
            git(&repo, &["add", name]);
            git(&repo, &["commit", "-q", "-m", name]);
        };
        commit("base.txt");
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-q", "-b", "makiba/t1"]);
        commit("change.txt");
        git(&repo, &["push", "-q", "origin", "makiba/t1"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let answers = home.join("answers").join(self.slug);
        std::fs::create_dir_all(&answers).unwrap();
        let view = json!({"state": "OPEN", "mergedAt": null, "mergedBy": null, "headRefOid": head,
                          "mergeCommit": null, "title": "T", "mergeable": "MERGEABLE",
                          "mergeStateStatus": status, "isDraft": false});
        std::fs::write(answers.join("pr.json"), view.to_string()).unwrap();
        prwatch::register(&self.w, "pr_opened", "t1", &self.repo, PR, &head).unwrap();
        head
    }

    /// The PR watch's passes until a notice holding `part` is written; its verdict is `verdict`.
    fn watched_until(&self, part: &str, verdict: &str) {
        let mut watch = PrWatch::from_env();
        let until = Instant::now() + WATCHDOG;
        while self.notices(part) == 0 {
            watch.pass(&self.w).unwrap();
            assert!(Instant::now() < until, "no notice holding {part:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        let got: String = self
            .w
            .conn()
            .query_row(
                "SELECT json_extract(payload_json, '$.verdict') FROM events
                 WHERE kind = 'queue_readiness' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(got, verdict);
    }

    /// The record of makibad's own request, answered with `line`, as the pass writes it from the
    /// command the door stored.
    fn asked(&self, status: &str, line: Value) {
        let args = json!({"action": "request", "repo": self.repo, "pr": PR, "head": HEAD,
                          "method": "squash",
                          "auto": {"task": "t1", "readiness": 1, "after_ms": 0, "waited_ms": 0}});
        self.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, idem, status, result_json)
                 VALUES ('makibad', 'merge', ?1, ?2, ?3, ?4)",
                [
                    args.to_string(),
                    format!("auto-merge:{}#{PR}@{HEAD}", self.repo),
                    status.to_string(),
                    line.to_string(),
                ],
            )
            .unwrap();
        AutoMerge::new(Arc::new(self.door()), Duration::ZERO)
            .pass(&self.w)
            .unwrap();
        assert_eq!(self.notices(ASKED), 1);
    }

    /// The notices to the secretary holding `part`.
    fn notices(&self, part: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
                   AND instr(body, ?1) > 0",
                [part],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Count every message but the notices holding `part` as pushed already, so that only those
    /// can go; then the pushes of one delivery pass whose clock is `ahead`.
    fn pushed(&self, part: &str, ahead: Duration) -> Vec<String> {
        self.w
            .conn()
            .execute(
                "UPDATE event_deliveries SET attempt = 1 WHERE source_event_id NOT IN
                   (SELECT event_id FROM messages WHERE instr(body, ?1) > 0)",
                [part],
            )
            .unwrap();
        let pushes = Arc::new(Mutex::new(Vec::new()));
        Delivery::new(Box::new(Recording(Arc::clone(&pushes))))
            .with_clock(Box::new(move || SystemTime::now() + ahead))
            .pass(&self.w)
            .unwrap();
        std::mem::take(&mut *pushes.lock().unwrap())
    }

    /// The one notice holding `part` is pushed at once.
    fn wakes(&self, part: &str) {
        let got = self.pushed(part, Duration::ZERO);
        assert!(got.len() == 1 && got[0].contains(part), "{got:?}");
    }

    /// The one notice holding `part` is not pushed at once, and goes after half an hour.
    fn waits(&self, part: &str) {
        assert_eq!(self.pushed(part, Duration::ZERO), Vec::<String>::new());
        let got = self.pushed(part, HALF_HOUR_AND_MORE);
        assert!(got.len() == 1 && got[0].contains(part), "{got:?}");
    }
}

#[test]
fn a_ready_note_of_a_head_makibad_will_ask_for_waits() {
    let org = Org::new("ready-1571");
    org.opened("CLEAN");
    org.watched_until(READY, "ready");
    org.waits(READY);
}

#[test]
fn a_ready_note_of_a_held_task_wakes() {
    let org = Org::new("held-1571");
    let secretary = issue_key(&org.w, Role::Secretary, "secretary", None, None).unwrap();
    org.door()
        .handle(
            Some(&secretary),
            "merge",
            json!({"action": "hold", "task": "t1", "reason": "another change lands first"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("merge hold: {e:?}"));
    org.opened("CLEAN");
    org.watched_until(READY, "ready");
    org.wakes(READY);
}

#[test]
fn a_ready_note_of_a_head_a_merge_request_named_wakes() {
    let org = Org::new("named-1571");
    let head = org.opened("CLEAN");
    let args = json!({"action": "request", "repo": org.repo, "pr": PR, "head": head});
    org.w
        .conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status)
             VALUES ('secretary', 'merge', ?1, 'rejected')",
            [args.to_string()],
        )
        .unwrap();
    org.watched_until(READY, "ready");
    org.wakes(READY);
}

#[test]
fn a_note_of_another_verdict_wakes() {
    let org = Org::new("dirty-1571");
    org.opened("DIRTY");
    org.watched_until("it conflicts with its base", "update");
    org.wakes("it conflicts with its base");
}

#[test]
fn the_note_of_an_accepted_request_waits() {
    let org = Org::new("accepted-1571");
    org.asked(
        "accepted",
        json!({"ok": true, "result": {"status": "accepted", "attempt": 3, "warnings": []}}),
    );
    org.waits(ASKED);
}

#[test]
fn the_note_of_every_other_answer_wakes() {
    for (slug, status, line) in [
        (
            "pending-1571",
            "done",
            json!({"ok": true, "result": {"status": "pending", "pending_id": 4}}),
        ),
        (
            "refused-1571",
            "rejected",
            json!({"ok": true, "result": {"status": "refused", "verdict": "ci_failed",
                                          "reason": "CI failed"}}),
        ),
        (
            "unavailable-1571",
            "failed",
            json!({"ok": true, "result": {"status": "unavailable", "verdict": "unavailable",
                                          "reason": "a read failed"}}),
        ),
        (
            "error-1571",
            "failed",
            json!({"ok": false, "error": {"kind": "internal", "message": "it broke"}}),
        ),
    ] {
        let org = Org::new(slug);
        org.asked(status, line);
        org.wakes(ASKED);
    }
}
