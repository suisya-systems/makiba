//! Issue 2327 (diff review round 1): choosing `limits` in the setup that proposed a ruleset and
//! `required_checks` applies neither; choosing `adapt` there applies both.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` read from a file and logs each `-X POST`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct Shop {
    _tmp: tempfile::TempDir,
    door: Door,
    person: String,
    gh: PathBuf,
    log: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Shop {
    fn new() -> Shop {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("repository-mode-first-gh");
        let answers = ghdir.path().join("answers");
        let log = ghdir.path().join("log");
        std::fs::create_dir(&answers).unwrap();
        std::fs::create_dir(&log).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in *' -X POST '*) printf '%s\\n' \"$*\" >> '{log}/posts'; echo '{{\"id\": 42}}'; exit 0;; esac\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display(),
            log = log.display()
        );
        common::exe::write(&gh, script);
        let write = |name: &str, body: &str| std::fs::write(answers.join(name), body).unwrap();
        write("repos_acme_shop", r#"{"default_branch": "main"}"#);
        write(
            "repos_acme_shop_git_trees_main_recursive_1",
            &json!({"truncated": false, "tree": []}).to_string(),
        );
        write("repos_acme_shop_rules_branches_main", "[]\n");
        write(
            "repos_acme_shop_branches_main_protection_required_status_checks",
            r#"{"contexts": ["tests"]}"#,
        );
        let shop = Shop {
            _tmp: tmp,
            door,
            person,
            gh,
            log,
            _ghdir: ghdir,
        };
        shop.set("conversation_language", "en", None);
        shop.set("allowed_repo_owners", "acme", None);
        let w = StateWriter::open(&shop._tmp.path().join("state.db")).unwrap();
        w.ensure_project("shop", None, Some("https://github.com/acme/shop"))
            .unwrap();
        shop.set("merge_approval_mode", "human", Some("shop"));
        shop
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set {key}: {r:?}");
    }

    fn get(&self, key: &str) -> Value {
        let args = json!({"action": "get", "key": key, "project": "shop"});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .map_err(|e| e.message)
            .unwrap()["value"]
            .clone()
    }

    fn setup(&self, typed: &str) -> String {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run("acme/shop", None, &gh, &mut door, &mut input, &mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        out
    }

    fn posts(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.join("posts"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
}

#[test]
fn limits_chosen_in_the_run_that_proposed_changes_applies_none() {
    let shop = Shop::new();
    let out = shop.setup("y\n2\n");
    assert_eq!(shop.get("repository_mode"), json!("limits"), "{out}");
    assert!(shop.posts().is_empty(), "{:?}\n{out}", shop.posts());
    assert_eq!(shop.get("required_checks"), Value::Null, "{out}");
    assert!(!out.contains("Applied 1."), "{out}");
}

/// Every word of the question has its row in both languages, and an unanswered question says so.
#[test]
fn a_question_left_unanswered_says_so_in_words() {
    for lang in ["en", "ja"] {
        let words = makiba::words::Words::new(lang);
        for key in [
            "question", "adapt", "limits", "type", "set", "later", "skipped", "unset",
        ] {
            let key = format!("repomode.{key}");
            assert_ne!(words.get(&key), key, "no words for {key} in {lang}");
        }
    }
    let shop = Shop::new();
    let out = shop.setup("y\n\n");
    let unset = makiba::words::Words::new("en").get("repomode.unset");
    assert!(out.contains(&unset), "{out}");
    assert_eq!(shop.get("repository_mode"), Value::Null);
}

/// A terminal that, when first read, has the person set `limits` in another shell, then says yes.
struct Meddle<'a> {
    shop: &'a Shop,
    answer: &'static [u8],
}

impl std::io::Read for Meddle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.answer.is_empty() {
            return Ok(0);
        }
        self.shop.set("repository_mode", "limits", Some("shop"));
        let n = self.answer.len();
        buf[..n].copy_from_slice(self.answer);
        self.answer = b"";
        Ok(n)
    }
}

/// The mode set to `limits` while the proposal waits for its yes is honoured when it is applied.
#[test]
fn limits_set_while_the_proposal_waits_applies_none_of_it() {
    let shop = Shop::new();
    let mut door = |verb: &str, args: Value| {
        shop.door
            .handle(Some(&shop.person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut input = std::io::BufReader::new(Meddle {
        shop: &shop,
        answer: b"y\n",
    });
    let mut out = Vec::new();
    let gh = shop.gh.display().to_string();
    let r = setup::run("acme/shop", None, &gh, &mut door, &mut input, &mut out);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    assert_eq!(shop.get("repository_mode"), json!("limits"), "{out}");
    assert!(shop.posts().is_empty(), "{:?}\n{out}", shop.posts());
    assert_eq!(shop.get("required_checks"), Value::Null, "{out}");
}

#[test]
fn adapt_chosen_in_the_same_run_applies_them() {
    let shop = Shop::new();
    let out = shop.setup("y\n1\n");
    assert_eq!(shop.get("repository_mode"), json!("adapt"), "{out}");
    assert_eq!(shop.posts().len(), 1, "{out}");
    assert_eq!(shop.get("required_checks"), json!("tests"), "{out}");
}
