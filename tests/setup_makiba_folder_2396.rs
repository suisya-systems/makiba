//! Issue 2396 (follow-up of Issue 2330): setup's pull request offer proposes makiba's trust list in
//! `.makiba/` under `repository_mode` `limits` and in `.github/` under `adapt`; the readiness lines
//! read each list from both places, as makibad does, and name the place found.
//!
//! `setup` runs in this process: the door with the person's key, and a stand-in `gh` that answers
//! each call by its last argument from a file and keeps every call's arguments, in order.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup::{self, Offer};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const SIGNERS: &str = ".github/acceptance-approvers";
const LINE: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample";
const OPEN_PULLS: &str = "repos_acme_shop_pulls_head_acme:makiba-setup_state_open";
const REF: &str = "repos_acme_shop_git_ref_heads_main";
const REFS: &str = "repos_acme_shop_git_refs";
const PULLS: &str = "repos_acme_shop_pulls";
const URL: &str = "https://github.com/acme/shop/pull/7";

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
    /// `acme/shop` on main with the files `paths` (each with the object id `sha-<path>`), registered
    /// as project `shop` whose choice of asking is made: nothing else to propose.
    fn registered(paths: &[&str]) -> Shop {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("makiba-folder-gh");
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
        let tree: Vec<Value> = paths
            .iter()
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
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        // Both history rules active, so that setup proposes no ruleset (Issue 1868).
        shop.answer(
            "repos_acme_shop_rules_branches_main",
            "[{\"type\": \"deletion\"}, {\"type\": \"non_fast_forward\"}]\n",
        );
        shop.answer(OPEN_PULLS, "[]\n");
        shop.answer(REF, r#"{"object": {"sha": "base-sha"}}"#);
        shop.answer(REFS, r#"{"ref": "refs/heads/makiba-setup"}"#);
        shop.answer("repos_acme_shop_contents_.github_trust-paths", "{}");
        shop.answer("repos_acme_shop_contents_.makiba_trust-paths", "{}");
        shop.answer(
            "repos_acme_shop_contents_.github_acceptance-approvers",
            "{}",
        );
        shop.answer(PULLS, &json!({"number": 7, "html_url": URL}).to_string());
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

    /// `makiba setup acme/shop` with the signer line `signer`, the terminal being `typed`.
    fn setup(&self, typed: &str) -> (Result<(), setup::Failure>, String) {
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
        (r, String::from_utf8(out).unwrap())
    }

    /// The last argument of each call that writes (`-X <method>`): the API path.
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

/// A project of mode `mode` with no trust list anywhere is offered one, in that mode's place.
fn offered(mode: &str) -> (Shop, String) {
    let shop = Shop::registered(&["README.md", "tests/a.rs", SIGNERS]);
    shop.set("repository_mode", mode, Some("shop"));
    shop.answer(
        "repos_acme_shop_contents_.github_acceptance-approvers_ref_main",
        &format!("{LINE}\n"),
    );
    let (r, out) = shop.setup("y\n\n");
    assert_eq!(r, Ok(()), "{out}");
    (shop, out)
}

#[test]
fn under_limits_the_offer_adds_the_trust_list_in_the_makiba_folder() {
    let (shop, out) = offered("limits");
    assert!(out.contains("adds .makiba/trust-paths ("), "{out}");
    assert!(!out.contains("adds .github/trust-paths"), "{out}");
    assert!(
        out.contains(&format!("Applied 1: pull request {URL}\n")),
        "{out}"
    );
    let paths = shop.written_paths();
    assert!(
        paths.contains(&"repos/acme/shop/contents/.makiba/trust-paths".to_string()),
        "{paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p.ends_with(".github/trust-paths")),
        "{paths:?}"
    );
}

#[test]
fn under_adapt_the_offer_adds_the_trust_list_in_the_github_folder() {
    let (shop, out) = offered("adapt");
    assert!(out.contains("adds .github/trust-paths ("), "{out}");
    assert!(!out.contains("adds .makiba/trust-paths"), "{out}");
    let paths = shop.written_paths();
    assert!(
        paths.contains(&"repos/acme/shop/contents/.github/trust-paths".to_string()),
        "{paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p.ends_with(".makiba/trust-paths")),
        "{paths:?}"
    );
}

/// A trust list in either place is a trust list: the offer adds none.
#[test]
fn a_trust_list_in_the_makiba_folder_is_found_and_not_offered_again() {
    let shop = Shop::registered(&["README.md", ".makiba/trust-paths", SIGNERS]);
    shop.set("repository_mode", "limits", Some("shop"));
    shop.answer(
        "repos_acme_shop_contents_.github_acceptance-approvers_ref_main",
        &format!("{LINE}\n"),
    );
    let (r, out) = shop.setup("");
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Nothing to apply.\n"), "{out}");
    assert!(shop.written_paths().is_empty());
}

/// The readiness line of an acceptance check found only in `.makiba/` names that place.
#[test]
fn the_readiness_line_names_the_makiba_folder_when_only_it_holds_the_check() {
    let shop = Shop::registered(&[
        "README.md",
        ".makiba/acceptance-check",
        ".makiba/trust-paths",
        SIGNERS,
    ]);
    shop.answer(
        "repos_acme_shop_contents_.makiba_acceptance-check_ref_main",
        "acceptance\n",
    );
    shop.answer(
        "repos_acme_shop_contents_.github_acceptance-approvers_ref_main",
        &format!("{LINE}\n"),
    );
    let (r, out) = shop.setup("n\n");
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains(".makiba/acceptance-check: acceptance. That check must pass"),
        "{out}"
    );
    assert!(!out.contains(".github/acceptance-check: "), "{out}");
}
