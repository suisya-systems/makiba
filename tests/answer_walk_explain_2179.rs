//! Issue 2179: the person's walk (`makiba answer` with no arguments) offers "explain more" and
//! shows the explanation recorded for an entry (goal G10: the person decides from what the screen
//! shows, in their own language).
//!
//! 1. `e` on an item whose `pending[].explain` is an object (a question, a landing, a hand-merge
//!    request) asks for an optional note and acts the Command of the existing line
//!    `answer <id> explain [--note <t>]`, then moves on; the keys name it with the screen's word
//!    `answer.explain.control`. An entry with the secretary (`explain` null) and a range offer
//!    no `e`, and `e` there acts nothing.
//! 2. The recorded explanation is printed whole, escaped, before the keys, under the row
//!    `explained`; while one is awaited the row `explain_waiting` is printed with the request's
//!    time.
//! 3. Both rows exist in en and ja.

use clap::Parser;
use makiba::answer_walk::{Waiting, waiting, walk};
use makiba::cli::{Command as Verb, Makiba, request};
use makiba::words::Words;
use serde_json::{Value, json};

fn line(args: &[&str]) -> Verb {
    Makiba::try_parse_from(std::iter::once("makiba").chain(args.iter().copied()))
        .unwrap()
        .verb
}

fn entry(id: i64, kind: &str, explain: Value, context: Value) -> Value {
    json!({"id": id, "kind": kind, "status": "open", "task_id": "t1",
           "question": format!("Question {id}?"), "context": context, "explain": explain})
}

fn status(lang: &str, pending: Vec<Value>) -> Value {
    json!({"conversation_language": lang, "pending": pending, "ranges": [
        {"id": 9, "project": "p", "status": "proposed", "issues": [7]}]})
}

fn walked(status: &Value, items: &[Waiting], input: &[&str]) -> (Vec<Verb>, String) {
    let mut lines = input.iter().map(|l| format!("{l}\n"));
    let mut read = || lines.next();
    let mut out = Vec::new();
    let mut acted = Vec::new();
    walk(status, items, &mut read, &mut out, &mut |c| acted.push(c));
    (acted, String::from_utf8(out).unwrap())
}

fn none() -> Value {
    json!({"asked": null, "explained": null, "waiting": false})
}

#[test]
fn e_acts_the_existing_explain_line_with_or_without_a_note() {
    let st = status(
        "en",
        vec![
            entry(1, "question", none(), json!({})),
            entry(
                2,
                "merge",
                none(),
                json!({"repo": "o/p", "pr": 3, "head": "a".repeat(40)}),
            ),
            entry(
                3,
                "merge",
                none(),
                json!({"repo": "o/p", "pr": 4, "head": "b".repeat(40), "hand": true}),
            ),
        ],
    );
    let items = waiting(&st);
    let (acted, out) = walked(
        &st,
        &items[..3],
        &["e", "what is unclear", "e", "", "e", ""],
    );
    let want = [
        line(&["answer", "1", "explain", "--note", "what is unclear"]),
        line(&["answer", "2", "explain"]),
        line(&["answer", "3", "explain"]),
    ];
    assert_eq!(acted.len(), 3, "{acted:?}\n{out}");
    for (got, want) in acted.into_iter().zip(want) {
        assert_eq!(request(got).unwrap(), request(want).unwrap());
    }
    let control = Words::new("en").get("answer.explain.control");
    assert!(out.contains(&format!("[e] {control}")), "{out}");
}

#[test]
fn an_entry_with_the_secretary_and_a_range_offer_no_e() {
    let st = status("en", vec![entry(1, "permission", Value::Null, json!({}))]);
    let items = waiting(&st);
    assert_eq!(items.len(), 2);
    let (acted, out) = walked(&st, &items, &["e", "", "e", ""]);
    assert!(acted.is_empty(), "{acted:?}\n{out}");
    assert!(!out.contains("[e]"), "{out}");
}

#[test]
fn the_recorded_explanation_is_printed_whole_before_the_keys() {
    let explained = json!({"asked": null, "waiting": false, "explained": {
        "at": "2026-12-15T10:00:00Z", "language": "en",
        "text": "First line.\nSecond line.\u{202e}hidden"}});
    let st = status("en", vec![entry(1, "question", explained, json!({}))]);
    let items = waiting(&st);
    let (_, out) = walked(&st, &items[..1], &["q"]);
    let head = Words::answer("en").fill("explained", &[("at", "2026-12-15T10:00:00Z".to_string())]);
    let keys = out.find("[y]").expect(&out);
    let at = out.find(&head).expect(&out);
    assert!(at < keys, "{out}");
    assert!(
        out.contains("First line.\n") && out.contains("Second line.\\u{202e}hidden"),
        "{out}"
    );
    assert!(out.find("Second line").unwrap() < keys, "{out}");
    assert!(!out.contains("explanation is awaited"), "{out}");
}

#[test]
fn a_request_still_awaited_prints_the_waiting_line_with_its_time() {
    let waiting_state = json!({"asked": {"at": "2026-12-15T11:00:00Z", "note": "why?"},
        "explained": null, "waiting": true});
    for lang in ["en", "ja"] {
        let st = status(
            lang,
            vec![entry(1, "question", waiting_state.clone(), json!({}))],
        );
        let items = waiting(&st);
        let (_, out) = walked(&st, &items[..1], &["q"]);
        let want = Words::answer(lang).fill(
            "explain_waiting",
            &[("at", "2026-12-15T11:00:00Z".to_string())],
        );
        let at = out.find(&want).unwrap_or_else(|| panic!("{want}\n{out}"));
        assert!(at < out.find("[y]").unwrap(), "{out}");
    }
}

#[test]
fn both_rows_exist_in_en_and_ja() {
    for key in ["explained", "explain_waiting"] {
        let en = Words::answer("en").get(key);
        let ja = Words::answer("ja").get(key);
        assert_ne!(en, key, "en lacks {key}");
        assert_ne!(ja, key, "ja lacks {key}");
        assert_ne!(en, ja, "{key} is not translated");
        assert!(en.contains("{at}") && ja.contains("{at}"), "{en} / {ja}");
    }
}
