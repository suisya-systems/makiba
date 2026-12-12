//! Issue 1532: the person reads Issues and tasks in their own language, while GitHub stays in
//! English.
//!
//! The secretary writes an Issue's words (a title and a summary in the conversation language) with
//! `range` `words`. `makibad` keeps them in its ledger, `status --json` gives them as
//! `issue_words`, and the screen model, the preview of `makiba range approve` and the `next work:`
//! line of `makiba status` show them, only for the title they were written for. No other title of
//! the read, and no brief, changes.
//!
//! The door is called in this process and no `makibad` runs. The sample words are ASCII: what
//! counts is which text is shown, not its language.

use makiba::base::stub::Stub;
use makiba::daemon::belt::fill;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use makiba::status_local;
use rusqlite::params;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, LazyLock};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const TASK: &str = "r2-3";
const PR_TITLE: &str = "Fix the third (#3)";

/// The folders a dispatch may write and the environment it reads, set once for the process.
static PLACES: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let tmp = tempfile::tempdir().unwrap();
    for (var, d) in [
        ("MAKIBA_REPOS_DIR", "repos"),
        ("MAKIBA_WORKERS_DIR", "workers"),
        ("MAKIBA_DOCS_DIR", "docs"),
        ("MAKIBA_KNOWLEDGE_DIR", "knowledge"),
    ] {
        std::fs::create_dir_all(tmp.path().join(d)).unwrap();
        // SAFETY: every test of this file waits for this before it does anything else.
        unsafe { std::env::set_var(var, tmp.path().join(d)) };
    }
    unsafe {
        std::env::set_var("MAKIBA_GH", tmp.path().join("no-gh"));
        std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
    }
    tmp
});

/// The English title of Issue `n`, and the person's.
fn english(n: i64) -> String {
    format!("English title {n}")
}

fn own(n: i64) -> String {
    format!("Own title {n}")
}

fn item(n: i64) -> Value {
    json!({"issue": n, "for_title": english(n), "title": own(n),
           "summary": format!("Own summary {n}\nsecond line")})
}

struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    w: StateWriter,
    door: Door,
    secretary: String,
}

impl Org {
    /// The project `acme` (GitHub `Acme/Widget`), with the conversation language `ja`.
    fn new() -> Org {
        LazyLock::force(&PLACES);
        let tmp = tempfile::tempdir().unwrap();
        let state = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let of_door = StateWriter::open(&state.join("state.db")).unwrap();
        let door = Door::new(of_door, Arc::new(Stub::new()), "fake".into());
        let org = Org {
            _tmp: tmp,
            state,
            w,
            door,
            secretary,
        };
        org.set("", "conversation_language", "ja");
        org
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap()
    }

    fn set(&self, project: &str, key: &str, value: &str) {
        self.event(
            "config_set",
            json!({"project": project, "key": key, "value": value}),
        );
    }

    /// A triage scan whose candidates are `issues`, the first recommended.
    fn scan(&self, issues: &[(i64, String)]) {
        let candidates: Vec<Value> = issues
            .iter()
            .enumerate()
            .map(|(i, (n, title))| {
                json!({"repo": "acme/widget", "issue": n, "title": title, "clause_id": "G1",
                       "clause_heading": "Goal", "why": "priority medium", "size": "S",
                       "size_estimated": true, "recommended": i == 0, "forwarded": i < 3})
            })
            .collect();
        self.event(
            "work_discovery_scanned",
            json!({"trigger": "interval", "status": "candidates_found", "error": null,
                   "candidate_count": candidates.len(), "truncated_count": 0,
                   "input_truncated": "", "candidates": candidates,
                   "candidates_not_recorded": 0, "left_out": [], "left_out_not_recorded": 0}),
        );
    }

    /// A range of `status` whose newest complete read has the one candidate `issue`.
    fn range(&self, status: &str, issue: i64) -> i64 {
        let c = self.w.conn();
        c.execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status)
             VALUES ((SELECT id FROM projects WHERE slug = 'acme'), ?1, 1, 5, 'Brief head.',
                     'secretary', ?2)",
            params![json!([issue]).to_string(), status],
        )
        .unwrap();
        let id = c.last_insert_rowid();
        let mut read = json!({"range_id": id, "complete": true, "through": 0});
        if status == "active" {
            c.execute(
                "UPDATE ranges SET approved_by = 'person',
                        approved_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                [id],
            )
            .unwrap();
            read["activation"] = json!(self.event("range_approved", json!({"range_id": id})));
        }
        let read = self.event("range_read", read);
        c.execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
               admitted) VALUES (?1, ?2, 0, ?3, ?4, 'The body.', 1)",
            params![id, read, issue, english(issue)],
        )
        .unwrap();
        id
    }

    /// Issue 1 is ready, Issue 2 is in a proposed range, and Issue 3 in an active one, with its
    /// task, a question of the task to the person and its pull request.
    fn full() -> Org {
        let org = Org::new();
        org.scan(&[(1, english(1)), (2, english(2))]);
        org.range("proposed", 2);
        let range = org.range("active", 3);
        assert_eq!(fill(&org.w, "fake").unwrap(), [TASK]);
        assert_eq!(range, 2);
        org.w
            .upsert_run(&RunUpsert {
                task_id: TASK,
                project_slug: "acme",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let c = org.w.conn();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'Go on?', 'escalated')",
            [TASK],
        )
        .unwrap();
        for kind in ["pr_opened", "pr_read"] {
            let id = org.event(
                kind,
                json!({"repo": "Acme/Widget", "pr": 30, "task_id": TASK, "title": PR_TITLE,
                       "head_oid": "a".repeat(40)}),
            );
            c.execute(
                "UPDATE events SET run_id = (SELECT id FROM runs WHERE task_id = ?1)
                 WHERE id = ?2",
                params![TASK, id],
            )
            .unwrap();
        }
        org
    }

    fn call(&self, key: &str, words: Value) -> Result<Value, ErrorKind> {
        let args = json!({"action": "words", "project": "acme", "words": words});
        self.door
            .handle(Some(key), "range", args, None, true)
            .map_err(|e| e.kind)
    }

    fn words(&self, words: Value) -> Result<Value, ErrorKind> {
        self.call(&self.secretary, words)
    }

    fn records(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind = 'issue_words_set'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn status(&self) -> Value {
        status_local::read(&self.state.join("state.db")).unwrap()
    }

    fn model(&self, lang: &str) -> Value {
        screen::model(&self.status(), NOW_MS, &Words::new(lang))
    }

    /// The model of one read, and that of the same read without `issue_words`: today's.
    fn and_plain(&self, lang: &str) -> (Value, Value) {
        let mut status = self.status();
        let model = screen::model(&status, NOW_MS, &Words::new(lang));
        status.as_object_mut().unwrap().remove("issue_words");
        (model, screen::model(&status, NOW_MS, &Words::new(lang)))
    }

    /// The person's `makiba`, with `input` typed and no `makibad`.
    fn cli(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(args)
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_PERSON_KEY", self.state.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.state.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env_remove("MAKIBA_ACTOR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that reads no input may have closed it.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn printed(&self, args: &[&str], input: &str) -> String {
        String::from_utf8(self.cli(args, input).stdout).unwrap()
    }
}

/// The entry shows the person's words for Issue `n` in place of `original`.
fn assert_own(entry: &Value, n: i64, original: &str) {
    assert_eq!(entry["original"], json!(original), "{entry}");
    assert_eq!(entry["summary"], item(n)["summary"], "{entry}");
    for at in [&entry["title"], &entry["row"]["title"]] {
        assert!(at.is_null() || *at == json!(own(n)), "{entry}");
    }
    assert!(
        entry["title"] == json!(own(n)) || entry["row"]["title"] == json!(own(n)),
        "{entry}"
    );
}

/// The range `id` of a model.
fn range_of(model: &Value, id: i64) -> Value {
    model["ranges"]
        .as_array()
        .unwrap()
        .iter()
        .chain(model["others"].as_array().into_iter().flatten())
        .find(|r| r["id"] == json!(id))
        .unwrap_or_else(|| panic!("no range {id}: {model}"))
        .clone()
}

#[test]
fn the_secretary_writes_the_words_and_every_other_title_of_the_read_stays() {
    let org = Org::full();
    let mut before = org.status();
    assert!(before.get("issue_words").is_none(), "{before}");
    let r = org.words(json!([item(1), item(2), item(3)])).unwrap();
    assert_eq!(r["missing"], json!([]), "{r}");
    let mut after = org.status();
    let words = after
        .as_object_mut()
        .unwrap()
        .remove("issue_words")
        .unwrap();
    assert_eq!(words.as_array().unwrap().len(), 3, "{words}");
    for n in 1..=3 {
        let mut expected = item(n);
        expected["language"] = json!("ja");
        let mut got = words[n as usize - 1].clone();
        let repo = got.as_object_mut().unwrap().remove("repo").unwrap();
        assert!(repo.as_str().unwrap().eq_ignore_ascii_case("acme/widget"));
        assert_eq!(got, expected);
    }
    // Issue 1970: a proposed range's statement says the Issues' titles before the words and the
    // words' summaries after.
    let froms = |read: &Value| -> Vec<Value> {
        read["ranges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["status"] == json!("proposed"))
            .flat_map(|r| {
                r["statement"]["lines"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .map(|l| l["from"].clone())
            .collect()
    };
    let (was, is) = (froms(&before), froms(&after));
    assert!(!was.is_empty(), "{before}");
    assert!(was.iter().all(|f| *f == json!("title")), "{was:?}");
    assert!(is.iter().any(|f| *f == json!("words")), "{is:?}");
    // Nothing else of the read moved, but the hours a range has run and the statement.
    for read in [&mut after, &mut before] {
        for range in read["ranges"].as_array_mut().unwrap() {
            range["used"]["hours"] = Value::Null;
            range["statement"] = Value::Null;
        }
    }
    assert_eq!(after, before);
}

#[test]
fn only_the_secretary_writes_them() {
    let org = Org::full();
    let key = |role, id: &str| issue_key(&org.w, role, id, None, None).unwrap();
    for key in [
        key(Role::Person, "person"),
        key(Role::Person, "operator"),
        key(Role::Curator, "curator"),
        key(Role::Worker, "w-r2-3"),
    ] {
        assert_eq!(org.call(&key, json!([item(1)])), Err(ErrorKind::Denied));
    }
    assert_eq!(org.records(), 0);
}

#[test]
fn nothing_is_written_where_the_languages_agree_or_an_item_is_not_in_form() {
    let org = Org::full();
    org.set("", "conversation_language", "en");
    assert_eq!(org.words(json!([item(1)])), Err(ErrorKind::Conflict));
    org.set("", "conversation_language", "ja");
    org.set("acme", "artifact_language", "ja");
    assert_eq!(org.words(json!([item(1)])), Err(ErrorKind::Conflict));
    org.set("acme", "artifact_language", "en");
    for (key, value) in [
        ("title", "two\nlines".to_string()),
        ("title", "x".repeat(121)),
        ("title", "a\u{1b}[2Jb".to_string()),
        ("title", " ".to_string()),
        ("for_title", "two\nlines".to_string()),
        ("summary", "1\n2\n3\n4".to_string()),
        ("summary", "x".repeat(401)),
        ("summary", "a\u{7}b".to_string()),
    ] {
        let mut bad = item(2);
        bad[key] = json!(value);
        // The good item before it is not written either.
        let r = org.words(json!([item(1), bad]));
        assert_eq!(r, Err(ErrorKind::Usage), "{key} {value:?}");
    }
    assert_eq!(org.records(), 0);
    let mut longest = item(1);
    longest["title"] = json!("x".repeat(120));
    longest["summary"] = json!("1\n2\n3");
    org.words(json!([longest])).unwrap();
    assert_eq!(org.records(), 1);
}

#[test]
fn the_model_shows_the_words_in_every_place() {
    let org = Org::full();
    org.words(json!([item(1), item(2), item(3)])).unwrap();
    let m = org.model("ja");
    assert_own(&m["ready"]["rows"][0], 1, &english(1));
    assert_own(&m["ready"]["held"][0], 2, &english(2));
    let proposal = &range_of(&m, 1)["proposal"]["would_start"][0];
    assert_own(proposal, 2, &english(2));
    assert_eq!(proposal["detail"], json!(english(2)), "{proposal}");
    let item_row = &range_of(&m, 2)["items"][0];
    assert_own(item_row, 3, &english(3));
    let answer = &m["answers"]["entries"][0];
    assert_own(answer, 3, &english(3));
    assert!(
        answer["heading"].as_str().unwrap().ends_with(&own(3)),
        "{answer}"
    );
    assert_own(&answer["issue"], 3, &english(3));
    assert_own(&m["pull_requests"][0], 3, PR_TITLE);
}

#[test]
fn another_language_another_title_and_an_issue_with_no_words_show_english() {
    let org = Org::full();
    org.words(json!([item(1), item(2), item(3)])).unwrap();
    let (shown, plain) = org.and_plain("en");
    assert_eq!(shown, plain);
    let (shown, plain) = org.and_plain("ja");
    assert_ne!(shown, plain);

    // The screen's own language finds its words, whatever the conversation language is now.
    org.set("", "conversation_language", "en");
    let out: Value =
        serde_json::from_str(&org.printed(&["screen", "model", "--lang", "ja"], "")).unwrap();
    assert_own(&out["model"]["ready"]["rows"][0], 1, &english(1));
    let out: Value = serde_json::from_str(&org.printed(&["screen", "model"], "")).unwrap();
    assert_eq!(out["model"]["ready"]["rows"][0]["title"], json!(english(1)));
    org.set("", "conversation_language", "ja");

    // The titles change on GitHub, and Issue 4 has no words.
    org.scan(&[
        (1, "Renamed".into()),
        (2, "Renamed".into()),
        (4, english(4)),
    ]);
    org.w
        .conn()
        .execute_batch(
            "UPDATE range_candidates SET title = 'Renamed';
             UPDATE runs SET title = 'Renamed';",
        )
        .unwrap();
    assert!(org.status()["issue_words"].is_array());
    let (shown, plain) = org.and_plain("ja");
    assert_eq!(shown, plain);
}

#[test]
fn the_newest_words_count_and_missing_names_what_has_none() {
    let org = Org::new();
    let all: Vec<(i64, String)> = (1..=25).map(|n| (n, english(n))).collect();
    org.scan(&all);
    let numbers = |r: &Value| -> Vec<i64> {
        r["missing"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["issue"].as_i64().unwrap())
            .collect()
    };
    let r = org.words(json!([])).unwrap();
    assert_eq!(numbers(&r), (1..=25).collect::<Vec<_>>());
    assert_eq!(r["missing"][0]["title"], json!(english(1)));
    assert_eq!(org.records(), 0);
    let r = org
        .words(json!((1..=20).map(item).collect::<Vec<_>>()))
        .unwrap();
    assert_eq!(numbers(&r), (21..=25).collect::<Vec<_>>());
    let r = org
        .words(json!((21..=25).map(item).collect::<Vec<_>>()))
        .unwrap();
    assert_eq!(numbers(&r), [] as [i64; 0]);

    // A changed title is missing again, and its new words replace the old.
    let mut renamed = all.clone();
    renamed[6].1 = "Renamed".into();
    org.scan(&renamed);
    assert_eq!(numbers(&org.words(json!([])).unwrap()), [7]);
    // The same repository under another case of its name.
    org.w
        .conn()
        .execute_batch("UPDATE projects SET origin_url = 'https://github.com/ACME/widget'")
        .unwrap();
    let mut new = item(7);
    new["for_title"] = json!("Renamed");
    new["title"] = json!("Own new title");
    assert_eq!(numbers(&org.words(json!([new])).unwrap()), [] as [i64; 0]);
    let status = org.status();
    let of_7: Vec<&Value> = status["issue_words"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["issue"] == json!(7))
        .collect();
    assert_eq!(of_7.len(), 1, "{of_7:?}");
    assert_eq!(of_7[0]["title"], json!("Own new title"));

    // A candidate of a range not ended counts too, and one of an ended range does not.
    let range = org.range("proposed", 40);
    assert_eq!(numbers(&org.words(json!([])).unwrap()), [40]);
    org.w
        .conn()
        .execute(
            "UPDATE ranges SET status = 'ended', ended_reason = 'person' WHERE id = ?1",
            [range],
        )
        .unwrap();
    assert_eq!(numbers(&org.words(json!([])).unwrap()), [] as [i64; 0]);
}

#[test]
fn the_approval_prints_both_titles_and_the_status_text_the_persons() {
    let org = Org::full();
    let plain = org.printed(&["range", "approve", "1"], "n\n");
    assert!(
        plain.contains("\n  #2 English title 2 - admitted\nApprove range 1?"),
        "{plain}"
    );
    org.words(json!([item(1), item(2), item(3)])).unwrap();
    let out = org.cli(&["range", "approve", "1"], "n\n");
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        text.contains("\n  #2 Own title 2 - admitted\n      English title 2\nApprove range 1?"),
        "{text}"
    );
    assert!(!out.status.success(), "{out:?}");
    let status: String = org
        .w
        .conn()
        .query_row("SELECT status FROM ranges WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "proposed");

    let text = org.printed(&["status"], "");
    assert!(
        text.contains("recommended acme/widget#1 Own title 1 (G1 Goal)"),
        "{text}"
    );
}

#[test]
fn a_brief_holds_the_english_title_only() {
    let org = Org::new();
    org.range("active", 3);
    org.words(json!([item(3)])).unwrap();
    assert_eq!(fill(&org.w, "fake").unwrap(), ["r1-3"]);
    let (brief, title): (String, String) = org
        .w
        .conn()
        .query_row(
            "SELECT l.brief, r.title FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = 'r1-3'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, english(3));
    assert!(brief.contains(&english(3)), "{brief}");
    assert!(!brief.contains("Own "), "{brief}");
}
