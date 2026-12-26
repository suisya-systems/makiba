//! Issue 2882: three limits of a request for new work that tests/person_request_2882.rs leaves out.
//!
//! - `request` takes its four arguments and no `idem` among them, which the door's own check of
//!   the names lets through for every verb.
//! - The duties read the entries once, however many requests are open: the cost of a longer history
//!   is counted in SQLite's virtual machine steps, not in time.
//! - The skill says what to do about a filing whose answer is not known yet, which Issue counts as
//!   filed for a request, and which word of the person starts one.

// source-scan: yes

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::duties;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

fn request(n: usize) -> Value {
    json!({"key": format!("{n:032x}"), "from": "sample-dm", "words_by": "ai",
           "text": "Make the page faster."})
}

/// A ledger in `dir`, its door, and the person's key.
fn org(dir: &Path) -> (StateWriter, Door, String) {
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&dir.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    (w, door, person)
}

#[test]
fn an_idem_among_the_arguments_is_refused_too() {
    let tmp = tempfile::tempdir().unwrap();
    let (w, door, person) = org(tmp.path());
    let ask = |args: Value| door.handle(Some(&person), "request", args, None, false);
    for idem in [json!("a"), json!(1), Value::Null] {
        let mut args = request(1);
        args["idem"] = idem;
        let e = ask(args).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
        assert!(e.message.contains("idem"), "{e:?}");
    }
    let held = || -> i64 {
        w.conn()
            .query_row("SELECT count(*) FROM person_requests", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(held(), 0);
    ask(request(1)).unwrap();
    assert_eq!(held(), 1);
}

/// The virtual machine steps of one read of the duties, which name `open` requests.
fn steps(w: &mut StateWriter, open: usize) -> u64 {
    let count = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&count);
    w.conn_mut()
        .progress_handler(
            1,
            Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    let read = duties::read(w.conn()).unwrap();
    w.conn_mut()
        .progress_handler(1, None::<fn() -> bool>)
        .unwrap();
    let named = read.iter().filter(|d| d.kind == "request_open").count();
    assert_eq!(named, open);
    count.load(Ordering::Relaxed)
}

/// What 400 answered entries of other matters add to one read while `open` requests are open.
fn cost_of_history(open: usize) -> u64 {
    let tmp = tempfile::tempdir().unwrap();
    let (mut w, door, person) = org(tmp.path());
    for n in 1..=open {
        door.handle(Some(&person), "request", request(n), None, false)
            .unwrap();
    }
    let before = steps(&mut w, open);
    for n in 0..400 {
        w.conn()
            .execute(
                "INSERT INTO pending (kind, question, context_json, status, answer)
                 VALUES ('question', ?1, '{\"why\":\"It is there.\"}', 'answered', 'yes')",
                [format!("Question {n}?")],
            )
            .unwrap();
    }
    steps(&mut w, open) - before
}

#[test]
fn the_duties_walk_the_entries_once_however_many_requests_are_open() {
    let one = cost_of_history(1);
    assert!(one > 0);
    assert_eq!(cost_of_history(12), one);
}

#[test]
fn the_skill_says_what_to_do_about_a_filing_not_known_yet() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/skills/issue/SKILL.md");
    let skill = std::fs::read_to_string(path).unwrap();
    let line = "   A filing whose answer is not known may still be on its way, and the list does not show it yet: do not take the next name for that Issue. Wait a minute, ask again under the same name, and list again. When the answer is still not known and the list does not have it, ask the person about the request (step 1) whether to file it again, and take the next name for it only on their yes, after one more look at the list.";
    assert!(skill.lines().any(|l| l == line));
}

#[test]
fn the_skill_says_which_issue_counts_as_filed_and_which_word_starts_one() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/skills/issue/SKILL.md");
    let skill = std::fs::read_to_string(path).unwrap();
    for line in [
        "   The word in an Issue proves nothing by itself: anyone can write it in a public repository. An Issue is filed for the request when the answer to one of its names gives the Issue's number. Count another one only when `view` shows `Request: (makiba-request-<id>)` alone on a line of its body, work the request asks for, and as `author` the account that wrote the Issues `makibad` filed. Where you cannot tell, ask the person about the request (step 1).",
        "That word says to start this Issue, or approves a range that lists it. An answer about what to file, where, or whether to file it again starts nothing, and the line stays. For a range that lists the Issue, take the line out before you draft the range: its read leaves the Issue out while the line stands, and a draft is not read again for it. The Issue still starts only when the person approves that range.",
    ] {
        assert!(skill.lines().any(|l| l == line), "not said: {line}");
    }
}
