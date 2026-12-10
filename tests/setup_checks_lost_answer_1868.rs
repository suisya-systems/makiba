//! Issue 1868: when the answer to `makiba setup`'s `required_checks` set is lost after the door
//! may have set it (the person's call answers `unavailable`), setup says it is not known whether
//! the item was applied, and how to see it; a refusal is still "Not applied".
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` read from a file. The repository's history rules are active, so no ruleset is
//! proposed.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::sync::Arc;

/// What `makiba setup acme/shop` printed, answered yes, with `lose` the kind the set of
/// `required_checks` answers after the door handled it; the stored value after.
fn setup(lose: ErrorKind) -> (String, Value) {
    let tmp = tempfile::tempdir().unwrap();
    // SAFETY: each test runs in its own process under nextest; the value is the same for all.
    unsafe { std::env::set_var("MAKIBA_GOALS_DIR", tmp.path()) };
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("setup-lost-answer-gh");
    let answers = ghdir.path().join("answers");
    std::fs::create_dir(&answers).unwrap();
    let gh = ghdir.path().join("gh");
    let script = format!(
        "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
        answers = answers.display()
    );
    common::exe::write(&gh, script);
    let write = |name: &str, body: &str| std::fs::write(answers.join(name), body).unwrap();
    write("repos_acme_shop", r#"{"default_branch": "main"}"#);
    write(
        "repos_acme_shop_git_trees_main_recursive_1",
        r#"{"truncated": false, "tree": []}"#,
    );
    write(
        "repos_acme_shop_rules_branches_main",
        r#"[{"type": "deletion"}, {"type": "non_fast_forward"}]"#,
    );
    write(
        "repos_acme_shop_branches_main_protection_required_status_checks",
        r#"{"contexts": ["tests"]}"#,
    );
    let call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    call(
        "config",
        json!({"action": "set", "key": "conversation_language", "value": "en"}),
    )
    .unwrap();
    let mut door = |verb: &str, args: Value| {
        let set = verb == "config" && args["key"] == "required_checks" && args["action"] == "set";
        let answer = call(verb, args)?;
        if set {
            return Err((lose, "the answer was lost".to_string()));
        }
        Ok(answer)
    };
    let mut input = std::io::Cursor::new(b"y\n".to_vec());
    let mut out = Vec::new();
    let r = setup::run(
        "acme/shop",
        None,
        &gh.display().to_string(),
        &mut door,
        &mut input,
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    let stored = call(
        "config",
        json!({"action": "get", "key": "required_checks", "project": "shop"}),
    )
    .unwrap()["value"]
        .clone();
    (out, stored)
}

#[test]
fn a_lost_answer_is_not_known_and_a_refusal_is_not_applied() {
    for lose in [ErrorKind::Unavailable, ErrorKind::Internal] {
        let (out, stored) = setup(lose);
        assert_eq!(stored, json!("tests"), "the door set it: {out}");
        assert!(
            out.lines().any(|l| l
                == "Not known whether 3 was applied: the answer was lost. Run makiba config get required_checks --project shop to see it."),
            "{out}"
        );
        assert!(!out.contains("Not applied 3"), "{out}");
    }
    let (out, _) = setup(ErrorKind::Conflict);
    assert!(
        out.lines()
            .any(|l| l
                == "Not applied 3: conflict: the answer was lost. Nothing else changed by it."),
        "{out}"
    );
}
