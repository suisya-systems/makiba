//! Issue 2181: a task dispatched with no Issue is shown with a title in the person's conversation
//! language, written by the light model the way an Issue's words are, and not with the English
//! title the secretary gave `dispatch`.
//!
//! The pass is driven in this process with a stand-in boundary and a stand-in model program, so
//! no `makibad` runs. The sample words are Japanese, written as JSON escapes.

mod common;

use makiba::daemon::prepare::Places;
use makiba::daemon::review::Programs;
use makiba::daemon::translate::{Translate, setting};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::status_local;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(120);
const NOW_MS: i64 = 1_795_514_400_000;
const ENGLISH: &str = "Fix the widget colours";

const MODEL: &str = r#"#!/bin/sh
cat > "@LOG@/stdin"
printf '{"is_error":false,"result":"{\\"title\\":\\"\\u30a6\\u30a3\\u30b8\\u30a7\\u30c3\\u30c8\\u306e\\u8272\\u3092\\u76f4\\u3059\\",\\"summary\\":\\"\\u8272\\u304c\\u623b\\u308a\\u307e\\u3059\\"}"}\n'
"#;

const GH: &str = "#!/bin/sh\necho \"$*\" >> '@LOG@/gh'\nexit 1\n";

const BOUNDARY: &str = r#"#!/bin/sh
while [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    log: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new(language: &str) -> Org {
        let tmp = common::exe::private_folder("task-words-");
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (state, bin, log) = (root.join("state"), root.join("bin"), root.join("log"));
        for d in [&state, &bin, &log] {
            std::fs::create_dir_all(d).unwrap();
        }
        for (name, script) in [("claude", MODEL), ("gh", GH), ("bwrap", BOUNDARY)] {
            common::exe::write(
                &bin.join(name),
                script.replace("@LOG@", &log.to_string_lossy()),
            );
        }
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
            .unwrap();
        w.append_event(&makiba::db::writer::NewEvent {
            kind: "config_set",
            actor: Some("secretary"),
            payload: Some(&json!({"project": "", "key": "conversation_language",
                                  "value": language})),
            ..Default::default()
        })
        .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "s-7",
            project_slug: "acme",
            title: Some(ENGLISH),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        Org {
            _tmp: tmp,
            state,
            log,
            w,
        }
    }

    fn run_pass(&self) {
        let bin = self.log.parent().unwrap().join("bin");
        let programs = Programs {
            other: bin.join("no-codex"),
            same: bin.join("claude"),
            boundary: bin.join("bwrap"),
        };
        let mut t = Translate::new(
            Places::from_env(&self.state),
            programs,
            bin.join("gh").to_string_lossy().into_owned(),
            setting(None),
        )
        .without_waits();
        let started = Instant::now();
        loop {
            t.pass(&self.w).unwrap();
            if !t.busy() {
                break;
            }
            while t.busy() {
                assert!(started.elapsed() < WATCHDOG, "the job hangs");
                std::thread::sleep(Duration::from_millis(5));
                t.pass(&self.w).unwrap();
            }
        }
    }

    fn row(&self) -> Value {
        let status = status_local::read(&self.state.join("state.db")).unwrap();
        let m = screen::model(&status, NOW_MS, &Words::new("ja"));
        m["one_off"][0].clone()
    }
}

#[test]
fn a_task_with_no_issue_is_shown_with_a_title_in_the_conversation_language() {
    let org = Org::new("ja");
    assert_eq!(org.row()["title"], json!(ENGLISH), "before the words");
    org.run_pass();
    let row = org.row();
    assert_eq!(row["task_id"], json!("s-7"), "{row}");
    assert_ne!(row["title"], json!(ENGLISH), "{row}");
    assert!(row["title"].as_str().unwrap().contains('\u{8272}'), "{row}");
    assert_eq!(row["original"], json!(ENGLISH), "{row}");
    let status = status_local::read(&org.state.join("state.db")).unwrap();
    assert!(
        status["issue_words"].to_string().contains("s-7"),
        "{status}"
    );
}

#[test]
fn no_words_are_written_when_the_person_reads_english() {
    let org = Org::new("en");
    org.run_pass();
    assert_eq!(org.row()["title"], json!(ENGLISH));
    assert!(!org.log.join("stdin").exists(), "the model was called");
}
