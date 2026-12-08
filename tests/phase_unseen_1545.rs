//! Declared test of Issue 1545: the screen model shows each project's phase, and counts the landed
//! pull requests the phase let through until the person marks them seen, with the line that marks
//! them.
//!
//! No `makibad` runs here: the state is written with `StateWriter`, the person's `config` goes
//! through a door called in this process, and the model is that of `status_local::read`.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const PERSON_KEY: &str = "person-key-1545";

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('person', 'person', ?1)",
                [sha256_hex(PERSON_KEY)],
            )
            .unwrap();
        for slug in ["acme", "loom"] {
            let url = format!("https://github.com/acme/{slug}");
            w.ensure_project(slug, None, Some(&url)).unwrap();
            for task in [format!("{slug}-1"), format!("{slug}-2")] {
                w.upsert_run(&RunUpsert {
                    task_id: &task,
                    project_slug: slug,
                    status: Some("in_use"),
                    ..Default::default()
                })
                .unwrap();
            }
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            db,
            door,
            secretary,
        }
    }

    fn event(&self, kind: &str, task: &str, payload: Value) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap()
    }

    /// A merge attempt of `task`; `passed` are the files the phase let through, if any.
    fn attempt(&self, task: &str, pr: i64, passed: Option<&str>) -> i64 {
        let slug = task.split('-').next().unwrap();
        let mut payload =
            json!({"repo": format!("acme/{slug}"), "pr": pr, "head": "a", "task_id": task});
        if let Some(path) = passed {
            payload["phase_passed"] = json!([path]);
        }
        self.event("merge_attempted", task, payload)
    }

    /// The PR watch's landing record of `attempt`.
    fn landed(&self, task: &str, pr: i64, attempt: i64) {
        self.event(
            "pr_merged",
            task,
            json!({"pr": pr, "task_id": task, "attempt": attempt}),
        );
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        setting: &str,
        value: Option<&str>,
    ) -> Result<Value, String> {
        let mut args = json!({"action": action, "key": setting, "project": "acme"});
        if let Some(v) = value {
            args["value"] = json!(v);
        }
        self.door
            .handle(Some(key), "config", args, None, false)
            .map_err(|e| format!("{e:?}"))
    }

    /// The model's entry of the project `slug`, in `lang`.
    fn entry(&self, slug: &str, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        let model = screen::model(&status, 0, &Words::new(lang));
        model["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["slug"] == slug)
            .unwrap_or_else(|| panic!("no entry of {slug}: {model}"))
            .clone()
    }

    fn unseen_prs(&self) -> Vec<i64> {
        self.entry("acme", "en")["unseen"]["rows"]
            .as_array()
            .map(|a| a.iter().map(|r| r["pr"].as_i64().unwrap()).collect())
            .unwrap_or_default()
    }

    /// The value the entry's mark line sets, after its fixed words are checked.
    fn mark_value(&self) -> String {
        let line = self.entry("acme", "en")["unseen"]["mark"]["line"]
            .as_str()
            .unwrap()
            .to_string();
        line.strip_prefix("makiba config set phase_seen ")
            .and_then(|l| l.strip_suffix(" --project acme"))
            .unwrap_or_else(|| panic!("{line}"))
            .to_string()
    }

    /// How many messages wait for the secretary.
    fn messages(&self) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap()
    }
}

#[test]
fn the_project_shows_its_phase() {
    let org = Org::new();
    let words = |slug: &str, lang: &str| org.entry(slug, lang)["phase_words"].clone();
    assert_eq!(org.entry("acme", "en")["phase"], "stable");
    assert_eq!(words("acme", "en"), "Phase: stable");
    assert_eq!(words("acme", "ja"), "\u{6bb5}\u{968e}: \u{5b89}\u{5b9a}");
    org.config(PERSON_KEY, "set", "phase", Some("early"))
        .unwrap();
    assert_eq!(org.entry("acme", "en")["phase"], "early");
    assert_eq!(words("acme", "en"), "Phase: early");
    assert_eq!(words("acme", "ja"), "\u{6bb5}\u{968e}: \u{521d}\u{671f}");
    assert_eq!(words("loom", "en"), "Phase: stable");
}

#[test]
fn what_went_on_is_counted_until_the_person_marks_it_seen() {
    let org = Org::new();
    org.config(PERSON_KEY, "set", "phase", Some("early"))
        .unwrap();
    assert_eq!(org.entry("acme", "en")["unseen"], Value::Null);

    // Not counted: an attempt that has not landed, a landed one the phase let nothing through, and
    // another project's.
    org.attempt("acme-1", 1, Some("tests/a.rs"));
    let asked = org.attempt("acme-1", 2, None);
    org.landed("acme-1", 2, asked);
    let other = org.attempt("loom-1", 3, Some("tests/c.rs"));
    org.landed("loom-1", 3, other);
    assert_eq!(org.entry("acme", "en")["unseen"], Value::Null);

    let first = org.attempt("acme-1", 4, Some("tests/d.rs"));
    org.landed("acme-1", 4, first);
    // A second run that follows the same pull request records its landing too.
    org.landed("acme-2", 4, first);
    // It stays on the list when the project is stable again.
    org.config(PERSON_KEY, "set", "phase", Some("stable"))
        .unwrap();
    let unseen = org.entry("acme", "en")["unseen"].clone();
    assert_eq!(unseen["count"], 1, "{unseen}");
    assert_eq!(unseen["words"], "1 to look at later");
    assert_eq!(unseen["mark"]["words"], "Mark seen");
    assert_eq!(unseen["rows"][0]["title"], "acme/acme#4");
    assert_eq!(unseen["rows"][0]["paths"], json!(["tests/d.rs"]));
    let ja = org.entry("acme", "ja")["unseen"].clone();
    assert_eq!(
        ja["words"],
        "\u{3042}\u{3068}\u{3067}\u{898b}\u{308b} 1 \u{4ef6}"
    );
    assert_eq!(
        ja["mark"]["words"],
        "\u{898b}\u{305f}\u{3053}\u{3068}\u{306b}\u{3059}\u{308b}"
    );

    // What lands after the line was shown is not marked by it.
    let shown = org.mark_value();
    let later = org.attempt("acme-1", 5, Some("tests/e.rs"));
    org.landed("acme-1", 5, later);
    assert_eq!(org.unseen_prs(), [4, 5]);

    // The mark is the person's alone, and no news for the secretary.
    let refused = org.config(&org.secretary, "set", "phase_seen", Some(&shown));
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(org.unseen_prs(), [4, 5]);
    let before = org.messages();
    org.config(PERSON_KEY, "set", "phase_seen", Some(&shown))
        .unwrap();
    assert_eq!(org.messages(), before);
    assert_eq!(org.unseen_prs(), [5]);

    // A late landing record of a pull request already seen brings nothing back.
    org.landed("acme-2", 4, first);
    assert_eq!(org.unseen_prs(), [5]);

    let all = org.mark_value();
    org.config(PERSON_KEY, "set", "phase_seen", Some(&all))
        .unwrap();
    assert_eq!(org.entry("acme", "en")["unseen"], Value::Null);
    assert_eq!(
        org.config(PERSON_KEY, "get", "phase_seen", None).unwrap()["value"],
        json!(all)
    );
    let bad = org.config(PERSON_KEY, "set", "phase_seen", Some("all"));
    assert!(bad.is_err(), "{bad:?}");
}
