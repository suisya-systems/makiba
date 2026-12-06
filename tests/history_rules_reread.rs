//! Issue 1460: the history rules line of `makiba status` goes away without a restart of makibad,
//! once the person has added the ruleset, also when no pull request of the project is followed.
//!
//! The pass `RequiredChecks::pass` is called by the test, as in `tests/history_ruleset.rs`; a `gh`
//! stand-in answers the rules of each repository from a file, and the branch protection with a
//! 404. Two projects, neither with a pull request. The interval between two reads is zero until
//! the last step, so a project that is due is read again by the next pass; what must not be read
//! is shown by the reads of the other project, never by time. One test, since it changes the
//! interval in the environment.

mod common;

use makiba::daemon::required_checks::{RequiredChecks, history_line};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const INTERVAL: &str = "MAKIBA_REQUIRED_CHECKS_INTERVAL_MS";

/// The stand-in for `gh`: the folder of a repository `o/<name>` is `<name>`.
const STAND_IN: &str = r#"#!/bin/sh
name=""
for a in "$@"; do
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
done
dir="$FAKE_GH_DIR/$name"
case "$*" in
  *protection/required_status_checks*)
    echo '{"message":"Branch not protected","status":"404"}'
    echo "gh: Branch not protected (HTTP 404)" >&2; exit 1 ;;
  *rules/branches/*)
    if [ -e "$dir/rules.fail" ]; then
      echo '{"message":"Server Error","status":"500"}'; echo "gh: Server Error (HTTP 500)" >&2; exit 1
    fi
    cat "$dir/rules.json"; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

struct World {
    home: tempfile::TempDir,
    state: PathBuf,
    w: StateWriter,
}

impl World {
    fn new(projects: &[&str]) -> World {
        let home = common::exe::private_folder("history-rules-reread");
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: this binary's only test, before any thread of it runs.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var(INTERVAL, "0");
        }
        let state = home.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        for name in projects {
            std::fs::create_dir_all(home.path().join(name)).unwrap();
            w.upsert_run(&RunUpsert {
                task_id: &format!("t-{name}"),
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
            w.conn()
                .execute(
                    "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                    [*name, &format!("https://github.com/o/{name}")],
                )
                .unwrap();
        }
        World { home, state, w }
    }

    /// The types of the ruleset rules that apply to `name`'s default branch.
    fn rules(&self, name: &str, types: &[&str]) {
        let rules: Vec<Value> = types.iter().map(|t| json!({"type": t})).collect();
        // A read may run meanwhile: it sees the old file or the new one, whole.
        let dir = self.home.path().join(name);
        std::fs::write(dir.join("rules.new"), json!(rules).to_string()).unwrap();
        std::fs::rename(dir.join("rules.new"), dir.join("rules.json")).unwrap();
    }

    /// The rules read of `name` fails (`on`) or answers again.
    fn failing(&self, name: &str, on: bool) {
        let f = self.home.path().join(name).join("rules.fail");
        if on {
            std::fs::write(f, "").unwrap();
        } else {
            std::fs::remove_file(f).unwrap();
        }
    }

    /// The reads recorded of project `name`, oldest first.
    fn reads(&self, name: &str) -> Vec<Value> {
        let mut st = self
            .w
            .conn()
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'required_checks_read' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str::<Value>(&t.unwrap()).unwrap())
            .filter(|v| v["project"] == json!(name))
            .collect()
    }

    /// Passes of `rc` until `done`; the cap is only a hang watchdog.
    fn pass_until(&self, rc: &mut RequiredChecks, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            rc.pass(&self.w).unwrap();
            if done() {
                return;
            }
            assert!(Instant::now() < deadline, "not within 30 s: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// makibad's notices about the history rules.
    fn notices(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE sender = 'makibad'
                 AND recipient = 'secretary' AND kind = 'notice' AND body LIKE '%ruleset%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Whether the history rules line of project `name` is shown.
    fn shown(&self, name: &str) -> bool {
        history_line(self.w.conn(), name).is_some()
    }

    /// The lines about the history rules in the person's `makiba status`.
    fn status_lines(&self) -> usize {
        let out = Command::new(MAKIBA)
            .arg("status")
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("projects:"), "{text}");
        text.matches("history rules of main:").count()
    }

    /// A merge of the task of project `name`, as makibad records it.
    fn landing(&self, name: &str) {
        self.w
            .append_event(&NewEvent {
                kind: "pr_merged",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": format!("o/{name}"), "pr": 1})),
                run_task_id: Some(&format!("t-{name}")),
                ..Default::default()
            })
            .unwrap();
    }
}

#[test]
fn the_history_rules_line_goes_away_without_a_restart_or_a_pull_request() {
    let (a, b) = ("added", "bare");
    let x = World::new(&[a, b]);
    x.rules(a, &[]);
    x.rules(b, &[]);

    // 1. Neither project has the rules: the line under each, one notice each.
    let mut rc = RequiredChecks::from_env();
    x.pass_until(&mut rc, "a first read of each project", || {
        !x.reads(a).is_empty() && !x.reads(b).is_empty()
    });
    assert!(x.shown(a) && x.shown(b));
    assert_eq!(x.status_lines(), 2);
    assert_eq!(x.notices(), 2);

    // 2. A read of the first one's rules that fails keeps its line; then its ruleset is there, and
    //    the same watch, with no pull request followed, takes the line away.
    x.failing(a, true);
    x.pass_until(&mut rc, "a read whose rules read failed", || {
        x.reads(a)
            .last()
            .is_some_and(|r| r.get("history_missing").is_none())
    });
    assert!(x.shown(a));
    x.rules(a, &["deletion", "non_fast_forward"]);
    x.failing(a, false);
    x.pass_until(&mut rc, "a read that finds the added rules", || {
        x.reads(a)
            .last()
            .is_some_and(|r| r["history_missing"] == json!([]))
    });
    assert!(!x.shown(a) && x.shown(b));
    assert_eq!(x.status_lines(), 1);
    assert_eq!(x.notices(), 2);

    // 3. With its rules there, the first is not read again while the second is, three times.
    let (na, nb) = (x.reads(a).len(), x.reads(b).len());
    x.pass_until(&mut rc, "three more reads of the bare project", || {
        x.reads(b).len() >= nb + 3
    });
    assert_eq!(x.reads(a).len(), na);
    assert_eq!(x.notices(), 2);

    // 4. At the default interval a missing rule is not read again at once: the second is read by
    //    the new watch's start only, while three landings have the first read three times more.
    drop(rc);
    // SAFETY: the watch's thread ended with it; no other thread of this binary reads it.
    unsafe { std::env::remove_var(INTERVAL) };
    let mut rc = RequiredChecks::from_env();
    let (na, nb) = (x.reads(a).len(), x.reads(b).len());
    x.pass_until(&mut rc, "the reads of the start", || {
        x.reads(a).len() > na && x.reads(b).len() > nb
    });
    for k in 2..=4 {
        x.landing(a);
        x.pass_until(&mut rc, "a read after a landing", || {
            x.reads(a).len() >= na + k
        });
    }
    assert_eq!(x.reads(a).len(), na + 4);
    assert_eq!(x.reads(b).len(), nb + 1);
}
