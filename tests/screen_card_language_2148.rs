//! Declared test of Issue 2148: an answer card reads in the person's conversation language. The
//! plain words may hold a background, the screen's model sends an entry's plain parts as `plain`,
//! and the card's labels as `answers.card_words`. The door runs in this process and `makiba
//! status` reads `state.db` by itself, so no socket is needed.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const ASKED: &str = "May t1 go on?";
/// 2026-12-15T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_797_292_800_000;

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    /// Run `t1` in use and the secretary's key.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "acme",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            root,
            door,
            secretary,
        }
    }

    /// The entry of `ASKED`, added with its five parts and `plain`, then escalated.
    fn escalated(&self, plain: Option<Value>) {
        let mut args = json!({"action": "add", "task": "t1", "question": ASKED,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why"});
        if let Some(plain) = plain {
            args["plain"] = plain;
        }
        let key = Some(self.secretary.as_str());
        let added = self.door.handle(key, "pending", args, None, true).unwrap();
        let args = json!({"action": "escalate", "id": added["id"]});
        self.door.handle(key, "pending", args, None, true).unwrap();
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

fn five_parts() -> Value {
    json!({"question": "plain question", "if_yes": "plain yes", "if_no": "plain no",
           "recommend": "plain recommend", "why": "plain why"})
}

fn entry(status: &Value) -> Value {
    screen::model(status, NOW_MS, &Words::new("en"))["answers"]["entries"][0].clone()
}

#[test]
fn a_background_in_plain_words_reaches_the_status_and_the_screen() {
    let org = Org::new();
    let mut plain = five_parts();
    plain["background"] = json!("plain background");
    org.escalated(Some(plain.clone()));

    let s = org.status();
    let p = &s["pending"][0];
    assert_eq!(p["plain"]["background"], json!("plain background"), "{p}");

    let e = entry(&s);
    assert_eq!(e["plain"], plain, "{e}");
    // The fields a screen reads now stay as they were.
    assert_eq!(
        e["background"],
        json!(format!("{ASKED}\nasked background")),
        "{e}"
    );
}

#[test]
fn plain_words_without_a_background_send_none() {
    let org = Org::new();
    org.escalated(Some(five_parts()));
    let e = entry(&org.status());
    let mut want = five_parts();
    want["background"] = Value::Null;
    assert_eq!(e.get("plain"), Some(&want), "{e}");
}

#[test]
fn an_entry_without_plain_words_sends_a_null_plain() {
    let org = Org::new();
    org.escalated(None);
    let e = entry(&org.status());
    assert_eq!(e.get("plain"), Some(&Value::Null), "{e}");
}

/// The status of one question `makibad` wrote itself: its words come from the wording files.
#[test]
fn makibads_own_entry_sends_its_words_and_no_background() {
    let status = json!({
        "makibad": {"pid": 1, "heartbeat_at": "2026-12-15T00:00:00.000Z",
                    "subscribed": true, "running": true},
        "organization": "makiba",
        "projects": [], "runs": [], "terminals": [], "anomalies": [],
        "pending": [{
            "id": 5, "kind": "question", "status": "escalated", "task_id": null,
            "created_at": "2026-12-15T00:00:00.000Z", "question": "Go on?",
            "context": {"background": "asked background"},
            "plain": {"fixed": {"case": "up"}, "tests": [], "shown": []},
        }],
        "pr_watches": [], "pull_requests": [], "ranges": [], "belt": [], "next_work": null
    });
    let ja = Words::new("ja");
    let e = screen::model(&status, NOW_MS, &ja)["answers"]["entries"][0].clone();
    assert_eq!(
        e["plain"],
        json!({"question": ja.get("own.up.question"), "if_yes": ja.get("own.up.if_yes"),
               "if_no": ja.get("own.up.if_no"), "recommend": ja.get("own.up.recommend"),
               "why": ja.get("own.up.why"), "background": null}),
        "{e}"
    );
}

/// Non-ASCII is written as escapes: tools/check_language.py allows no Japanese under tests/
/// outside tests/fixtures/i18n/.
#[test]
fn the_cards_labels_are_sent_in_the_models_language() {
    let status = Org::new().status();
    for (lang, want) in [
        (
            "en",
            json!({"recommend": "Recommendation: {text}", "if_yes": "If yes: {text}",
                   "if_no": "If no: {text}", "background": "Background: {text}",
                   "why": "Why: {text}", "more": "Background and why",
                   "copy": "Copy", "after_entry": "Comes after entry {n}"}),
        ),
        (
            "ja",
            json!({"recommend": "\u{304a}\u{3059}\u{3059}\u{3081}: {text}",
                   "if_yes": "\u{300c}\u{306f}\u{3044}\u{300d}\u{306e}\u{5834}\u{5408}: {text}",
                   "if_no": "\u{300c}\u{3044}\u{3044}\u{3048}\u{300d}\u{306e}\u{5834}\u{5408}: {text}",
                   "background": "\u{80cc}\u{666f}: {text}",
                   "why": "\u{7406}\u{7531}: {text}",
                   "more": "\u{80cc}\u{666f}\u{3068}\u{7406}\u{7531}",
                   "copy": "\u{30b3}\u{30d4}\u{30fc}",
                   "after_entry": "\u{9805}\u{76ee} {n} \u{306e}\u{5f8c}\u{306b}\u{884c}\u{3044}\u{307e}\u{3059}"}),
        ),
    ] {
        let m = screen::model(&status, NOW_MS, &Words::new(lang));
        assert_eq!(m["answers"]["card_words"], want, "{lang}");
    }
}
