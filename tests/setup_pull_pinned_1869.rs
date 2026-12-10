//! Issue 1869, diff review round 2: the pull request `makiba setup` offers is made from the
//! default branch's commit read before the question, not from a newer one the branch moved to
//! while the question stood: the files it writes were read there.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

/// A terminal that, when first read, moves the default branch on GitHub, then answers `y`.
struct Moving {
    head: PathBuf,
    answer: &'static [u8],
}

impl std::io::Read for Moving {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.answer.is_empty() {
            return Ok(0);
        }
        std::fs::write(&self.head, r#"{"object": {"sha": "moved"}}"#).unwrap();
        let n = self.answer.len();
        buf[..n].copy_from_slice(self.answer);
        self.answer = b"";
        Ok(n)
    }
}

#[test]
fn the_branch_is_made_where_the_files_were_read() {
    let tmp = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let ghdir = common::exe::private_folder("pinned-gh");
    let answers = ghdir.path().join("answers");
    let calls = ghdir.path().join("calls");
    std::fs::create_dir(&answers).unwrap();
    let gh = ghdir.path().join("gh");
    common::exe::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{calls}'\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            calls = calls.display(),
            answers = answers.display()
        ),
    );
    let tree = json!({"truncated": false, "tree": [
        {"path": "README.md", "type": "blob", "mode": "100644", "sha": "r"}]});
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
            r#"{"object": {"sha": "read"}}"#.into(),
        ),
        ("repos_acme_shop_git_refs", "{}".into()),
        ("repos_acme_shop_contents_.github_trust-paths", "{}".into()),
        (
            "repos_acme_shop_pulls",
            r#"{"html_url": "https://github.com/acme/shop/pull/7"}"#.into(),
        ),
    ] {
        std::fs::write(answers.join(name), body).unwrap();
    }
    let mut call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut input = std::io::BufReader::new(Moving {
        head: answers.join("repos_acme_shop_git_ref_heads_main"),
        answer: b"y\n",
    });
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
    assert_eq!(r, Ok(()), "{out}");
    let calls = std::fs::read_to_string(&calls).unwrap();
    let make = calls
        .lines()
        .find(|l| l.ends_with(" repos/acme/shop/git/refs"))
        .unwrap_or_else(|| panic!("no branch made: {calls}"));
    assert!(make.contains("-f sha=read "), "{make}");
}
