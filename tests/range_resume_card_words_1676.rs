//! Issue 1676: the paused range's card says, in `resume.replaces_words`, what resuming replaces:
//! one sentence per range `makiba range resume` names before it asks, `[]` when none.
//!
//! `makiba status` reads `state.db` by itself, so no socket and no `makibad` is needed, and
//! nothing waits on time. The Japanese is written as escapes (tools/check_language.py).

use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    /// Project `p`: range 151 paused, range 155 paused (the one of the card), range 156 a paused
    /// triage lane, range 158 active. Project `q`: range 160 paused, alone.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        for (id, slug, status) in [
            (151, "p", "paused"),
            (155, "p", "paused"),
            (156, "p", "paused"),
            (158, "p", "active"),
            (160, "q", "paused"),
        ] {
            let repo = format!("https://github.com/o/{slug}");
            let project = w.ensure_project(slug, None, Some(&repo)).unwrap();
            w.conn()
                .execute(
                    "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                         brief_head, proposed_by, status, approved_by, approved_at)
                     VALUES (?1, ?2, '[5]', 1, 1, 'Brief head.', 'secretary', ?3, 'person',
                             '2026-12-07T00:00:00.000Z')",
                    rusqlite::params![id, project, status],
                )
                .unwrap();
        }
        for (kind, payload) in [
            ("range_proposed", json!({"range_id": 156, "lane": "triage"})),
            (
                "config_set",
                json!({"project": "", "key": "conversation_language", "value": "en"}),
            ),
        ] {
            w.append_event(&NewEvent {
                kind,
                actor: Some("person"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
        }
        Org { _tmp: tmp, root, w }
    }

    /// The escalated stop of `makibad`'s pause of range `range`.
    fn pause(&self, range: i64) -> i64 {
        let context = json!({
            "stop_line": "pause", "range_id": range, "to": "person", "by": "makibad",
            "key": format!("pause:{range}:9"), "recommend_answer": "none",
        });
        let question = format!(
            "Range {range} of project p is paused by makibad: two launches of the range failed \
             in a row. Should it be resumed?"
        );
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (kind, question, context_json, status)
                 VALUES ('question', ?1, ?2, 'escalated')",
                rusqlite::params![question, context.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    fn status(&self) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

/// The `resume` of the answers entry `id` in `lang`.
fn resume(status: &Value, id: i64, lang: &str) -> Value {
    let m = screen::model(status, NOW_MS, &Words::new(lang));
    let entry = m["answers"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id}: {m}"));
    entry["resume"].clone()
}

#[test]
fn the_paused_ranges_card_says_what_resuming_replaces() {
    let org = Org::new();
    let card = org.pause(155);
    let status = org.status();
    // The active range first, then the paused one; not the card's own range, the triage lane or
    // the other project's range.
    let en = resume(&status, card, "en");
    assert_eq!(
        en["replaces_words"],
        json!([
            "Approved work #158 (in progress) ends as replaced; its running tasks go on to their \
             own end.",
            "Approved work #151 (on hold) ends as replaced; its running tasks go on to their own \
             end.",
        ]),
        "{en}"
    );
    // The control is as before.
    assert_eq!(en["words"], json!("Start new tasks again"), "{en}");
    assert_eq!(en["line"], Value::Null, "{en}");
    assert_eq!(en["confirm"]["id"], json!("155"), "{en}");

    let sentence = |n: i64, state: &str| {
        format!(
            "\u{518d}\u{958b}\u{3059}\u{308b}\u{3068}\u{3001}\u{307e}\u{3068}\u{3081}\u{3066}\u{4efb}\u{305b}\u{305f}\u{4ed5}\u{4e8b} #{n}\u{ff08}{state}\u{ff09}\u{306f}\u{7d42}\u{4e86}\u{3057}\u{307e}\u{3059}\u{3002}\u{5b9f}\u{884c}\u{4e2d}\u{306e}\u{30bf}\u{30b9}\u{30af}\u{306f}\u{3001}\u{305d}\u{306e}\u{307e}\u{307e}\u{6700}\u{5f8c}\u{307e}\u{3067}\u{9032}\u{307f}\u{307e}\u{3059}\u{3002}"
        )
    };
    let ja = resume(&status, card, "ja");
    assert_eq!(
        ja["replaces_words"],
        json!([
            sentence(158, "\u{9032}\u{884c}\u{4e2d}"),
            sentence(151, "\u{4fdd}\u{7559}\u{4e2d}"),
        ]),
        "{ja}"
    );
}

#[test]
fn a_resume_that_replaces_nothing_says_an_empty_list() {
    let org = Org::new();
    let card = org.pause(160);
    let status = org.status();
    for lang in ["en", "ja"] {
        let r = resume(&status, card, lang);
        assert_eq!(r["replaces_words"], json!([]), "{r}");
    }
}
