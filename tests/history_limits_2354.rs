//! Issue 2354: under `repository_mode` limits a missing history rule is told once (with its loss),
//! is not read again on the interval, and `makiba status` shows no line for it; changing the mode
//! back to adapt restores the interval read, the line and the notice.
//!
//! The pass `RequiredChecks::pass` is called by the test, as in `tests/history_rules_reread.rs`; a
//! `gh` stand-in answers the rules of each repository from a file, and the branch protection with
//! a 404. The interval between two reads is zero, so a project that is due is read again by the
//! next pass; what must not be read is shown by the reads of a second project (in adapt), never
//! by time. One test, since it changes the interval in the environment.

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
        let home = common::exe::private_folder("history-limits-2354");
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

    /// No ruleset rule applies to `name`'s default branch.
    fn no_rules(&self, name: &str) {
        let dir = self.home.path().join(name);
        std::fs::write(dir.join("rules.new"), "[]").unwrap();
        std::fs::rename(dir.join("rules.new"), dir.join("rules.json")).unwrap();
    }

    /// The person's `repository_mode` of project `name`.
    fn choose(&self, name: &str, value: &str) {
        self.w
            .append_event(&NewEvent {
                kind: "config_set",
                actor: Some("person"),
                payload: Some(&json!({"project": name, "key": "repository_mode", "value": value})),
                ..Default::default()
            })
            .unwrap();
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

    fn count(&self, like: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM messages WHERE sender = 'makibad'
                 AND recipient = 'secretary' AND kind = 'notice' AND body LIKE ?1",
                [like],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// makibad's notices about the history rules.
    fn notices(&self) -> i64 {
        self.count("%ruleset%")
    }

    /// Those that say what is lost.
    fn loss_notices(&self) -> i64 {
        self.count("%not stopped on GitHub%")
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
}

#[test]
fn under_limits_a_missing_history_rule_is_told_once_and_not_read_or_shown_again() {
    let (a, b) = ("limited", "adapting");
    let x = World::new(&[a, b]);
    x.no_rules(a);
    x.no_rules(b);

    // 1. Mode unset: as today, the line and the notice of each.
    let mut rc = RequiredChecks::from_env();
    x.pass_until(&mut rc, "a first read of each project", || {
        !x.reads(a).is_empty() && !x.reads(b).is_empty()
    });
    assert!(x.shown(a) && x.shown(b));
    assert_eq!(x.status_lines(), 2);
    assert_eq!(x.notices(), 2);
    assert_eq!(x.loss_notices(), 0);

    // 2. The first changes to limits: one read follows, one notice with the loss, no line.
    let na = x.reads(a).len();
    x.choose(a, "limits");
    x.pass_until(&mut rc, "a read after the mode changed", || {
        x.reads(a).len() > na
    });
    assert_eq!(x.loss_notices(), 1);
    assert_eq!(x.notices(), 3);
    assert!(!x.shown(a) && x.shown(b));
    assert_eq!(x.status_lines(), 1);

    // 3. Not read again on the interval while the second is, three times; nothing told again.
    let (na, nb) = (x.reads(a).len(), x.reads(b).len());
    x.pass_until(&mut rc, "three more reads of the adapting project", || {
        x.reads(b).len() >= nb + 3
    });
    assert_eq!(x.reads(a).len(), na);
    assert_eq!(x.loss_notices(), 1);
    assert_eq!(x.notices(), 3);

    // 4. Back to adapt: the interval read, the line and the notice are back.
    x.choose(a, "adapt");
    x.pass_until(&mut rc, "reads after the mode changed back", || {
        x.reads(a).len() >= na + 3
    });
    assert!(x.shown(a));
    assert_eq!(x.status_lines(), 2);
    assert_eq!(x.notices(), 4);
    assert_eq!(x.loss_notices(), 1);
}
