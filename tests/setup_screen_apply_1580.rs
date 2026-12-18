//! Issue 1580: `makiba setup <repo>` keeps its proposal under a read number, `makiba screen
//! model` lists it, `makiba screen confirm` gives its line, and `makiba setup <repo> --slug <s>
//! --read <n> --yes` applies exactly that read, all of it or none of it, as the person alone.
//!
//! The door runs in this process; `gh` is a stand-in script that answers each `api` path from a
//! fixture file. The real binary reads the screen and applies, as herdr-core's exec runs it
//! (`HC_SCOPE` set, standard input closed), against the door served on the test transport.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const PACKAGE_LOCK: &str = r#"{
  "lockfileVersion": 3,
  "packages": {
    "node_modules/a": {"resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz"},
    "node_modules/b": {"resolved": "https://registry.npmjs.org/b/-/b-2.0.0.tgz"}
  }
}"#;

const HOSTS: &str = "registry.npmjs.org,static.rust-lang.org";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    door: Arc<Door>,
    person: String,
    secretary: String,
    gh: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Org {
    fn new() -> Org {
        makiba::transport::allow_test_endpoints();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        std::fs::write(root.join("person.key"), &person).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "fake".into()));
        serve(&root.join("door.sock"), door.clone());

        let ghdir = common::exe::private_folder("setup-screen-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        common::exe::write(
            &gh,
            format!(
                "#!/bin/sh\nfor a; do last=$a; done\nf='{}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
                answers.display()
            ),
        );
        let answer = |path: &str, body: &str| {
            let name: String = path
                .chars()
                .map(|c| if "/?=&%".contains(c) { '_' } else { c })
                .collect();
            std::fs::write(answers.join(name), body).unwrap();
        };
        answer("repos/acme/shop", r#"{"default_branch": "main"}"#);
        answer(
            "repos/acme/shop/git/trees/main?recursive=1",
            &json!({"truncated": false, "tree": [
                {"path": "package-lock.json", "type": "blob"},
                {"path": "rust-toolchain.toml", "type": "blob"},
                {"path": "web/yarn.lock", "type": "blob"}
            ]})
            .to_string(),
        );
        answer(
            "repos/acme/shop/contents/package-lock.json?ref=main",
            PACKAGE_LOCK,
        );
        Org {
            _tmp: tmp,
            root,
            door,
            person,
            secretary,
            gh,
            _ghdir: ghdir,
        }
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(key), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    }

    /// `makiba setup acme/shop`, answered no: the proposal is read and kept.
    fn propose(&self) {
        let mut door = |verb: &str, args: Value| self.call(&self.person, verb, args);
        let mut input = std::io::Cursor::new(b"n\n".to_vec());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run("acme/shop", None, &gh, &mut door, &mut input, &mut out);
        assert_eq!(r, Ok(()), "{}", String::from_utf8_lossy(&out));
    }

    /// The binary as herdr-core's exec runs it for the person.
    fn makiba(&self, actor: &str, args: &[&str]) -> Output {
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("approval.key"))
            .env("MAKIBA_OPERATOR_KEY", self.root.join("operator.key"))
            .env("MAKIBA_DOOR", self.root.join("door.sock"))
            .env("MAKIBA_TEST_TRANSPORT", "tcp")
            .env("MAKIBA_ACTOR", actor)
            .env("MAKIBA_GH", self.root.join("no-gh"))
            .env("HC_SCOPE", "exec")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn model(&self, lang: &str) -> Value {
        let out = self.makiba("person", &["screen", "model", "--lang", lang]);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["model"].clone()
    }

    /// The one entry of `model.setups`.
    fn entry(&self) -> Value {
        let m = self.model("en");
        let list = m["setups"].as_array().cloned().unwrap_or_default();
        assert_eq!(list.len(), 1, "model.setups: {}", m["setups"]);
        list[0].clone()
    }

    /// `screen confirm` of `control`, with no `--typed`: the line.
    fn confirm(&self, control: &Value) -> Value {
        let out = self.makiba(
            "person",
            &["screen", "confirm", "--control", &control.to_string()],
        );
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["line"].clone()
    }

    fn apply(&self, read: i64) -> Output {
        let read = read.to_string();
        self.makiba(
            "person",
            &[
                "setup",
                "acme/shop",
                "--slug",
                "shop",
                "--read",
                &read,
                "--yes",
            ],
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(self.root.join("state/state.db")).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Settings set, projects asked for, messages sent and proposals applied so far.
    fn applied(&self) -> [i64; 4] {
        [
            self.count("SELECT count(*) FROM events WHERE kind = 'config_set'"),
            self.count("SELECT count(*) FROM commands WHERE verb = 'project'"),
            self.count("SELECT count(*) FROM messages"),
            self.count("SELECT count(*) FROM events WHERE kind = 'setup_applied'"),
        ]
    }

    fn setting(&self, key: &str, project: Option<&str>) -> Value {
        let mut args = json!({"action": "get", "key": key});
        if let Some(p) = project {
            args["project"] = p.into();
        }
        self.call(&self.person, "config", args).unwrap()["value"].clone()
    }

    fn set_owners(&self, value: &str) {
        self.call(
            &self.person,
            "config",
            json!({"action": "set", "key": "allowed_repo_owners", "value": value}),
        )
        .unwrap();
    }
}

/// The door served on a test endpoint at `path`: one JSON line in, one out.
fn serve(path: &std::path::Path, door: Arc<Door>) {
    let listener = makiba::transport::listen(path).unwrap();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                return;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            let answer = match door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ) {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => json!({"ok": false, "error": {"kind": e.kind.as_str(),
                                 "message": e.message, "hint": e.hint}}),
            };
            let mut s = s;
            let _ = writeln!(s, "{answer}");
        })
    });
}

fn first_error_line(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn the_screen_lists_the_kept_proposal_with_its_reasons_in_its_language() {
    let org = Org::new();
    assert!(org.model("en").get("setups").is_none(), "none kept yet");
    org.propose();

    let e = org.entry();
    let read = e["read"].as_i64().expect("a read number");
    // Issue 2328: then each requirement of the repository, as `makiba setup` says it (the repository
    // here has none of them, and its repository_mode is not chosen).
    let w = makiba::words::Words::new("en");
    let mut notes = vec![
        "Registers acme/shop as project shop and copies it to this machine".to_string(),
        "makiba could not read which addresses web/yarn.lock needs".to_string(),
        "A build or test may fetch more than makiba can see".to_string(),
    ];
    for (id, state) in [
        ("history_rules", "unknown"),
        ("required_checks", "unknown"),
        ("merge_queue", "unknown"),
        ("ci_on_pull_requests", "missing"),
        ("ci_fails_at_test_commit", "missing"),
        ("acceptance_check", "missing"),
        ("acceptance_approvers", "missing"),
        ("trust_list", "missing"),
        ("check_paths", "missing"),
        ("serial_folders", "missing"),
        ("github_changes", "unknown"),
        ("github_reads", "missing"),
    ] {
        let of = |m: &str| w.get(&format!("setup.req.{id}.{m}"));
        let loss = if of("adapt") == of("limits") {
            of("adapt")
        } else {
            w.fill(
                "setup.req.both",
                &[("adapt", of("adapt")), ("limits", of("limits"))],
            )
        };
        notes.push(w.fill(
            "setup.req.line.loss",
            &[
                ("name", of("name")),
                ("state", w.get(&format!("setup.req.state.{state}"))),
                ("loss", loss),
            ],
        ));
    }
    assert_eq!(
        e,
        json!({
            "row": {"title": "acme/shop", "detail": "shop", "state": "needs_you",
                    "state_words": "needs you", "age_words": null, "bar": null},
            "repo": "acme/shop",
            "slug": "shop",
            "read": read,
            "owner": {"name": "acme",
                      "reason": "The secretary may then register and fetch every repository of acme"},
            "hosts": [
                {"host": "registry.npmjs.org",
                 "reason": "package-lock.json downloads packages from it (2)"},
                {"host": "static.rust-lang.org",
                 "reason": "rust-toolchain.toml pins a Rust toolchain downloaded from here"}
            ],
            "notes": notes,
            "approve": {"key": "setup.approve", "words": "Approve this repository", "line": null,
                        "confirm": {"act": "setup", "id": "shop", "read_id": read}}
        })
    );

    let ja = org.model("ja")["setups"][0].clone();
    for text in [
        &ja["owner"]["reason"],
        &ja["hosts"][0]["reason"],
        &ja["hosts"][1]["reason"],
        &ja["notes"][0],
        &ja["notes"][1],
        &ja["notes"][2],
        &ja["approve"]["words"],
    ] {
        let text = text.as_str().unwrap_or_default();
        assert!(!text.is_ascii(), "not in Japanese: {text:?}");
        assert!(!text.contains('{'), "not filled: {text:?}");
    }
}

#[test]
fn a_newer_setup_replaces_the_read_and_only_the_current_one_is_confirmed_and_applied() {
    let org = Org::new();
    org.propose();
    let old = org.entry();
    org.propose();
    let new = org.entry();
    let (old_read, new_read) = (old["read"].as_i64().unwrap(), new["read"].as_i64().unwrap());
    assert!(new_read > old_read, "{old_read} then {new_read}");

    assert_eq!(org.confirm(&old["approve"]), Value::Null);
    assert_eq!(
        org.confirm(&new["approve"]),
        json!(format!(
            "makiba setup acme/shop --slug shop --read {new_read}"
        ))
    );
    let mut other = new["approve"].clone();
    other["confirm"]["id"] = "other".into();
    assert_eq!(org.confirm(&other), Value::Null, "another slug");

    let before = org.applied();
    let out = org.apply(old_read);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Stale.exit_code()),
        "{out:?}"
    );
    assert!(first_error_line(&out).contains("is not current"), "{out:?}");
    assert_eq!(org.applied(), before, "nothing applied");

    let out = org.apply(new_read);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(org.setting("allowed_repo_owners", None), json!("acme"));
    assert_eq!(org.setting("network_hosts", Some("shop")), json!(HOSTS));
    assert_eq!(
        org.count(
            "SELECT count(*) FROM commands WHERE verb = 'project' AND status = 'accepted'
               AND json_extract(args_json, '$.slug') = 'shop'
               AND json_extract(args_json, '$.repo') = 'acme/shop'"
        ),
        1
    );
    assert!(org.model("en").get("setups").is_none(), "applied: removed");
    assert_eq!(org.confirm(&new["approve"]), Value::Null);

    let before = org.applied();
    let out = org.apply(new_read);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Stale.exit_code()),
        "{out:?}"
    );
    assert_eq!(org.applied(), before, "a second apply sets nothing");
}

#[test]
fn a_setting_changed_since_the_read_takes_the_approval_away() {
    let org = Org::new();
    org.propose();
    let e = org.entry();
    let read = e["read"].as_i64().unwrap();
    org.set_owners("third");

    let now = org.entry();
    assert_eq!(now["approve"], Value::Null, "{now}");
    assert!(
        now["notes"].as_array().unwrap().contains(&json!(
            "Settings changed since this was read: prepare again"
        )),
        "{now}"
    );
    assert_eq!(org.confirm(&e["approve"]), Value::Null);

    let before = org.applied();
    let out = org.apply(read);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Conflict.exit_code()),
        "{out:?}"
    );
    assert!(first_error_line(&out).contains("changed"), "{out:?}");
    assert_eq!(org.applied(), before);
    assert_eq!(org.setting("allowed_repo_owners", None), json!("third"));
}

/// The refusal comes at the last write, after the owner, the project and the hosts were written.
#[test]
fn a_failure_after_the_writes_leaves_nothing_applied() {
    let org = Org::new();
    org.propose();
    let read = org.entry()["read"].as_i64().unwrap();
    org.conn()
        .execute_batch(
            "CREATE TRIGGER refuse_setup_applied BEFORE INSERT ON events
             WHEN NEW.kind = 'setup_applied' BEGIN SELECT RAISE(ABORT, 'refused here'); END;",
        )
        .unwrap();
    let before = org.applied();
    let out = org.apply(read);
    assert!(!out.status.success(), "{out:?}");
    assert!(first_error_line(&out).contains("refused here"), "{out:?}");
    assert_eq!(org.applied(), before, "all of it is rolled back");
    assert_eq!(org.setting("allowed_repo_owners", None), Value::Null);
    assert_eq!(org.entry()["read"].as_i64(), Some(read), "still listed");
}

#[test]
fn only_the_person_may_prepare_or_apply() {
    let org = Org::new();
    org.propose();
    let read = org.entry()["read"].as_i64().unwrap();
    let before = org.applied();
    for args in [
        json!({"action": "apply", "repo": "acme/shop", "read": read, "slug": "shop"}),
        json!({"action": "propose", "repo": "acme/shop", "slug": "shop"}),
    ] {
        let (kind, e) = org.call(&org.secretary, "setup", args).unwrap_err();
        assert_eq!(kind, ErrorKind::Denied, "{e}");
    }
    std::fs::write(org.root.join("operator.key"), "not-a-key").unwrap();
    let out = org.makiba(
        "operator",
        &[
            "setup",
            "acme/shop",
            "--slug",
            "shop",
            "--read",
            &read.to_string(),
            "--yes",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{out:?}"
    );
    assert_eq!(org.applied(), before);
    assert_eq!(org.entry()["read"].as_i64(), Some(read), "not replaced");
}
