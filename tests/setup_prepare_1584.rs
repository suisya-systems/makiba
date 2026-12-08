//! Issue 1584: the secretary asks `makibad` to prepare a repository (`project` with `prepare`),
//! `makibad` reads GitHub, and the screen's card appears with no shell used. Preparing sets and
//! registers nothing, only the person applies, and the card says who asked and, where it applies,
//! how a change is checked there.
//!
//! The door runs in this process while `makibad` does not run; `makibad` then runs on the stub
//! base with a stand-in `gh` until no preparation is left, and is stopped. The wait is on the
//! command rows `makibad` finishes; the time cap is only a hang watchdog.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use makiba::words::Words;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const ASKED_EN: &str = "makiba read this because the secretary asked";
const ASKED_JA: &str = "\u{7a93}\u{53e3}\u{306e}\u{4f9d}\u{983c}\u{3067} makiba \u{304c}\u{8aad}\u{307f}\u{53d6}\u{3063}\u{305f}\u{5185}\u{5bb9}\u{3067}\u{3059}";
const PACKAGE_LOCK: &str = r#"{
  "lockfileVersion": 3,
  "packages": {
    "node_modules/a": {"resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz"}
  }
}"#;
const PUBLISHES: &str = "name: deploy\non:\n  push:\n    branches: [main]\n  workflow_dispatch:\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    gh: PathBuf,
    answers: PathBuf,
    _ghdir: tempfile::TempDir,
}

/// The door of one stretch without `makibad`, with keys of that moment (a start of `makibad`
/// replaces the person key).
struct Keys {
    door: Door,
    person: String,
    secretary: String,
    worker: String,
}

impl Keys {
    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(key), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    }

    /// The secretary's `project` with `prepare`.
    fn prepare(&self, repo: &str) -> Result<Value, (ErrorKind, String)> {
        self.call(
            &self.secretary,
            "project",
            json!({"prepare": true, "repo": repo}),
        )
    }
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "home", "goals"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let ghdir = common::exe::private_folder("prepare-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        common::exe::write(
            &gh,
            format!(
                "#!/bin/sh\nfor a; do last=$a; done\nf='{}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f.err\" ]; then cat \"$f.err\" >&2; exit 1; fi\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
                answers.display()
            ),
        );
        Org {
            _tmp: tmp,
            root,
            gh,
            answers,
            _ghdir: ghdir,
        }
    }

    fn answer(&self, path: &str, body: &str) {
        let name: String = path
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    /// A repository on `main` with the file list `tree`, no ruleset and no branch protection.
    fn repo(&self, repo: &str, tree: Value) {
        self.answer(&format!("repos/{repo}"), r#"{"default_branch": "main"}"#);
        self.answer(
            &format!("repos/{repo}/git/trees/main?recursive=1"),
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        self.answer(&format!("repos/{repo}/rules/branches/main"), "[]\n");
        self.answer(
            &format!("repos/{repo}/branches/main/protection/required_status_checks.err"),
            "gh: Branch not protected (HTTP 404)\n",
        );
    }

    fn keys(&self) -> Keys {
        let w = StateWriter::open(&self.root.join("state/state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        Keys {
            door: Door::new(w, Arc::new(Stub::new()), "claude_code".into()),
            person,
            secretary,
            worker,
        }
    }

    /// Run `makibad` until no preparation is left to carry out, then stop it.
    fn carry_out(&self) {
        let root = &self.root;
        let log = root.join("makibad.stderr");
        let mut c = makibad::daemon(root);
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_SHARE_DIR", root.join("share"))
            .env("MAKIBA_PERSON_KEY", root.join("elsewhere/person.key"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_GOALS_DIR", root.join("goals"))
            .env("MAKIBA_GH", &self.gh)
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_BASE", "stub");
        for v in [
            "MAKIBA_FAKE_AGENT",
            "MAKIBA_LAUNCH_AGENT",
            "MAKIBA_SECRETARY",
            "MAKIBA_SECRETARY_REMOTE_CONTROL",
        ] {
            c.env_remove(v);
        }
        let mut daemon = c
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let db = Connection::open_with_flags(
            root.join("state/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(120);
        let left = loop {
            let left: i64 = db
                .query_row(
                    "SELECT count(*) FROM commands WHERE verb = 'setup' AND status = 'accepted'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(-1);
            let ended = daemon.try_wait().unwrap().is_some();
            if left == 0 || ended || Instant::now() >= until {
                break left;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let _ = daemon.kill();
        let _ = daemon.wait();
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(left, 0, "the preparations did not finish: {said}");
    }

    /// `makiba screen model`'s `setups`.
    fn cards(&self, lang: &str) -> Vec<Value> {
        let out = Command::new(MAKIBA)
            .args(["screen", "model", "--lang", lang])
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["model"]["setups"].as_array().cloned().unwrap_or_default()
    }

    fn count(&self, sql: &str) -> i64 {
        count(&self.root, sql)
    }

    /// Settings set, projects registered or asked to be fetched, and proposals applied.
    fn changed(&self) -> [i64; 4] {
        [
            self.count("SELECT count(*) FROM events WHERE kind = 'config_set'"),
            self.count("SELECT count(*) FROM projects"),
            self.count(
                "SELECT count(*) FROM commands WHERE verb = 'project' AND status = 'accepted'",
            ),
            self.count("SELECT count(*) FROM events WHERE kind = 'setup_applied'"),
        ]
    }

    /// The notices to the secretary that name `repo`.
    fn notices(&self, repo: &str) -> Vec<String> {
        let db = Connection::open(self.root.join("state/state.db")).unwrap();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE recipient = 'secretary' AND instr(body, ?1) > 0
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([repo], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn count(root: &Path, sql: &str) -> i64 {
    Connection::open(root.join("state/state.db"))
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn card<'a>(cards: &'a [Value], repo: &str) -> &'a Value {
    cards
        .iter()
        .find(|c| c["repo"] == repo)
        .unwrap_or_else(|| panic!("no card of {repo}: {cards:?}"))
}

#[test]
fn the_secretarys_preparation_puts_a_card_up_that_only_the_person_applies() {
    let org = Org::new();
    org.repo(
        "acme/shop",
        json!([{"path": "package-lock.json", "type": "blob"}]),
    );
    org.answer(
        "repos/acme/shop/contents/package-lock.json?ref=main",
        PACKAGE_LOCK,
    );
    org.repo(
        "acme/site",
        json!([{"path": ".github/workflows/deploy.yml", "type": "blob",
                "mode": "100644", "sha": "d1"}]),
    );
    org.answer("repos/acme/site/git/blobs/d1", PUBLISHES);
    org.repo("trusted/tool", json!([]));

    let k = org.keys();
    k.call(
        &k.person,
        "config",
        json!({"action": "set", "key": "allowed_repo_owners", "value": "trusted"}),
    )
    .unwrap();
    let before = org.changed();

    for repo in ["acme/shop", "acme/site", "trusted/tool", "acme/gone"] {
        let r = k.prepare(repo);
        assert!(r.is_ok(), "prepare {repo}: {r:?}");
    }
    let (kind, e) = k.prepare("Acme/Shop").unwrap_err();
    assert_eq!(kind, ErrorKind::Conflict, "one at a time: {e}");
    for key in [&k.worker, &k.person] {
        let args = json!({"prepare": true, "repo": "acme/other"});
        let (kind, e) = k.call(key, "project", args).unwrap_err();
        assert_eq!(kind, ErrorKind::Denied, "{e}");
    }
    for args in [
        json!({"prepare": "true", "slug": "other", "repo": "trusted/other"}),
        json!({"prepare": true, "repo": "acme/other", "hosts": "example.com"}),
        json!({"prepare": true, "repo": "acme/other", "slug": "a b"}),
    ] {
        let (kind, e) = k.call(&k.secretary, "project", args.clone()).unwrap_err();
        assert_eq!(kind, ErrorKind::Usage, "{args}: {e}");
    }
    assert_eq!(org.changed(), before, "asking changes nothing");
    drop(k);

    org.carry_out();
    assert_eq!(org.changed(), before, "preparing changes nothing");
    assert_eq!(
        org.count("SELECT count(*) FROM commands WHERE verb = 'setup' AND status = 'failed'"),
        1,
        "acme/gone"
    );

    let en = org.cards("en");
    assert_eq!(en.len(), 3, "{en:?}");
    let ja = org.cards("ja");
    for (repo, word) in [
        ("acme/shop", "setup.no_ci"),
        ("acme/site", "setup.publish_only"),
        ("trusted/tool", "setup.no_ci"),
    ] {
        for (cards, lang, asked) in [(&en, "en", ASKED_EN), (&ja, "ja", ASKED_JA)] {
            let c = card(cards, repo);
            assert_eq!(c["notes"][0], asked, "{repo} {lang}: {c}");
            assert_eq!(
                c["notes"][1],
                Words::new(lang).get(word),
                "{repo} {lang}: {c}"
            );
            assert!(!c["approve"].is_null(), "{repo}: {c}");
        }
        assert_eq!(
            org.notices(repo).len(),
            1,
            "{repo}: {:?}",
            org.notices(repo)
        );
    }
    assert_eq!(org.notices("acme/gone").len(), 1);
    let shop = card(&en, "acme/shop");
    assert_eq!(shop["owner"]["name"], "acme", "{shop}");
    assert_eq!(shop["hosts"][0]["host"], "registry.npmjs.org", "{shop}");
    assert!(card(&en, "trusted/tool")["owner"].is_null(), "{en:?}");

    let read = shop["read"].as_i64().expect("a read number");
    let notice = &org.notices("acme/shop")[0];
    assert!(notice.contains(&format!("--read {read}")), "{notice}");

    let k = org.keys();
    let apply = json!({"action": "apply", "repo": "acme/shop", "read": read, "slug": "shop"});
    let (kind, e) = k.call(&k.secretary, "setup", apply.clone()).unwrap_err();
    assert_eq!(kind, ErrorKind::Denied, "{e}");
    assert_eq!(org.changed(), before);

    // The shell's `--read` says the same sentence before it asks.
    let site = card(&en, "acme/site");
    let mut door = |verb: &str, args: Value| k.call(&k.person, verb, args);
    let mut out = Vec::new();
    setup::apply_read(
        "acme/site",
        "site",
        site["read"].as_i64().unwrap(),
        false,
        &mut door,
        &mut "n\n".as_bytes(),
        &mut out,
    )
    .unwrap();
    let out = String::from_utf8(out).unwrap();
    let said = out.find(&Words::new("en").get("setup.publish_only"));
    assert!(said.is_some() && said < out.find("Apply 1"), "{out}");
    assert_eq!(org.changed(), before, "answered no");

    k.call(&k.person, "setup", apply).unwrap();
    let owners = k
        .call(
            &k.person,
            "config",
            json!({"action": "get", "key": "allowed_repo_owners"}),
        )
        .unwrap();
    assert_eq!(owners["value"], "trusted,acme");
    let hosts = k
        .call(
            &k.person,
            "config",
            json!({"action": "get", "key": "network_hosts", "project": "shop"}),
        )
        .unwrap();
    assert_eq!(hosts["value"], "registry.npmjs.org");
    assert_eq!(
        org.count(
            "SELECT count(*) FROM commands WHERE verb = 'project' AND status = 'accepted'
               AND json_extract(args_json, '$.repo') = 'acme/shop'
               AND json_extract(args_json, '$.ci_reported') = 1"
        ),
        1
    );
}
