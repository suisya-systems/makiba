//! Issue 1868: `makiba setup` proposes the project's `required_checks` only to a door that
//! compares `expect` on that set (its `propose` answer says `checks_expect`). An older makibad
//! would replace a set made while the question waits, so it is not offered there; the ruleset is.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` read from a file.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

/// What `makiba setup acme/shop` printed, answered no; `older`: the door's `propose` answer lacks
/// `checks_expect`, as an older makibad's does.
fn setup(older: bool) -> String {
    let tmp = tempfile::tempdir().unwrap();
    // SAFETY: each test runs in its own process under nextest; the value is the same for all.
    unsafe { std::env::set_var("MAKIBA_GOALS_DIR", tmp.path()) };
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("setup-older-door-gh");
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
    write("repos_acme_shop_rules_branches_main", "[]\n");
    write(
        "repos_acme_shop_branches_main_protection_required_status_checks",
        r#"{"contexts": ["tests"]}"#,
    );
    let mut call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    call(
        "config",
        json!({"action": "set", "key": "conversation_language", "value": "en"}),
    )
    .unwrap();
    let mut door = |verb: &str, args: Value| {
        let propose = verb == "setup" && args["action"] == "propose";
        let mut answer = call(verb, args)?;
        if propose {
            assert_eq!(answer["checks_expect"], json!(true), "{answer}");
            if older {
                answer.as_object_mut().unwrap().remove("checks_expect");
            }
        }
        Ok(answer)
    };
    let mut input = std::io::Cursor::new(b"n\n".to_vec());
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
    out
}

#[test]
fn an_older_door_is_not_offered_the_checks() {
    let out = setup(false);
    assert!(
        out.lines()
            .any(|l| l == "3. required_checks of shop: tests (what main requires; now not set)"),
        "{out}"
    );
    let out = setup(true);
    assert!(!out.contains("required_checks of"), "{out}");
    assert!(out.contains("3. ruleset of main on GitHub"), "{out}");
}
