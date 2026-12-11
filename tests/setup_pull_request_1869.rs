//! Issue 1869 (slice B of Issue 1865): where the default branch lacks `.github/trust-paths` or the
//! approval key's line in `.github/acceptance-approvers`, the person's `makiba setup` lists one more
//! item: a pull request from the branch `makiba-setup` that adds them, opened with the person's
//! `gh` after the other items are applied. makiba never merges it and never asks for it.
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

const TRUST: &str = ".github/trust-paths";
const SIGNERS: &str = ".github/acceptance-approvers";
const LINE: &str = "makiba-owner namespaces=\"makiba-acceptance-approval\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample";
const HEADER: &str = "# makiba always asks the person about a design that changes a path listed here.\n# One path on each line; a folder ends with /\n";
const OPEN_PULLS: &str = "repos_acme_shop_pulls_head_acme:makiba-setup_state_open";
const REF: &str = "repos_acme_shop_git_ref_heads_main";
const REFS: &str = "repos_acme_shop_git_refs";
const PULLS: &str = "repos_acme_shop_pulls";
const URL: &str = "https://github.com/acme/shop/pull/7";
// Issue 1912: when to land the pull request, and what landing it changes.
const LAND: &str =
    "You land it on GitHub, as soon as you have read it: makiba will not merge it or remind you.";
const TRUST_CHANGE: &str = "Until main has the trust list, every design that waits for approval and every edit of an existing test comes to you. After that, makiba still asks about a design that changes a listed path, and can let some other changes go on without you.";
const KEY_CHANGE: &str = "If this repository's CI checks the approvals you sign, they can pass it only once main has the key's line.";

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
    /// `acme/shop` on main with the files `paths` (each with the object id `sha-<path>`); the
    /// file list cut short when `truncated`. Every write `gh` is asked for is answered.
    fn new(paths: &[&str], truncated: bool) -> Shop {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("pull-gh");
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
            &json!({"truncated": truncated, "tree": tree}).to_string(),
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
        shop.answer(
            "repos_acme_shop_contents_.github_acceptance-approvers",
            "{}",
        );
        shop.answer(PULLS, &json!({"number": 7, "html_url": URL}).to_string());
        shop.set("conversation_language", "en", None);
        shop
    }

    /// The same, registered as project `shop` whose choice of asking is made: nothing else to
    /// propose.
    fn registered(paths: &[&str]) -> Shop {
        let shop = Shop::new(paths, false);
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

    fn drop_answer(&self, key: &str) {
        std::fs::remove_file(self.answers.join(key)).unwrap();
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set {key}: {r:?}");
    }

    fn get(&self, key: &str) -> Value {
        let args = json!({"action": "get", "key": key});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .unwrap()["value"]
            .clone()
    }

    /// `makiba setup acme/shop` with the signer line `signer`, the terminal being `typed`.
    fn setup(
        &self,
        signer: Result<&str, &str>,
        typed: &str,
    ) -> (Result<(), setup::Failure>, String) {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let mut out = Vec::new();
        let offer = Offer {
            signer: signer.map(str::to_string).map_err(str::to_string),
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

    /// Every call `gh` was given, in order, each its arguments.
    fn calls(&self) -> Vec<Vec<String>> {
        let mut names: Vec<PathBuf> = std::fs::read_dir(&self.calls)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        names
            .iter()
            .map(|p| {
                let raw = std::fs::read(p).unwrap();
                let mut args: Vec<String> = raw
                    .split(|b| *b == 0)
                    .map(|a| String::from_utf8(a.to_vec()).unwrap())
                    .collect();
                args.pop();
                args
            })
            .collect()
    }

    /// The calls that write (`-X <method>`).
    fn writes(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|c| c.iter().any(|a| a == "-X"))
            .collect()
    }
}

/// The value of `-f <name>=<value>` in `call`.
fn field<'a>(call: &'a [String], name: &str) -> Option<&'a str> {
    call.windows(2)
        .find(|w| w[0] == "-f" && w[1].starts_with(&format!("{name}=")))
        .map(|w| &w[1][name.len() + 1..])
}

/// The body the pull request was opened with.
fn body_of(writes: &[Vec<String>]) -> &str {
    let opened = writes
        .iter()
        .find(|c| c.last().unwrap() == "repos/acme/shop/pulls")
        .expect("the pull request is opened");
    field(opened, "body").expect("a body")
}

fn unbase64(s: &str) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = A.iter().position(|a| *a == c).expect("base64") as u32;
        bits = bits << 6 | v;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// A repository that has neither gets one item for both, last, and on yes the branch, the two
/// files and the pull request, after the other items are applied.
#[test]
fn a_repository_without_either_gets_one_pull_request_for_both() {
    let shop = Shop::new(
        &[
            "README.md",
            "src/x.rs",
            "tests/a.rs",
            "web/spec/b.js",
            "web/spec/c/d.js",
        ],
        false,
    );
    let (r, out) = shop.setup(Ok(LINE), "y\n\n");
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("Proposed on one yes: 1 to 2 together, then 3:\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "3. pull request to acme/shop from branch makiba-setup, opened after the items above: adds {TRUST} (.github/, .claude/, .mcp.json, tests/, web/spec/) and the approval key's line to {SIGNERS}. {LAND} {TRUST_CHANGE} {KEY_CHANGE}\n"
        )),
        "{out}"
    );
    assert!(out.contains("Apply 1 to 3? [y/N] "), "{out}");
    assert!(
        out.contains(&format!("Applied 3: pull request {URL}\n")),
        "{out}"
    );
    assert_eq!(shop.get("allowed_repo_owners"), json!("acme"), "{out}");

    let writes = shop.writes();
    assert_eq!(writes.len(), 4, "{writes:?}");
    let last = |c: &Vec<String>| c.last().unwrap().clone();
    assert_eq!(last(&writes[0]), "repos/acme/shop/git/refs");
    assert_eq!(field(&writes[0], "ref"), Some("refs/heads/makiba-setup"));
    assert_eq!(field(&writes[0], "sha"), Some("base-sha"));
    assert_eq!(
        last(&writes[1]),
        format!("repos/acme/shop/contents/{TRUST}")
    );
    assert_eq!(field(&writes[1], "branch"), Some("makiba-setup"));
    assert_eq!(field(&writes[1], "sha"), None);
    assert_eq!(
        unbase64(field(&writes[1], "content").unwrap()),
        format!("{HEADER}.github/\n.claude/\n.mcp.json\ntests/\nweb/spec/\n")
    );
    assert_eq!(
        last(&writes[2]),
        format!("repos/acme/shop/contents/{SIGNERS}")
    );
    assert_eq!(field(&writes[2], "sha"), None);
    assert_eq!(
        unbase64(field(&writes[2], "content").unwrap()),
        format!("{LINE}\n")
    );
    assert_eq!(last(&writes[3]), "repos/acme/shop/pulls");
    assert_eq!(field(&writes[3], "head"), Some("makiba-setup"));
    assert_eq!(field(&writes[3], "base"), Some("main"));
    assert_eq!(
        field(&writes[3], "body"),
        Some(
            format!(
                "makiba setup acme/shop opened this pull request: it adds {TRUST} (.github/, .claude/, .mcp.json, tests/, web/spec/) and the approval key's line to {SIGNERS}.\n\nLand it as soon as you have read it: makiba will not merge it or remind you.\n\n{TRUST_CHANGE} {KEY_CHANGE}"
            )
            .as_str()
        )
    );
    // No GitHub new-file link is printed any more.
    assert!(!out.contains("github.com/acme/shop/new/"), "{out}");
}

/// A repository that has both gets no item and no write.
#[test]
fn a_repository_with_both_gets_nothing() {
    let shop = Shop::registered(&["README.md", TRUST, SIGNERS]);
    shop.answer(
        "repos_acme_shop_contents_.github_acceptance-approvers_ref_main",
        &format!("other line\n  {LINE}  \n"),
    );
    let (r, out) = shop.setup(Ok(LINE), "");
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Nothing to apply.\n"), "{out}");
    assert!(!out.contains("makiba-setup"), "{out}");
    assert!(shop.writes().is_empty());
    let read = shop
        .calls()
        .into_iter()
        .find(|c| c.last().unwrap().contains("acceptance-approvers"))
        .expect("the signers file is read");
    assert!(
        read.windows(2)
            .any(|w| w[0] == "-H" && w[1] == "Accept: application/vnd.github.raw"),
        "{read:?}"
    );
}

/// A signers file without the key's line: only that part, alone, its object id named and the
/// line added after what it holds. A failure there says only what failed.
#[test]
fn a_signers_file_without_the_line_gets_it_added() {
    let shop = Shop::registered(&["README.md", TRUST, SIGNERS]);
    shop.answer(
        "repos_acme_shop_contents_.github_acceptance-approvers_ref_main",
        "other line",
    );
    let (r, out) = shop.setup(Ok(LINE), "y\n");
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Proposed on yes:\n"), "{out}");
    assert!(
        out.contains(&format!(
            "1. pull request to acme/shop from branch makiba-setup: adds the approval key's line to {SIGNERS}. {LAND} {KEY_CHANGE}\n"
        )),
        "{out}"
    );
    assert!(out.contains("Apply 1? [y/N] "), "{out}");
    assert!(
        out.contains(&format!("Applied 1: pull request {URL}\n")),
        "{out}"
    );
    let writes = shop.writes();
    let put = writes
        .iter()
        .find(|c| c.last().unwrap().ends_with(SIGNERS))
        .expect("the signers file is written");
    assert_eq!(field(put, "sha"), Some(format!("sha-{SIGNERS}").as_str()));
    assert_eq!(
        unbase64(field(put, "content").unwrap()),
        format!("other line\n{LINE}\n")
    );
    assert!(!writes.iter().any(|c| c.last().unwrap().ends_with(TRUST)));
    let body = body_of(&writes);
    assert!(
        body.ends_with(&format!("remind you.\n\n{KEY_CHANGE}")),
        "{body}"
    );

    // The item alone, failing: no words of other items applied.
    let shop = Shop::registered(&["README.md", TRUST]);
    shop.drop_answer(REFS);
    let (r, out) = shop.setup(Ok(LINE), "y\n");
    assert!(r.is_err(), "{out}");
    assert!(
        out.contains("Not applied 1: making branch makiba-setup: "),
        "{out}"
    );
    assert!(!out.contains("applied."), "{out}");
    assert!(!out.contains("Applied"), "{out}");
}

/// No answer, a list cut short: nothing is written.
#[test]
fn no_yes_and_a_list_cut_short_write_nothing() {
    let shop = Shop::new(&["README.md"], false);
    let (r, out) = shop.setup(Ok(LINE), "n\n");
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("3. pull request to acme/shop"), "{out}");
    assert!(shop.writes().is_empty(), "{out}");

    let shop = Shop::new(&["README.md"], true);
    let (r, out) = shop.setup(Ok(LINE), "y\n\n");
    assert_eq!(r, Ok(()), "{out}");
    assert!(!out.contains("makiba-setup"), "{out}");
    assert!(shop.writes().is_empty(), "{out}");
}

/// An open pull request from makiba-setup: no item, and one question that names what is still
/// missing on the default branch and claims nothing of what the pull request holds.
#[test]
fn an_open_pull_request_is_a_question() {
    let shop = Shop::registered(&["README.md"]);
    shop.answer(OPEN_PULLS, r#"[{"number": 5}]"#);
    let (r, out) = shop.setup(Ok(LINE), "");
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Nothing to apply.\n"), "{out}");
    assert!(
        out.contains(&format!(
            "- pull request #5 from makiba-setup is open; {TRUST} and {SIGNERS} still missing on main: land or close it, then run makiba setup again\n"
        )),
        "{out}"
    );
    assert!(shop.writes().is_empty());
    assert!(
        !shop
            .calls()
            .iter()
            .any(|c| c.last().unwrap().contains("/files")),
        "the pull request's files are not read"
    );
}

/// No approval key: the trust list alone, and the reason as a question.
#[test]
fn no_approval_key_offers_the_trust_list_and_says_why() {
    let shop = Shop::registered(&["README.md"]);
    let (r, out) = shop.setup(Err("no key at /x/approval.key"), "y\n");
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains(&format!(
            "1. pull request to acme/shop from branch makiba-setup: adds {TRUST} (.github/, .claude/, .mcp.json). {LAND} {TRUST_CHANGE}\n"
        )),
        "{out}"
    );
    assert!(
        out.contains("- approval key: no key at /x/approval.key; run makiba up first\n"),
        "{out}"
    );
    let writes = shop.writes();
    assert!(writes.iter().any(|c| c.last().unwrap().ends_with(TRUST)));
    assert!(!writes.iter().any(|c| c.last().unwrap().ends_with(SIGNERS)));
    let body = body_of(&writes);
    assert!(
        body.ends_with(&format!("remind you.\n\n{TRUST_CHANGE}")),
        "{body}"
    );
}

/// A failure after the other items are applied leaves them applied and says so.
#[test]
fn a_failure_of_the_pull_request_leaves_the_rest_applied() {
    let shop = Shop::new(&["README.md"], false);
    shop.drop_answer(REFS);
    let (r, out) = shop.setup(Ok(LINE), "y\n\n");
    assert!(r.is_err(), "{out}");
    assert!(out.contains("Applied 1.\nApplied 2.\n"), "{out}");
    assert!(
        out.contains("Not applied 3: making branch makiba-setup: "),
        "{out}"
    );
    assert!(
        out.contains("delete branch makiba-setup on GitHub, then run makiba setup again. 1 to 2 are applied.\n"),
        "{out}"
    );
    assert_eq!(shop.get("allowed_repo_owners"), json!("acme"), "{out}");
    assert!(
        !shop
            .writes()
            .iter()
            .any(|c| c.last().unwrap() == "repos/acme/shop/pulls")
    );
}

/// Issue 1912: the list of a kept read says when to land and what landing changes too.
#[test]
fn a_kept_read_says_when_to_land_and_what_changes() {
    let shop = Shop::registered(&["README.md"]);
    let proposal = json!({"action": "propose", "repo": "acme/shop", "slug": "shop",
        "register": false, "ci_reported": false, "add_owner": false, "owners_read": "",
        "hosts_read": "", "hosts": [], "notes": [], "branch": "main", "commit": "base-sha",
        "pull": {"trust_list": [".github/"], "signers": null, "line": "unknown"}});
    let mut door = |verb: &str, args: Value| {
        shop.door
            .handle(Some(&shop.person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let read = door("setup", proposal).unwrap()["read"].as_i64().unwrap();
    let mut out = Vec::new();
    let r = setup::apply_read_offering(
        "acme/shop",
        "shop",
        read,
        false,
        &shop.gh.display().to_string(),
        &Offer {
            signer: Ok(LINE.to_string()),
        },
        &mut door,
        &mut "n\n".as_bytes(),
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains(&format!(
            "1. pull request to acme/shop from branch makiba-setup: adds {TRUST} (.github/) and the approval key's line to {SIGNERS} if it is not there yet. {LAND} {TRUST_CHANGE} {KEY_CHANGE}\n"
        )),
        "{out}"
    );
    assert!(shop.writes().is_empty(), "{out}");
}
