//! Issue 242: a ruleset on each project's default branch that blocks force pushes and restricts
//! deletion holds line L-K3 on the server ("no history-breaking change reaches the remote"),
//! whoever asks. The person applies it on GitHub; makibad reads whether it is there and says so.
//!
//! The required checks' watch (Issue 621, `RequiredChecks::pass`) already reads every page of
//! `rules/branches/<branch>` for each active project, right after its registration too. Here a
//! `gh` stand-in answers that read with the case's pages, and the branch protection's read with a
//! 404 (no protection) or a 403 (no Administration read). The pass is called by the test, as in
//! `tests/required_checks_watch.rs`; a new `RequiredChecks` stands for a restart of makibad.
//!
//! The cases: both rules missing -> one notice naming both, the status field and line; the same
//! answer after a restart -> no second notice; both rules there (on two pages) -> an empty list
//! and no line; one rule missing -> a second notice naming only it. A refused protection read
//! still reads the rules; a failed rules read tells nothing.

mod common;

use makiba::daemon::required_checks::RequiredChecks;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// The stand-in for `gh`: the case's folder is named after the repository (`o/<name>`).
const STAND_IN: &str = r#"#!/bin/sh
name=""
for a in "$@"; do
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
  esac
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
case "$*" in
  *protection/required_status_checks*)
    if [ -e "$dir/protection.403" ]; then
      echo '{"message":"Resource not accessible by integration","status":"403"}'
      echo "gh: Resource not accessible by integration (HTTP 403)" >&2; exit 1
    fi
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

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| common::exe::private_folder("history-ruleset"));
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    gh: PathBuf,
    state: PathBuf,
    db: PathBuf,
}

impl Case {
    /// A project `name` whose origin is `https://github.com/o/<name>`, with no expected set.
    fn new(name: &str) -> Case {
        let home = init();
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        Case {
            _tmp: tmp,
            name: name.to_string(),
            gh,
            state,
            db,
        }
    }

    /// The rules that apply to main, one JSON array per page.
    fn rules(&self, pages: &[Value]) {
        let text: String = pages.iter().map(|p| format!("{p}\n")).collect();
        std::fs::write(self.gh.join("rules.json"), text).unwrap();
    }

    /// A marker file of the stand-in on (`on`) or off.
    fn mark(&self, file: &str, on: bool) {
        let f = self.gh.join(file);
        if on {
            std::fs::write(&f, "").unwrap();
        } else {
            let _ = std::fs::remove_file(&f);
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn reads(&self) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'required_checks_read' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    /// makibad's notices to the secretary about the history rules.
    fn notices(&self) -> Vec<String> {
        let db = self.conn();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
                 AND kind = 'notice' AND body LIKE '%ruleset%' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// A new watch (a start of makibad), passed until one more read is recorded; that read.
    fn read_after_start(&self) -> Value {
        let k = self.reads().len();
        let mut rc = RequiredChecks::from_env();
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            rc.pass(&w).unwrap();
            let reads = self.reads();
            if reads.len() > k {
                return reads[k].clone();
            }
            assert!(Instant::now() < deadline, "no read {} within 30 s", k + 1);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The project's `required_checks` of the read surface (`makiba status --json`).
    fn surface(&self) -> Value {
        let v = makiba::status_local::read(&self.db).unwrap();
        v["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["slug"] == json!(self.name))
            .unwrap_or_else(|| panic!("no project {} in {v}", self.name))["required_checks"]
            .clone()
    }

    /// The text of the person's `makiba status`.
    fn status_text(&self) -> String {
        let out = Command::new(MAKIBA)
            .arg("status")
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

fn rule(kind: &str) -> Value {
    json!({"type": kind, "ruleset_source_type": "Repository", "ruleset_source": "o/x",
           "ruleset_id": 1})
}

fn checks_rule() -> Value {
    json!({"type": "required_status_checks", "parameters": {
        "strict_required_status_checks_policy": false,
        "required_status_checks": [{"context": "tests"}]}})
}

#[test]
fn a_default_branch_without_the_history_rules_is_told_once_and_shown() {
    let c = Case::new("told");

    // 1. Neither rule: one notice naming both, the status field and its line.
    c.rules(&[json!([checks_rule()])]);
    let first = c.read_after_start();
    assert_eq!(first["ok"], json!(true), "{first}");
    assert_eq!(first["history_rules"], json!([]), "{first}");
    assert_eq!(
        first["history_missing"],
        json!(["deletion", "non_fast_forward"]),
        "{first}"
    );
    assert_eq!(first["history_noticed"], json!(true), "{first}");
    let notices = c.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    for part in [
        "main",
        "o/told",
        "L-K3",
        "\"Restrict deletions\"",
        "\"Block force pushes\"",
    ] {
        assert!(notices[0].contains(part), "{part}: {}", notices[0]);
    }
    assert_eq!(
        c.surface()["history_missing"],
        json!(["deletion", "non_fast_forward"])
    );
    let text = c.status_text();
    assert!(
        text.contains(
            "history rules of main: no active ruleset rule \"Restrict deletions\" and \"Block force pushes\""
        ),
        "{text}"
    );

    // 2. A restart, the same answer: nothing told again.
    let second = c.read_after_start();
    assert_eq!(
        second["history_missing"],
        json!(["deletion", "non_fast_forward"]),
        "{second}"
    );
    assert_eq!(second["history_noticed"], json!(false), "{second}");
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());

    // 3. Both rules, on two pages: nothing missing, no line, nothing told.
    c.rules(&[
        json!([checks_rule(), rule("non_fast_forward")]),
        json!([rule("deletion")]),
    ]);
    let whole = c.read_after_start();
    assert_eq!(whole["history_missing"], json!([]), "{whole}");
    assert_eq!(
        whole["history_rules"],
        json!(["deletion", "non_fast_forward"]),
        "{whole}"
    );
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());
    assert_eq!(c.surface()["history_missing"], json!([]));
    let text = c.status_text();
    assert!(text.contains("projects:"), "{text}");
    assert!(!text.contains("history rules"), "{text}");

    // 4. Deletion no longer restricted: a second notice, naming only that rule.
    c.rules(&[json!([rule("non_fast_forward")])]);
    let one = c.read_after_start();
    assert_eq!(one["history_missing"], json!(["deletion"]), "{one}");
    let notices = c.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices[1].contains("\"Restrict deletions\""),
        "{}",
        notices[1]
    );
    assert!(!notices[1].contains("Block force pushes"), "{}", notices[1]);
    assert_eq!(c.surface()["history_missing"], json!(["deletion"]));
    let text = c.status_text();
    assert!(
        text.contains("history rules of main: no active ruleset rule \"Restrict deletions\" ("),
        "{text}"
    );
}

#[test]
fn a_refused_protection_read_still_reads_the_history_rules() {
    let c = Case::new("refused");
    c.mark("protection.403", true);
    c.rules(&[json!([checks_rule()])]);
    let read = c.read_after_start();
    assert_eq!(read["ok"], json!(false), "{read}");
    assert!(
        read["error"].as_str().is_some_and(|e| e.contains("403")),
        "{read}"
    );
    assert_eq!(
        read["history_missing"],
        json!(["deletion", "non_fast_forward"]),
        "{read}"
    );
    assert_eq!(c.notices().len(), 1, "{:?}", c.notices());
    assert_eq!(
        c.surface()["history_missing"],
        json!(["deletion", "non_fast_forward"])
    );
}

#[test]
fn a_failed_rules_read_tells_nothing_of_the_history_rules() {
    let c = Case::new("failed");
    c.mark("rules.fail", true);
    let read = c.read_after_start();
    assert_eq!(read["ok"], json!(false), "{read}");
    assert!(read.get("history_missing").is_none(), "{read}");
    assert!(c.notices().is_empty(), "{:?}", c.notices());
    assert_eq!(c.surface()["history_missing"], Value::Null);
}
