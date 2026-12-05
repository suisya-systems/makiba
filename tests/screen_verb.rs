//! Issue 939: `makiba screen` gives the screen's three entry points (src/screen.rs) to a frame
//! outside the binary (docs/design/screen-home.md, section 3 C) as JSON with an interface version
//! the frame checks: `model` is `screen::model` of what `makiba status --json` prints, `history
//! --task <t>` is `screen::history` of every event of that task as `makiba events --json` prints
//! them, and `confirm --control <json> --typed <text>` is `screen::confirmed`. It is read-only: it
//! writes nothing, carries no `--via` and acts on nothing (P17 outcome B).
//!
//! No `makibad` runs here: the ledger is written with `StateWriter`, and each expected value is
//! computed from the read surface the real binary prints under the same environment.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// The interface version this test is written for, as a frame is.
const INTERFACE: i64 = 2;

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

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn cli_in(&self, state: &Path, args: &[&str]) -> Output {
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", state)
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

    fn cli(&self, args: &[&str]) -> Output {
        self.cli_in(&self.state(), args)
    }

    /// The JSON `makiba screen <args>` prints, and that it exited 0 with the interface version.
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
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "makiba {all:?} printed no JSON ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        assert_eq!(v["interface"], json!(INTERFACE), "{all:?}: {v}");
        v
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

    /// Every event of `task` as `makiba events --json --task` prints them, page by page.
    fn events(&self, task: &str) -> Vec<Value> {
        let mut all = Vec::new();
        let mut after = 0;
        loop {
            let a = after.to_string();
            let out = self.cli(&[
                "events", "--after", &a, "--limit", "1000", "--task", task, "--json",
            ]);
            assert!(out.status.success(), "makiba events failed: {out:?}");
            let v: Value = serde_json::from_slice(&out.stdout).unwrap();
            let page = v["events"].as_array().unwrap().clone();
            let Some(last) = page.last() else {
                return all;
            };
            after = last["id"].as_i64().unwrap();
            all.extend(page);
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn run(w: &StateWriter, task: &str) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "acme",
        title: Some("Screen verb"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
}

fn event(w: &StateWriter, kind: &str, actor: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap()
}

fn set_language(w: &StateWriter, code: &str) {
    event(
        w,
        "config_set",
        "person",
        None,
        json!({"project": "", "key": "conversation_language", "value": code}),
    );
}

/// A task with a short history, and another task beside it.
fn two_tasks(w: &StateWriter) -> (Vec<i64>, Vec<i64>) {
    run(w, "t-a");
    run(w, "t-b");
    let mut a = Vec::new();
    let mut b = Vec::new();
    a.push(event(
        w,
        "belt_dispatched",
        "makibad",
        Some("t-a"),
        json!({"range_id": 1, "issue": 939, "task_id": "t-a", "design_only": false}),
    ));
    b.push(event(
        w,
        "belt_dispatched",
        "makibad",
        Some("t-b"),
        json!({"range_id": 1, "issue": 940, "task_id": "t-b", "design_only": false}),
    ));
    a.push(event(
        w,
        "worker_reported",
        "t-a",
        Some("t-a"),
        json!({"state": "start", "text": "plan"}),
    ));
    a.push(event(
        w,
        "worker_reported",
        "t-a",
        Some("t-a"),
        json!({"state": "done", "text": "done",
               "review": {"state": "passed", "findings": {"blocker": 0, "major": 0, "minor": 1}}}),
    ));
    b.push(event(
        w,
        "worker_reported",
        "t-b",
        Some("t-b"),
        json!({"state": "blocked", "text": "a question"}),
    ));
    a.push(event(
        w,
        "pr_opened",
        "secretary",
        Some("t-a"),
        json!({"repo": "acme/widget", "pr": 7}),
    ));
    a.push(event(w, "something_new", "makibad", Some("t-a"), json!({})));
    (a, b)
}

/// The model the verb printed equals `screen::model` of the status read at a `now` taken before
/// and after the run, when those two agree (else it is asked again: a minute turned over).
fn assert_model(org: &Org, args: &[&str], words: &Words) {
    for _ in 0..5 {
        let before = now_ms();
        let printed = org.screen(args);
        let after = now_ms();
        let status = org.status();
        let (m1, m2) = (
            screen::model(&status, before, words),
            screen::model(&status, after, words),
        );
        if m1 != m2 {
            continue;
        }
        assert_eq!(printed["model"], m1, "makiba screen {args:?}");
        return;
    }
    panic!("the model kept changing between reads");
}

#[test]
fn model_is_the_model_of_the_status_read_in_the_language_asked() {
    let (org, w) = Org::new();
    two_tasks(&w);
    assert_model(&org, &["model", "--lang", "en"], &Words::new("en"));
    assert_model(&org, &["model", "--lang", "ja"], &Words::new("ja"));
    // A code with no table is English (Words::new).
    assert_model(&org, &["model", "--lang", "fr"], &Words::new("en"));
    let en = org.screen(&["model", "--lang", "en"]);
    let ja = org.screen(&["model", "--lang", "ja"]);
    assert_ne!(en["model"], ja["model"], "the language is passed through");
}

#[test]
fn with_no_lang_the_screen_starts_from_the_conversation_language() {
    let (org, w) = Org::new();
    two_tasks(&w);
    // LANG=C and no setting: English.
    assert_model(&org, &["model"], &Words::new("en"));
    assert_eq!(
        org.screen(&["history", "--task", "t-a"])["history"],
        org.screen(&["history", "--task", "t-a", "--lang", "en"])["history"]
    );
    set_language(&w, "ja");
    assert_eq!(org.status()["conversation_language"], "ja");
    assert_model(&org, &["model"], &Words::new("ja"));
    let ja = org.screen(&["history", "--task", "t-a", "--lang", "ja"]);
    assert_eq!(
        org.screen(&["history", "--task", "t-a"])["history"],
        ja["history"]
    );
    // `--lang` given wins over the setting.
    assert_model(&org, &["model", "--lang", "en"], &Words::new("en"));
}

#[test]
fn history_is_the_history_of_every_event_of_that_task_only() {
    let (org, w) = Org::new();
    let (a, b) = two_tasks(&w);
    for lang in ["en", "ja"] {
        let printed = org.screen(&["history", "--task", "t-a", "--lang", lang]);
        assert_eq!(printed["task"], "t-a");
        let expected = screen::history(&org.events("t-a"), &Words::new(lang));
        assert_eq!(printed["history"], expected, "{lang}");
        let ids: Vec<i64> = printed["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, a, "{lang}: every event of t-a, oldest first");
        assert!(ids.iter().all(|i| !b.contains(i)), "{lang}: none of t-b");
    }
    let en = org.screen(&["history", "--task", "t-a", "--lang", "en"]);
    let ja = org.screen(&["history", "--task", "t-a", "--lang", "ja"]);
    assert_ne!(
        en["history"], ja["history"],
        "the language is passed through"
    );
    let none = org.screen(&["history", "--task", "no-such-task"]);
    assert_eq!(none["history"], json!([]));
    assert_eq!(none["task"], "no-such-task");
}

#[test]
fn history_reads_past_one_page_of_events() {
    let (org, w) = Org::new();
    run(&w, "t-long");
    w.begin().unwrap();
    let mut ids = Vec::new();
    for i in 0..1001 {
        ids.push(event(
            &w,
            "worker_reported",
            "t-long",
            Some("t-long"),
            json!({"state": "start", "text": format!("plan {i}")}),
        ));
    }
    w.commit().unwrap();
    let printed = org.screen(&["history", "--task", "t-long", "--lang", "en"]);
    let got: Vec<i64> = printed["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(got, ids);
}

#[test]
fn confirm_gives_the_line_only_for_the_id_typed() {
    let (org, _w) = Org::new();
    let abandon = json!({"key": "act.abandon", "line": null,
                         "confirm": {"act": "abandon", "id": "r3-56"}});
    let approve = json!({"key": "act.approve", "line": null,
                         "confirm": {"act": "approve", "id": "4", "read_id": 12, "mode": "human"}});
    for (control, typed) in [
        (&abandon, "r3-56"),
        (&abandon, "r3-5"),
        (&abandon, "-r3-56"),
        (&approve, "4"),
        (&approve, " 4"),
        (&approve, "--yes"),
    ] {
        let c = control.to_string();
        let printed = org.screen(&["confirm", "--control", &c, "--typed", typed]);
        assert_eq!(
            printed["line"],
            screen::confirmed(control, typed),
            "{control} typed {typed:?}"
        );
    }
    let c = abandon.to_string();
    assert_eq!(
        org.screen(&["confirm", "--control", &c, "--typed", "r3-56"])["line"],
        "makiba close r3-56 --abandon"
    );
    let c = approve.to_string();
    assert_eq!(
        org.screen(&["confirm", "--control", &c, "--typed", "4"])["line"],
        "makiba range approve 4 --read 12 --mode human"
    );
    assert_eq!(
        org.screen(&["confirm", "--control", &c, "--typed", "5"])["line"],
        Value::Null
    );
    // It reads no file: it answers with no state.db at all.
    let empty = org.root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = org.cli_in(
        &empty,
        &["screen", "confirm", "--control", &c, "--typed", "4"],
    );
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["interface"], json!(INTERFACE));
    assert_eq!(v["line"], "makiba range approve 4 --read 12 --mode human");
}

/// Issue 980: a frame passes `--lang` with every call, so `confirm` takes it and ignores it: the
/// answer is the one the same call gives without it, in every language, known or not.
#[test]
fn confirm_takes_lang_and_ignores_it() {
    let (org, _w) = Org::new();
    let approve = json!({"key": "act.approve", "line": null,
                         "confirm": {"act": "approve", "id": "4", "read_id": 12, "mode": "human"}});
    let c = approve.to_string();
    for typed in ["4", "5"] {
        let without = org.screen(&["confirm", "--control", &c, "--typed", typed]);
        for lang in ["ja", "en", "fr"] {
            let with = org.screen(&["confirm", "--control", &c, "--typed", typed, "--lang", lang]);
            assert_eq!(with, without, "typed {typed:?} with --lang {lang}");
        }
    }
    assert_eq!(
        org.screen(&["confirm", "--control", &c, "--typed", "4", "--lang", "ja"])["line"],
        "makiba range approve 4 --read 12 --mode human"
    );
    // `--lang` does not stand in for the flags a confirmation needs.
    for args in [
        vec!["screen", "confirm", "--lang", "ja"],
        vec!["screen", "confirm", "--control", &c, "--lang", "ja"],
        vec!["screen", "confirm", "--typed", "4", "--lang", "ja"],
    ] {
        let out = org.cli(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?} printed {out:?}");
    }
}

#[test]
fn a_wrong_call_is_usage_and_an_unreadable_state_db_is_a_failure() {
    let (org, w) = Org::new();
    two_tasks(&w);
    let c = json!({"confirm": {"act": "abandon", "id": "t-a"}}).to_string();
    for args in [
        vec!["screen"],
        vec!["screen", "act"],
        vec!["screen", "history"],
        vec!["screen", "confirm", "--typed", "t-a"],
        vec!["screen", "confirm", "--control", &c],
        vec!["screen", "confirm", "--control", "[1]", "--typed", "t-a"],
        vec![
            "screen",
            "confirm",
            "--control",
            "not json",
            "--typed",
            "t-a",
        ],
        vec!["screen", "model", "--task", "t-a"],
        vec!["screen", "model", "--typed", "t-a"],
        vec!["screen", "history", "--task", "t-a", "--control", &c],
        vec![
            "screen",
            "confirm",
            "--control",
            &c,
            "--typed",
            "t-a",
            "--task",
            "t-a",
        ],
    ] {
        let out = org.cli(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?} printed {out:?}");
    }
    let empty = org.root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    for args in [
        vec!["screen", "model"],
        vec!["screen", "history", "--task", "t-a"],
    ] {
        let out = org.cli_in(&empty, &args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?} printed {out:?}");
        assert!(!out.stderr.is_empty(), "{args:?} says why");
    }
}

/// Every file under `dir` with its bytes, so that a run that writes anything there shows.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                todo.push(p.clone());
                out.push((p, Vec::new()));
            } else {
                let bytes = std::fs::read(&p).unwrap();
                out.push((p, bytes));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn the_verb_writes_nothing() {
    let (org, w) = Org::new();
    two_tasks(&w);
    set_language(&w, "ja");
    drop(w);
    let before = snapshot(&org.root);
    let c = json!({"confirm": {"act": "abandon", "id": "t-a"}}).to_string();
    org.screen(&["model"]);
    org.screen(&["model", "--lang", "en"]);
    org.screen(&["history", "--task", "t-a"]);
    org.screen(&["confirm", "--control", &c, "--typed", "t-a"]);
    // A read-only SQLite connection to a WAL ledger may leave the library's own `-wal` and `-shm`
    // beside it (as `makiba status` does); a `-wal` with no frame in it holds no write.
    let sidecar = |p: &Path| {
        p.file_name()
            .is_some_and(|n| n == "state.db-wal" || n == "state.db-shm")
    };
    let after = snapshot(&org.root);
    for (p, bytes) in &after {
        if p.file_name().is_some_and(|n| n == "state.db-wal") {
            assert!(
                bytes.is_empty(),
                "the verb wrote {} bytes to the WAL",
                bytes.len()
            );
        }
    }
    let keep = |s: Vec<(PathBuf, Vec<u8>)>| -> Vec<(PathBuf, Vec<u8>)> {
        s.into_iter().filter(|(p, _)| !sidecar(p)).collect()
    };
    assert_eq!(keep(after), keep(before), "the verb wrote a file");
}
