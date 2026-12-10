//! Issue 1869, diff review round 1: a test folder whose path starts with `#` cannot be a line of
//! `.github/trust-paths`, which reads such a line as a comment (`design_approval::trust_list`).
//! The trust list `makiba setup` proposes leaves it out instead of writing a line that protects
//! nothing.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn a_test_folder_that_would_read_as_a_comment_is_not_proposed() {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("comment-gh");
    let answers = ghdir.path().join("answers");
    std::fs::create_dir(&answers).unwrap();
    let gh = ghdir.path().join("gh");
    common::exe::write(
        &gh,
        format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        ),
    );
    let tree = json!({"truncated": false, "tree": [
        {"path": "#suite/tests/a.rs", "type": "blob", "mode": "100644", "sha": "a"},
        {"path": "tests/b.rs", "type": "blob", "mode": "100644", "sha": "b"}]});
    for (name, body) in [
        (
            "repos_acme_shop",
            r#"{"default_branch": "main"}"#.to_string(),
        ),
        (
            "repos_acme_shop_git_trees_main_recursive_1",
            tree.to_string(),
        ),
        ("repos_acme_shop_rules_branches_main", "[]".into()),
        (
            "repos_acme_shop_pulls_head_acme:makiba-setup_state_open",
            "[]".into(),
        ),
        (
            "repos_acme_shop_git_ref_heads_main",
            r#"{"object": {"sha": "s1"}}"#.into(),
        ),
    ] {
        std::fs::write(answers.join(name), body).unwrap();
    }
    let mut call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut input = std::io::Cursor::new(b"n\n".to_vec());
    let mut out = Vec::new();
    let offer = Offer {
        signer: Err("no key".into()),
    };
    let r = setup::run_offering(
        "acme/shop",
        None,
        gh.to_str().unwrap(),
        Some(offer),
        &mut call,
        &mut input,
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("adds .github/trust-paths (.github/, .claude/, .mcp.json, tests/)."),
        "{out}"
    );
    assert!(!out.contains("#suite"), "{out}");
}
