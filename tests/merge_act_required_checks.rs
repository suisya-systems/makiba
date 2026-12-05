//! Issue 900: the merge act judges the default branch's required checks again just before it runs
//! an attempt.
//!
//! With Issue 621 the door refuses a merge request while an expected required check is missing,
//! read in the transaction that records `merge_attempted`. An attempt accepted while the read was
//! whole, followed by a good read that lacks an expected check, must not be sent: the merge pass
//! (`Merge::pass`, called here in process) records it `merge_failed` with `sent` false and makes no
//! gh call. An attempt whose newest good read is whole again is run as before, whatever earlier or
//! failed reads say.
//!
//! The ledger is written straight into a fresh `state.db`. `gh` is a stand-in that writes each call
//! into the case's `calls` file and answers the act's read with a closed pull request, so even an
//! attempt that is run sends nothing: `act` stops at "the pull request is closed".

mod common;

use makiba::daemon::merge::{self, Merge};
use makiba::db::writer::{NewEvent, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

const HEAD: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// The stand-in for `gh`: the case is the `name=` argument of the act's GraphQL read.
const STAND_IN: &str = r#"#!/bin/sh
name=""
for a in "$@"; do
  case "$a" in
    name=*) name=${a#name=} ;;
  esac
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
echo '{"data":{"repository":{"pullRequest":{"id":"PR_1","state":"CLOSED","headRefOid":"cccccccccccccccccccccccccccccccccccccccc","isMergeQueueEnabled":false,"isInMergeQueue":false,"mergeQueueEntry":null,"mergeCommit":null,"mergedAt":null}}}}'
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder. The environment is set once, before any `Merge::new`.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    gh: PathBuf,
    db: PathBuf,
}

impl Case {
    /// A project `name` on `https://github.com/o/<name>`, branch main, expecting `tests` and
    /// `acceptance`.
    fn new(name: &str) -> Case {
        let home = init();
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO projects (slug, display_name, origin_url, default_branch)
                 VALUES (?1, ?1, ?2, 'main')",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let c = Case {
            _tmp: tmp,
            name: name.to_string(),
            gh,
            db,
        };
        c.append(
            "config_set",
            json!({"project": name, "key": "required_checks", "value": "tests,acceptance"}),
        );
        c
    }

    fn append(&self, kind: &str, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap()
    }

    /// A good read of the required checks, as `RequiredChecks::pass` writes it.
    fn read(&self, read: &[&str]) {
        self.append(
            "required_checks_read",
            json!({"project": self.name, "repo": format!("o/{}", self.name), "branch": "main",
                   "ok": true, "read": read}),
        );
    }

    /// A failed read.
    fn read_failed(&self) {
        self.append(
            "required_checks_read",
            json!({"project": self.name, "repo": format!("o/{}", self.name), "branch": "main",
                   "ok": false, "error": "reading the rules: HTTP 500"}),
        );
    }

    /// An attempt of this start, as the door writes it.
    fn attempt(&self) -> i64 {
        self.append(
            "merge_attempted",
            json!({"repo": format!("o/{}", self.name), "pr": 7, "head": HEAD,
                   "method": "squash", "boot": merge::boot()}),
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// Every merge outcome event: kind and payload.
    fn outcomes(&self) -> Vec<(String, Value)> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT kind, payload_json FROM events WHERE kind IN
                 ('merge_done', 'merge_enqueued', 'merge_failed', 'merge_unknown') ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (k, t) = r.unwrap();
                (k, serde_json::from_str(&t).unwrap())
            })
            .collect()
    }

    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn calls(&self) -> Option<String> {
        std::fs::read_to_string(self.gh.join("calls")).ok()
    }

    fn count(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    /// The pass until an outcome is recorded (a 30 s cap only against a hang), then five more
    /// passes that must record nothing.
    fn run_passes(&self) {
        let w = StateWriter::open(&self.db).unwrap();
        let mut m = Merge::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.outcomes().is_empty() {
            m.pass(&w).unwrap();
            assert!(
                Instant::now() < deadline,
                "no outcome within 30 s; calls: {:?}",
                self.calls()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let before = self.count();
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(50));
            m.pass(&w).unwrap();
        }
        assert_eq!(self.count(), before, "five more passes recorded something");
    }
}

#[test]
fn an_attempt_accepted_before_a_read_that_lacks_a_check_is_not_sent() {
    let c = Case::new("lacks-after");
    c.read(&["tests", "acceptance"]);
    let attempt = c.attempt();
    c.read(&["tests"]);

    c.run_passes();

    let outcomes = c.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    let (kind, p) = &outcomes[0];
    assert_eq!(kind, "merge_failed", "{p}");
    assert_eq!(p["attempt"], json!(attempt), "{p}");
    assert_eq!(p["sent"], json!(false), "{p}");
    let why = p["why"].as_str().unwrap_or_default();
    assert!(why.contains("does not require acceptance"), "{p}");
    assert!(
        !c.gh.join("calls").exists(),
        "gh was called: {:?}",
        c.calls()
    );
    let notices = c.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("did not send"), "{}", notices[0]);
    assert!(
        notices[0].contains("does not require acceptance"),
        "{}",
        notices[0]
    );
}

#[test]
fn an_attempt_whose_newest_good_read_is_whole_is_run() {
    let c = Case::new("whole-after");
    c.read(&["tests"]);
    let attempt = c.attempt();
    c.read(&["tests", "acceptance"]);
    c.read_failed();

    c.run_passes();

    let calls = c.calls().unwrap_or_default();
    assert!(
        calls.contains("graphql") && calls.contains("name=whole-after"),
        "the act's read was not made: {calls:?}"
    );
    let outcomes = c.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    let (kind, p) = &outcomes[0];
    assert_eq!(kind, "merge_failed", "{p}");
    assert_eq!(p["attempt"], json!(attempt), "{p}");
    assert_eq!(p["sent"], json!(false), "{p}");
    assert_eq!(p["why"], json!("the pull request is closed"), "{p}");
}
