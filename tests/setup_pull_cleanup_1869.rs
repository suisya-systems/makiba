//! Issue 1869, diff review round 3: a write of the pull request that fails after the branch
//! `makiba-setup` was made (a file GitHub refuses, as when the default branch moved between the
//! reads) removes that branch, so the next `makiba setup` can make it again; nothing is left for
//! the person to delete by hand.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn a_failed_write_removes_the_branch_it_made() {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("cleanup-gh");
    let answers = ghdir.path().join("answers");
    let calls = ghdir.path().join("calls");
    std::fs::create_dir(&answers).unwrap();
    let gh = ghdir.path().join("gh");
    common::exe::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{calls}'\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: sha does not match (HTTP 409)' >&2\nexit 1\n",
            calls = calls.display(),
            answers = answers.display()
        ),
    );
    let tree = json!({"truncated": false, "tree": [
        {"path": "README.md", "type": "blob", "mode": "100644", "sha": "r"}]});
    // No answer for the write of the trust list: GitHub refuses it.
    for (name, body) in [
        (
            "repos_acme_shop",
            r#"{"default_branch": "main"}"#.to_string(),
        ),
        (
            "repos_acme_shop_git_trees_main_recursive_1",
            tree.to_string(),
        ),
        // Both history rules active, so that setup proposes no ruleset (Issue 1868).
        (
            "repos_acme_shop_rules_branches_main",
            r#"[{"type": "deletion"}, {"type": "non_fast_forward"}]"#.into(),
        ),
        (
            "repos_acme_shop_pulls_head_acme:makiba-setup_state_open",
            "[]".into(),
        ),
        (
            "repos_acme_shop_git_ref_heads_main",
            r#"{"object": {"sha": "s1"}}"#.into(),
        ),
        ("repos_acme_shop_git_refs", "{}".into()),
        ("repos_acme_shop_git_refs_heads_makiba-setup", "".into()),
    ] {
        std::fs::write(answers.join(name), body).unwrap();
    }
    let mut call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut input = std::io::Cursor::new(b"y\n\n".to_vec());
    let mut out = Vec::new();
    let r = setup::run_offering(
        "acme/shop",
        None,
        gh.to_str().unwrap(),
        Some(Offer {
            signer: Err("no key".into()),
        }),
        &mut call,
        &mut input,
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert!(r.is_err(), "{out}");
    assert!(
        out.contains("Not applied 3: writing .github/trust-paths: "),
        "{out}"
    );
    assert!(
        out.contains("branch makiba-setup is removed again"),
        "{out}"
    );
    let calls = std::fs::read_to_string(&calls).unwrap();
    assert!(
        calls.lines().any(|l| l
            == "api -X DELETE --hostname github.com repos/acme/shop/git/refs/heads/makiba-setup"),
        "{calls}"
    );
}
