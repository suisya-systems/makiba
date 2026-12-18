//! Issue 2327 (slice A): a project's `repository_mode`, `adapt` or `limits`, never inferred.
//!
//! - Only the person's own key sets it; an agent's, and the operator's, are refused.
//! - `makiba setup` asks it once, beside how much the person is asked, in the person's language,
//!   with one line per value; only a typed 1 or 2 sets it, and a project whose mode is set is not
//!   asked again. `makiba status` shows it, and shows it as unset until it is chosen.
//! - Under `limits` setup proposes no ruleset and no `required_checks`; changing the mode back to
//!   `adapt` restores both.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` read from a file.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use makiba::words::Words;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

const KEY: &str = "repository_mode";

struct Shop {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
    worker: String,
    gh: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Shop {
    /// The repository `acme/shop`, registered as project `shop`, whose main has neither history
    /// rule and requires `tests`: with the mode `adapt` setup proposes a ruleset and the checks.
    fn new(lang: &str) -> Shop {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("repository-mode-gh");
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
            &json!({"truncated": false, "tree": []}).to_string(),
        );
        write("repos_acme_shop_rules_branches_main", "[]\n");
        write(
            "repos_acme_shop_branches_main_protection_required_status_checks",
            r#"{"contexts": ["tests"]}"#,
        );
        let shop = Shop {
            _tmp: tmp,
            dir,
            door,
            person,
            operator,
            secretary,
            worker,
            gh,
            _ghdir: ghdir,
        };
        shop.set("conversation_language", lang, None);
        shop.set("allowed_repo_owners", "acme", None);
        shop.writer()
            .ensure_project("shop", None, Some("https://github.com/acme/shop"))
            .unwrap();
        // How much the person is asked is chosen, so that only the mode is asked here.
        shop.set("merge_approval_mode", "human", Some("shop"));
        shop
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.dir.join("state.db")).unwrap()
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        value: Option<&str>,
        by: &str,
    ) -> Result<Value, makiba::spec::DoorError> {
        let args = json!({"action": action, "key": key, "value": value, "project": "shop"});
        self.door.handle(Some(by), "config", args, None, false)
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set {key}: {r:?}");
    }

    /// The stored mode, null when never set.
    fn mode(&self) -> Value {
        self.config(KEY, "get", None, &self.person).unwrap()["value"].clone()
    }

    fn config_sets(&self) -> i64 {
        self.writer()
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'config_set'
                 AND json_extract(payload_json, '$.key') = ?1",
                [KEY],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// `makiba setup acme/shop`, the terminal being `typed`; what it printed.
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
}

fn question(lang: &str) -> String {
    let q = Words::new(lang).get("repomode.question");
    assert_ne!(q, "repomode.question", "no words in {lang}");
    q
}

/// The words that proposals of `adapt` print: the required checks and the ruleset.
fn proposes(out: &str) -> (bool, bool) {
    (
        out.contains("required_checks of shop"),
        out.contains("\"Restrict deletions\" and \"Block force pushes\", enforcement active"),
    )
}

#[test]
fn only_the_persons_key_sets_it() {
    let shop = Shop::new("en");
    assert_eq!(shop.mode(), Value::Null, "never inferred");
    let before = shop.config_sets();
    for (name, key) in [
        ("secretary", &shop.secretary),
        ("worker", &shop.worker),
        ("operator", &shop.operator),
    ] {
        let r = shop.config(KEY, "set", Some("limits"), key);
        assert!(r.is_err(), "{name} set it: {r:?}");
    }
    // The person: a value outside the two is refused as well.
    for value in ["", "yes", "Limits", "adapt,limits"] {
        let r = shop.config(KEY, "set", Some(value), &shop.person);
        assert_eq!(
            r.map_err(|e| e.kind).unwrap_err(),
            ErrorKind::Usage,
            "{value:?}"
        );
    }
    assert_eq!(shop.config_sets(), before, "nothing refused was written");
    assert_eq!(shop.mode(), Value::Null);
    shop.config(KEY, "set", Some("limits"), &shop.person)
        .unwrap();
    assert_eq!(shop.mode(), json!("limits"));
    shop.config(KEY, "set", Some("adapt"), &shop.person)
        .unwrap();
    assert_eq!(
        shop.mode(),
        json!("adapt"),
        "changed later, with the same verb"
    );
}

#[test]
fn setup_asks_once_while_unset_and_only_a_typed_number_sets_it() {
    for (lang, other) in [("en", "ja"), ("ja", "en")] {
        for (typed, want) in [("1", "adapt"), ("2", "limits")] {
            let shop = Shop::new(lang);
            let out = shop.setup(&format!("y\n{typed}\n"));
            assert_eq!(out.matches(&question(lang)).count(), 1, "{out}");
            assert!(!out.contains(&question(other)), "{out}");
            for (n, name) in ["adapt", "limits"].iter().enumerate() {
                let key = format!("repomode.{name}");
                let line = format!("{}. {}", n + 1, Words::new(lang).get(&key));
                assert!(!line.contains(&key), "no words for {key}");
                assert!(out.lines().any(|l| l == line), "missing {line:?} in {out}");
            }
            assert_eq!(shop.mode(), json!(want), "{out}");
            // Recorded: not asked again.
            let again = shop.setup("y\n1\n");
            assert!(!again.contains(&question(lang)), "{again}");
            assert_eq!(shop.mode(), json!(want), "{again}");
        }
    }
    // No other answer sets anything, and the next setup asks again.
    let shop = Shop::new("en");
    for typed in ["", "\n", "y\n", "0\n", "3\n", "limits\n", "1 2\n"] {
        let out = shop.setup(&format!("y\n{typed}"));
        assert_eq!(out.matches(&question("en")).count(), 1, "{typed:?}: {out}");
        assert_eq!(shop.mode(), Value::Null, "{typed:?}: {out}");
    }
    // Chosen with `config`: not asked.
    let shop = Shop::new("en");
    shop.set(KEY, "adapt", Some("shop"));
    assert!(!shop.setup("y\n2\n").contains(&question("en")));
    assert_eq!(shop.mode(), json!("adapt"));
}

#[test]
fn status_shows_it_and_shows_it_unset_until_it_is_chosen() {
    let shop = Shop::new("en");
    let status = |shop: &Shop| {
        let rows = makiba::daemon::settings::read(
            shop.writer().conn(),
            &["shop".to_string()],
            None,
            false,
        )
        .unwrap();
        rows.into_iter()
            .find(|s| s["key"] == KEY && s["project"] == "shop")
            .unwrap_or_else(|| panic!("no {KEY} row"))
    };
    let row = status(&shop);
    assert_eq!(row["value"], Value::Null, "{row}");
    assert_eq!(row["set"], json!(false), "{row}");
    shop.set(KEY, "limits", Some("shop"));
    let row = status(&shop);
    assert_eq!(row["value"], json!("limits"), "{row}");
    assert_eq!(row["set"], json!(true), "{row}");
}

#[test]
fn under_limits_setup_proposes_neither_a_ruleset_nor_required_checks() {
    let shop = Shop::new("en");
    // Adapt: everything as today.
    shop.set(KEY, "adapt", Some("shop"));
    let out = shop.setup("n\n");
    assert_eq!(proposes(&out), (true, true), "{out}");
    // Limits: nothing proposed, nothing to apply.
    shop.set(KEY, "limits", Some("shop"));
    let out = shop.setup("n\n");
    assert_eq!(proposes(&out), (false, false), "{out}");
    assert!(out.contains("Nothing to apply."), "{out}");
    // Changed back: taken at the next read.
    shop.set(KEY, "adapt", Some("shop"));
    let out = shop.setup("n\n");
    assert_eq!(proposes(&out), (true, true), "{out}");
}
