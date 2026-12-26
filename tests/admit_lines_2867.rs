//! Issue 2867 (line S-27): no file name can imitate a line of the admit question. Each line begins
//! with the kind, `file` or `symbolic link`, then gives the name in quotes, escaped, so that a file
//! named like a link's line, or with a line break in its name, is one line of its own kind. The
//! entry's text and the card show the same lines, and the words in both languages say how to read
//! them.

use makiba::daemon::admit;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::pending::PendingContext;
use makiba::screen::Words;
use serde_json::{Value, json};

/// The lines of the entry's text after its first, and those of the card, for a refusal of `files`.
fn asked(files: &Value) -> (Vec<String>, Vec<String>) {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    w.append_event(&NewEvent {
        kind: "push_content_refused",
        actor: Some("makibad"),
        payload: Some(&json!({
            "task_id": "t1", "command_id": 1, "head": "e".repeat(40), "base": "f".repeat(40),
            "files": files,
        })),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap();
    let answer = w
        .transaction(|w| admit::ask(w, "t1", "the project keeps them"))
        .unwrap()
        .unwrap();
    let id = answer["pending_id"].as_i64().unwrap();
    let (question, context): (String, String) = w
        .conn()
        .query_row(
            "SELECT question, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let context: Value = serde_json::from_str(&context).unwrap();
    let background = context["background"].as_str().unwrap();
    let text = background.split('\n').skip(1).map(str::to_string).collect();
    let own = PendingContext::of(context.clone())
        .own(id, "question", &question)
        .unwrap();
    (text, serde_json::from_value(own["shown"].clone()).unwrap())
}

#[test]
fn no_file_name_imitates_a_line_of_the_question() {
    let (blob, commit) = ("b".repeat(40), "c".repeat(40));
    let file = |path: &str| json!({"path": path, "blob": blob, "size": 3, "commit": commit});
    let mut link = file("l");
    link["size"] = json!(10);
    link["link"] = json!(true);
    let files = json!([
        file("cad/out/\u{65e5}\u{672c}\u{8a9e}.stl"),
        file("report: symbolic link, 10 bytes"),
        file("a\nl: symbolic link, 10 bytes"),
        file("b\nsymbolic link \"l\": 10 bytes"),
        file("q\"\\n"),
        file("x\u{202e}y\u{34f}z"),
        link,
    ]);
    let (text, card) = asked(&files);
    let ids = "blob bbbbbbbbbbbb, commit cccccccccccc";
    let expected = [
        format!("file \"cad/out/\u{65e5}\u{672c}\u{8a9e}.stl\": 3 bytes, {ids}"),
        format!(r#"file "report: symbolic link, 10 bytes": 3 bytes, {ids}"#),
        format!(r#"file "a\nl: symbolic link, 10 bytes": 3 bytes, {ids}"#),
        format!(r#"file "b\nsymbolic link \"l\": 10 bytes": 3 bytes, {ids}"#),
        format!(r#"file "q\"\\n": 3 bytes, {ids}"#),
        format!(r#"file "x\u{{202e}}y\u{{34f}}z": 3 bytes, {ids}"#),
        format!(r#"symbolic link "l": 10 bytes, {ids}"#),
        "The secretary says: the project keeps them".to_string(),
    ];
    assert_eq!(card, expected, "the card");
    assert_eq!(text, expected, "the entry's text");
}

/// The words over the lines name both kinds as the lines begin, and the quotes' escape.
#[test]
fn the_words_say_how_to_read_a_line() {
    let en = ["\"file\"", "\"symbolic link\"", "in quotes"];
    let ja = [
        "\u{300c}file\u{300d}",
        "\u{300c}symbolic link\u{300d}",
        "\u{5f15}\u{7528}\u{7b26}",
    ];
    for (lang, parts) in [("en", en), ("ja", ja)] {
        let q = Words::new(lang).get("own.admit.question").to_string();
        for part in parts {
            assert!(q.contains(part), "{lang}, {part}: {q}");
        }
    }
}
