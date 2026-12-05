//! Issue 986: `makiba screen --lang` is read the way makibad reads its environment's language
//! (src/daemon/language.rs, `environment_language`): cut at `_`, `.` or `@`, lower-cased, `C` and
//! `POSIX` English; and, a frame's language tag being written with `-`, cut at `-` too. So `JA`,
//! `ja_JP.UTF-8`, `ja_JP` and `ja-JP` give the Japanese words, and `C` the English ones, for both
//! `model` and `history`.
//!
//! No `makibad` runs here: the ledger is written with `StateWriter`, and each expected value is
//! computed from the read surface the real binary prints under the same environment.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Org {
    fn new() -> (Org, StateWriter) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        (Org { _tmp: tmp, root }, w)
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("LANG", "C")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The JSON `makiba screen <args>` prints, after checking it exited 0.
    fn screen(&self, args: &[&str]) -> Value {
        let mut all = vec!["screen"];
        all.extend_from_slice(args);
        let out = self.cli(&all);
        assert!(
            out.status.success(),
            "makiba {all:?} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "makiba {all:?} printed no JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    /// What `makiba status --json` prints (it exits 1 here, with no makibad running).
    fn status(&self) -> Value {
        let out = self.cli(&["status", "--json"]);
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "makiba status --json printed no JSON ({e}): {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn event(w: &StateWriter, kind: &str, actor: &str, task: Option<&str>, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
}

/// A task with a short history whose words differ between English and Japanese.
fn a_task(w: &StateWriter) {
    w.upsert_run(&RunUpsert {
        task_id: "t-a",
        project_slug: "acme",
        title: Some("Screen verb"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    event(
        w,
        "belt_dispatched",
        "makibad",
        Some("t-a"),
        json!({"range_id": 1, "issue": 986, "task_id": "t-a", "design_only": false}),
    );
    event(
        w,
        "worker_reported",
        "t-a",
        Some("t-a"),
        json!({"state": "blocked", "text": "a question"}),
    );
}

/// The model printed for `--lang <lang>` equals `screen::model` in `words` of the status read,
/// at a `now` taken before and after the run when those two agree (else asked again).
fn assert_model(org: &Org, lang: &str, words: &Words) {
    for _ in 0..5 {
        let before = now_ms();
        let printed = org.screen(&["model", "--lang", lang]);
        let after = now_ms();
        let status = org.status();
        let (m1, m2) = (
            screen::model(&status, before, words),
            screen::model(&status, after, words),
        );
        if m1 != m2 {
            continue;
        }
        assert_eq!(printed["model"], m1, "makiba screen model --lang {lang}");
        return;
    }
    panic!("the model kept changing between reads");
}

#[test]
fn a_lang_is_read_as_the_environment_reads_one() {
    let (org, w) = Org::new();
    a_task(&w);
    let history =
        |lang: &str| org.screen(&["history", "--task", "t-a", "--lang", lang])["history"].clone();
    let ja = history("ja");
    let en = history("en");
    assert_ne!(ja, en, "the history's words differ between ja and en");
    for lang in ["JA", "ja_JP.UTF-8", "ja_JP", "ja-JP", "ja@euro"] {
        assert_model(&org, lang, &Words::new("ja"));
        assert_eq!(history(lang), ja, "history --lang {lang} is Japanese");
    }
    for lang in ["C", "POSIX", "EN", "en_US.UTF-8"] {
        assert_model(&org, lang, &Words::new("en"));
        assert_eq!(history(lang), en, "history --lang {lang} is English");
    }
}
