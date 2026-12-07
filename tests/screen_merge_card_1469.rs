//! Issue 1469: each entry of the screen model's `merges` carries a `card` that says, in the
//! model's language, what its approval is asked for: the pull request's title, the question, the
//! CI and the diff review in one line, the count of warnings and the name of the gate's text. The
//! approve control's words name the merge; its key and its confirmation stay.
//!
//! The entries and events are written into a fresh `state.db` in the shape the door and the PR
//! watch write them, read with `status_local::read`, and the model is built from that read. No
//! `makibad` runs. The Japanese is written as escapes: tools/check_language.py allows none here.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use tempfile::TempDir;

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;
const REPO: &str = "o/r";
const PR: i64 = 115;
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const TEST: &str = "89abcdef0123456789abcdef0123456789abcdef";
const TITLE: &str = "Pull request title words";
const REASON: &str = "passed: reason words of the gate";

const JA_ASK: &str = "#115 \u{3092}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3059}\u{304b}?";
const JA_APPROVE: &str = "\u{30de}\u{30fc}\u{30b8}\u{3092}\u{627f}\u{8a8d}\u{3059}\u{308b}";
const JA_REASON: &str = "\u{30b2}\u{30fc}\u{30c8}\u{306e}\u{5168}\u{6587}";
const JA_WARNINGS_1: &str = "\u{8b66}\u{544a} 1 \u{4ef6}";
const JA_WARNINGS_2: &str = "\u{8b66}\u{544a} 2 \u{4ef6}";
const JA_FAILED: &str = "\u{5931}\u{6557}";
const JA_PASSED: &str = "\u{6210}\u{529f}";
const JA_RUNNING: &str = "\u{5b9f}\u{884c}\u{4e2d}";
const JA_NOT_READ: &str = "\u{672a}\u{78ba}\u{8a8d}";
/// The gate line of the Issue, whole.
const JA_GATE: &str = "CI \u{306f}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3067}\u{5931}\u{6557}\u{3001}\u{6700}\u{65b0}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3067}\u{6210}\u{529f} \u{b7} \u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{5408}\u{683c}: \u{30d6}\u{30ed}\u{30c3}\u{30ab}\u{30fc} 0\u{3001}\u{30e1}\u{30b8}\u{30e3}\u{30fc} 1\u{3001}\u{30de}\u{30a4}\u{30ca}\u{30fc} 2";

struct Org {
    dir: TempDir,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("Task title words"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        Org { dir, w }
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap()
    }

    fn title(&self, pr: i64, title: &str) {
        self.event(
            "pr_read",
            json!({"repo": REPO, "pr": pr, "head_oid": HEAD, "title": title,
                   "merge_state": "ready"}),
        );
    }

    fn ci(&self, head: &str, status: &str) {
        self.event(
            "ci_completed",
            json!({"repo": REPO, "pr": PR, "head_oid": head, "status": status}),
        );
    }

    fn watch(&self, head: &str) {
        self.w
            .conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES
                 (?1, ?2, ?3, (SELECT id FROM runs WHERE task_id = 't1'))",
                rusqlite::params![REPO, PR, head],
            )
            .unwrap();
    }

    /// The gate's event, as the door records it: its test commit and its review when given.
    fn gate(&self, test_commit: Option<&str>, review: Option<Value>) -> i64 {
        let mut payload = json!({"repo": REPO, "pr": PR, "base": null, "head": HEAD,
                                 "result": "passed", "reason": REASON, "mode": "human",
                                 "allow": true, "verdict": "passed"});
        if let Some(t) = test_commit {
            payload["manifest_commit"] = json!(t);
            payload["paths"] = json!(["tests/a.rs"]);
        }
        if let Some(r) = review {
            payload["review"] = r;
        }
        self.event("acceptance_gate", payload)
    }

    fn context(gate_event: i64, warnings: &[&str]) -> String {
        json!({"repo": REPO, "pr": PR, "head": HEAD, "method": "squash", "mode": "human",
               "gate_event": gate_event, "reason": REASON, "warnings": warnings,
               "requested_by": "secretary", "text_sum": "0".repeat(64), "text": "text words"})
        .to_string()
    }

    fn entry(&self, gate_event: i64, warnings: &[&str]) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json) VALUES
                 ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Question words?', ?1)",
                [Org::context(gate_event, warnings)],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// The model's only merge entry in `lang`.
    fn merge(&self, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.dir.path().join("state.db")).unwrap();
        let m = screen::model(&status, NOW_MS, &Words::new(lang));
        let list = m["merges"].as_array().expect("merges[]").clone();
        assert_eq!(list.len(), 1, "{list:?}");
        list[0].clone()
    }

    fn card(&self, lang: &str) -> Value {
        let e = self.merge(lang);
        assert!(e["card"].is_object(), "no card: {e}");
        e["card"].clone()
    }

    fn gate_words(&self, lang: &str) -> String {
        let c = self.card(lang);
        c["gate_words"]
            .as_str()
            .unwrap_or_else(|| panic!("no gate_words: {c}"))
            .to_string()
    }
}

fn findings(blocker: i64, major: i64, minor: i64) -> Value {
    json!({"blocker": blocker, "major": major, "minor": minor})
}

fn review(state: &str, findings: Option<Value>) -> Value {
    let mut r = json!({"state": state, "head": HEAD, "reader": "reader-words"});
    if let Some(f) = findings {
        r["findings"] = f;
    }
    r
}

/// The Issue's case: CI failed at the test commit and passed at the head, the review passed.
fn issue_case(warnings: &[&str]) -> (Org, i64) {
    let org = Org::new();
    org.title(PR, TITLE);
    org.ci(TEST, "failed");
    org.ci(HEAD, "passed");
    let gate = org.gate(Some(TEST), Some(review("passed", Some(findings(0, 1, 2)))));
    let id = org.entry(gate, warnings);
    (org, id)
}

#[test]
fn the_card_says_the_approved_words_in_both_languages() {
    let (org, _) = issue_case(&["first warning words", "second warning words"]);
    let says = |lang: &str, want: Value| {
        let card = org.card(lang);
        for (k, v) in want.as_object().unwrap() {
            assert_eq!(card.get(k), Some(v), "{lang}: {k}: {card}");
        }
    };
    says(
        "en",
        json!({
            "title": TITLE,
            "ask_words": "Merge #115?",
            "gate_words": "CI failed at the test commit, passed at the head \u{b7} review passed: 0 blockers, 1 major, 2 minors",
            "warnings_words": "2 warnings",
            "reason_words": "The gate's full text",
        }),
    );
    says(
        "ja",
        json!({
            "title": TITLE,
            "ask_words": JA_ASK,
            "gate_words": JA_GATE,
            "warnings_words": JA_WARNINGS_2,
            "reason_words": JA_REASON,
        }),
    );
}

#[test]
fn the_approve_control_names_the_merge_and_keeps_its_key_and_confirmation() {
    let (org, id) = issue_case(&[]);
    for (lang, words) in [("en", "Approve the merge"), ("ja", JA_APPROVE)] {
        let ctl = org.merge(lang)["approve"].clone();
        assert_eq!(ctl["words"], json!(words), "{ctl}");
        assert_eq!(ctl["key"], json!("range.approve"), "{ctl}");
        assert_eq!(ctl["line"], Value::Null, "{ctl}");
        assert_eq!(ctl["confirm"]["act"], json!("merge_approve"), "{ctl}");
        assert_eq!(ctl["confirm"]["id"], json!(id.to_string()), "{ctl}");
        assert_eq!(
            screen::confirmed(&ctl, &id.to_string()),
            json!(format!("makiba merge approve {id}"))
        );
    }
}

#[test]
fn the_warnings_are_counted_and_null_with_none() {
    for (warnings, en, ja) in [
        (&[][..], Value::Null, Value::Null),
        (&["a"][..], json!("1 warning"), json!(JA_WARNINGS_1)),
        (&["a", "b"][..], json!("2 warnings"), json!(JA_WARNINGS_2)),
    ] {
        let (org, _) = issue_case(warnings);
        assert_eq!(org.card("en")["warnings_words"], en);
        assert_eq!(org.card("ja")["warnings_words"], ja);
    }
}

#[test]
fn the_title_is_the_newest_recorded_one_of_that_pull_request_or_null() {
    let org = Org::new();
    let gate = org.gate(None, None);
    org.entry(gate, &[]);
    // Another pull request's title is not taken.
    org.title(PR + 1, "another pull request's title");
    assert_eq!(org.card("en")["title"], Value::Null);
    org.title(PR, "an older title");
    org.title(PR, TITLE);
    org.title(PR + 1, "another pull request's newer title");
    assert_eq!(org.card("en")["title"], json!(TITLE));
}

#[test]
fn the_ci_line_names_each_result_at_the_test_commit_and_at_the_head() {
    let results = [
        ("failed", "failed", JA_FAILED),
        ("passed", "passed", JA_PASSED),
        ("running", "still running", JA_RUNNING),
        ("none", "not read", JA_NOT_READ),
        // A status that is none of the three is not given as a result.
        ("other", "not read", JA_NOT_READ),
    ];
    let set = |org: &Org, head: &str, result: &str| match result {
        "running" => org.watch(head),
        "none" => {}
        status => org.ci(head, status),
    };
    for (test, test_en, test_ja) in results {
        for (head, head_en, head_ja) in results {
            let org = Org::new();
            set(&org, TEST, test);
            set(&org, HEAD, head);
            let gate = org.gate(Some(TEST), None);
            org.entry(gate, &[]);
            let en = org.gate_words("en");
            let ci = format!("CI {test_en} at the test commit, {head_en} at the head");
            assert_eq!(
                en.split(" \u{b7} ").next(),
                Some(ci.as_str()),
                "{test} {head}"
            );
            let ja = org.gate_words("ja");
            let ci = format!(
                "CI \u{306f}\u{30c6}\u{30b9}\u{30c8}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3067}{test_ja}\u{3001}\u{6700}\u{65b0}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3067}{head_ja}"
            );
            assert_eq!(
                ja.split(" \u{b7} ").next(),
                Some(ci.as_str()),
                "{test} {head}"
            );
        }
    }
    // With no declared test, the head alone, whatever ran at another commit.
    for (head, head_en, head_ja) in results {
        let org = Org::new();
        org.ci(TEST, "failed");
        set(&org, HEAD, head);
        let gate = org.gate(None, None);
        org.entry(gate, &[]);
        let en = org.gate_words("en");
        let ci = format!("CI {head_en} at the head");
        assert_eq!(en.split(" \u{b7} ").next(), Some(ci.as_str()), "{head}");
        let ja = org.gate_words("ja");
        let ci =
            format!("CI \u{306f}\u{6700}\u{65b0}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{3067}{head_ja}");
        assert_eq!(ja.split(" \u{b7} ").next(), Some(ci.as_str()), "{head}");
    }
}

#[test]
fn a_test_commit_that_failed_and_then_passed_by_a_rerun_failed_as_the_gate_reads_it() {
    let org = Org::new();
    org.ci(TEST, "failed");
    org.ci(TEST, "passed");
    // At the head the newest result counts.
    org.ci(HEAD, "failed");
    org.ci(HEAD, "passed");
    let gate = org.gate(Some(TEST), Some(review("none", None)));
    org.entry(gate, &[]);
    assert_eq!(
        org.gate_words("en"),
        "CI failed at the test commit, passed at the head \u{b7} no review"
    );
}

#[test]
fn the_review_is_named_in_each_state() {
    let cases = [
        (
            Some(review("passed", Some(findings(0, 0, 0)))),
            "review passed: 0 blockers, 0 majors, 0 minors",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{5408}\u{683c}: \u{30d6}\u{30ed}\u{30c3}\u{30ab}\u{30fc} 0\u{3001}\u{30e1}\u{30b8}\u{30e3}\u{30fc} 0\u{3001}\u{30de}\u{30a4}\u{30ca}\u{30fc} 0",
        ),
        (
            Some(review("passed", Some(findings(0, 2, 1)))),
            "review passed: 0 blockers, 2 majors, 1 minor",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{5408}\u{683c}: \u{30d6}\u{30ed}\u{30c3}\u{30ab}\u{30fc} 0\u{3001}\u{30e1}\u{30b8}\u{30e3}\u{30fc} 2\u{3001}\u{30de}\u{30a4}\u{30ca}\u{30fc} 1",
        ),
        (
            Some(review("passed", None)),
            "review passed",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{5408}\u{683c}",
        ),
        (
            Some(review("passed", Some(Value::Null))),
            "review passed",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{5408}\u{683c}",
        ),
        (
            Some(review("blockers", Some(findings(1, 0, 2)))),
            "review found: 1 blocker, 0 majors, 2 minors",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{6307}\u{6458}: \u{30d6}\u{30ed}\u{30c3}\u{30ab}\u{30fc} 1\u{3001}\u{30e1}\u{30b8}\u{30e3}\u{30fc} 0\u{3001}\u{30de}\u{30a4}\u{30ca}\u{30fc} 2",
        ),
        (
            Some(review("blockers", Some(findings(2, 1, 0)))),
            "review found: 2 blockers, 1 major, 0 minors",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{6307}\u{6458}: \u{30d6}\u{30ed}\u{30c3}\u{30ab}\u{30fc} 2\u{3001}\u{30e1}\u{30b8}\u{30e3}\u{30fc} 1\u{3001}\u{30de}\u{30a4}\u{30ca}\u{30fc} 0",
        ),
        (
            Some(review("not-required", None)),
            "no review needed",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{4e0d}\u{8981}",
        ),
        (
            Some(review("none", None)),
            "no review",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{306a}\u{3057}",
        ),
        (
            Some(review("stale", None)),
            "review is of an older commit",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{306f}\u{4ee5}\u{524d}\u{306e}\u{30b3}\u{30df}\u{30c3}\u{30c8}\u{306e}\u{3082}\u{306e}",
        ),
        (
            Some(review("not-established", None)),
            "review gave no result",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{306e}\u{7d50}\u{679c}\u{306a}\u{3057}",
        ),
        (
            None,
            "review not read",
            "\u{30ec}\u{30d3}\u{30e5}\u{30fc}\u{672a}\u{78ba}\u{8a8d}",
        ),
    ];
    for (rv, en, ja) in cases {
        let org = Org::new();
        org.ci(HEAD, "passed");
        let gate = org.gate(None, rv.clone());
        org.entry(gate, &[]);
        assert_eq!(
            org.gate_words("en"),
            format!("CI passed at the head \u{b7} {en}"),
            "{rv:?}"
        );
        let words = org.gate_words("ja");
        assert_eq!(words.split(" \u{b7} ").nth(1), Some(ja), "{rv:?}");
    }
    // An entry whose gate event is not found still has its line.
    let org = Org::new();
    org.ci(HEAD, "passed");
    org.entry(999_999, &[]);
    assert_eq!(
        org.gate_words("en"),
        "CI passed at the head \u{b7} review not read"
    );
}

#[test]
fn the_card_follows_the_gate_event_its_entry_names() {
    let (org, id) = issue_case(&[]);
    let before = org.gate_words("en");
    // A later verdict of the same pull request is not the one the entry was written from.
    let later = org.gate(None, Some(review("blockers", Some(findings(3, 0, 0)))));
    assert_eq!(org.gate_words("en"), before);
    // The door refreshes an open entry's context with a new reading: the card follows it.
    org.w
        .conn()
        .execute(
            "UPDATE pending SET context_json = ?1 WHERE id = ?2",
            rusqlite::params![Org::context(later, &["a new warning"]), id],
        )
        .unwrap();
    let card = org.card("en");
    assert_eq!(
        card["gate_words"],
        json!("CI passed at the head \u{b7} review found: 3 blockers, 0 majors, 0 minors")
    );
    assert_eq!(card["warnings_words"], json!("1 warning"));
}

#[test]
fn only_the_title_holds_text_of_a_record() {
    let (org, _) = issue_case(&["first warning words"]);
    for lang in ["en", "ja"] {
        let card = org.card(lang);
        for (field, v) in card.as_object().unwrap() {
            if field == "title" {
                continue;
            }
            let mut texts = Vec::new();
            strings_of(v, &mut texts);
            for text in texts {
                for words in [
                    REPO,
                    TITLE,
                    REASON,
                    HEAD,
                    TEST,
                    "first warning words",
                    "reader-words",
                    "Question words?",
                    "Task title words",
                ] {
                    assert!(!text.contains(words), "{field} {text:?} holds {words:?}");
                }
                assert!(!text.contains('{'), "{field} {text:?} is not filled");
            }
        }
    }
}

/// Every string of `v`, at any depth.
fn strings_of<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|e| strings_of(e, out)),
        Value::Object(o) => o.values().for_each(|e| strings_of(e, out)),
        _ => {}
    }
}

#[test]
fn every_word_of_the_card_is_in_both_tables() {
    let of = |lang: &str| -> Vec<&'static str> {
        let mut keys: Vec<_> = Words::keys(lang)
            .into_iter()
            .filter(|k| k.starts_with("merge."))
            .collect();
        keys.sort_unstable();
        keys
    };
    assert!(!of("en").is_empty());
    assert_eq!(of("en"), of("ja"));
}
