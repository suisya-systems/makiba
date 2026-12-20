//! Issue 2396, diff review round 1: a project whose `repository_mode` is chosen during setup, at
//! the question after the offer, gets its trust list in the place that mode names: `.makiba/`
//! under `limits`, `.github/` under `adapt`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const LINE: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample";

struct Shop {
    _tmp: tempfile::TempDir,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    calls: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Shop {
    /// `acme/shop` on main with a signers file only, registered as project `shop` with its asking
    /// chosen and its `repository_mode` not.
    fn new() -> Shop {
        Shop::with(false, &[])
    }

    /// The same, the file list cut short when `truncated`, with `more` files listed too.
    fn with(truncated: bool, more: &[&str]) -> Shop {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("mode-chosen-gh");
        let answers = ghdir.path().join("answers");
        let calls = ghdir.path().join("calls");
        std::fs::create_dir(&answers).unwrap();
        std::fs::create_dir(&calls).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nn=$(ls '{calls}' | wc -l)\nprintf '%s\\0' \"$@\" > '{calls}'/$(printf %06d \"$n\")\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            calls = calls.display(),
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let tree: Vec<Value> = [".github/acceptance-approvers", "README.md", "tests/a.rs"]
            .iter()
            .chain(more)
            .map(
                |p| json!({"path": p, "type": "blob", "mode": "100644", "sha": format!("sha-{p}")}),
            )
            .collect();
        let shop = Shop {
            _tmp: tmp,
            door,
            person,
            gh,
            answers,
            calls,
            _ghdir: ghdir,
        };
        shop.answer("repos_acme_shop", r#"{"default_branch": "main"}"#);
        shop.answer(
            "repos_acme_shop_git_trees_main_recursive_1",
            &json!({"truncated": truncated, "tree": tree}).to_string(),
        );
        shop.answer(
            "repos_acme_shop_rules_branches_main",
            "[{\"type\": \"deletion\"}, {\"type\": \"non_fast_forward\"}]\n",
        );
        shop.answer(
            "repos_acme_shop_pulls_head_acme:makiba-setup_state_open",
            "[]\n",
        );
        shop.answer(
            "repos_acme_shop_git_ref_heads_main",
            r#"{"object": {"sha": "base-sha"}}"#,
        );
        shop.answer("repos_acme_shop_git_refs", "{}");
        shop.answer("repos_acme_shop_contents_.github_trust-paths", "{}");
        shop.answer("repos_acme_shop_contents_.makiba_trust-paths", "{}");
        shop.answer(
            "repos_acme_shop_contents_.github_acceptance-approvers",
            "{}",
        );
        shop.answer(
            "repos_acme_shop_pulls",
            &json!({"number": 7, "html_url": "https://github.com/acme/shop/pull/7"}).to_string(),
        );
        shop.answer(
            "repos_acme_shop_contents_.github_acceptance-approvers_ref_main",
            &format!("{LINE}\n"),
        );
        shop.set("conversation_language", "en", None);
        shop.set("allowed_repo_owners", "acme", None);
        let w = StateWriter::open(&shop._tmp.path().join("state.db")).unwrap();
        w.ensure_project("shop", None, Some("https://github.com/acme/shop"))
            .unwrap();
        shop.set("merge_approval_mode", "acceptance", Some("shop"));
        shop.set("phase", "stable", Some("shop"));
        shop
    }

    fn answer(&self, key: &str, body: &str) {
        std::fs::write(self.answers.join(key), body).unwrap();
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set {key}: {r:?}");
    }

    fn setup(&self, typed: &str) -> String {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let mut out = Vec::new();
        let offer = Offer {
            signer: Ok(LINE.to_string()),
        };
        let gh = self.gh.display().to_string();
        let r = setup::run_offering(
            "acme/shop",
            None,
            &gh,
            Some(offer),
            &mut door,
            &mut input,
            &mut out,
        );
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        out
    }

    /// The API path of each call that writes (`-X <method>`).
    fn written_paths(&self) -> Vec<String> {
        let mut names: Vec<PathBuf> = std::fs::read_dir(&self.calls)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        names
            .iter()
            .filter_map(|p| {
                let raw = std::fs::read(p).unwrap();
                let mut args: Vec<String> = raw
                    .split(|b| *b == 0)
                    .map(|a| String::from_utf8(a.to_vec()).unwrap())
                    .collect();
                args.pop();
                args.iter()
                    .any(|a| a == "-X")
                    .then(|| args.last().unwrap().clone())
            })
            .collect()
    }
}

#[test]
fn limits_chosen_during_setup_puts_the_trust_list_in_the_makiba_folder() {
    let shop = Shop::new();
    // Yes to the offer, then the second of the modes (`limits`).
    let out = shop.setup("y\n2\n");
    let paths = shop.written_paths();
    assert!(
        paths.contains(&"repos/acme/shop/contents/.makiba/trust-paths".to_string()),
        "{paths:?}\n{out}"
    );
    assert!(
        !paths.iter().any(|p| p.ends_with(".github/trust-paths")),
        "{paths:?}\n{out}"
    );
}

/// The person is told, in their language, that the trust list goes elsewhere than proposed.
#[test]
fn the_moved_trust_list_is_said_in_the_persons_language() {
    for lang in ["en", "ja"] {
        let shop = Shop::new();
        shop.set("conversation_language", lang, None);
        let out = shop.setup("y\n2\n");
        let row = makiba::words::Words::new(lang).fill(
            "repomode.trust_moved",
            &[("x", ".makiba/trust-paths".into())],
        );
        assert!(out.contains(&row), "{lang}: {out}");
        assert!(
            row.contains(".makiba/trust-paths") && !row.contains("{x}"),
            "{row}"
        );
    }
}

/// A file list cut short may hide the other place's acceptance check: not "found" and a question.
#[test]
fn a_cut_list_with_one_acceptance_check_place_is_asked_about() {
    let shop = Shop::with(true, &[".makiba/acceptance-check"]);
    shop.answer(
        "repos_acme_shop_contents_.makiba_acceptance-check_ref_main",
        "acceptance\n",
    );
    let out = shop.setup("n\n");
    assert!(
        out.contains("cut short: does another of .github/acceptance-check and .makiba/acceptance-check name a different check?"),
        "{out}"
    );
    assert!(
        out.contains("The acceptance check (.github/acceptance-check): not known"),
        "{out}"
    );
}

#[test]
fn adapt_chosen_during_setup_keeps_the_trust_list_in_the_github_folder() {
    let shop = Shop::new();
    let out = shop.setup("y\n1\n");
    let paths = shop.written_paths();
    assert!(
        paths.contains(&"repos/acme/shop/contents/.github/trust-paths".to_string()),
        "{paths:?}\n{out}"
    );
    assert!(
        !paths.iter().any(|p| p.ends_with(".makiba/trust-paths")),
        "{paths:?}\n{out}"
    );
}
