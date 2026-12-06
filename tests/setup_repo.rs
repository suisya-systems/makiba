//! Issue 1426: `makiba setup <OWNER/NAME>` reads a repository, proposes the owner, the project
//! and its network hosts with their reasons, asks what it cannot derive, and applies exactly what
//! it showed on one answer, refused when a setting changed since it was read.
//!
//! The door runs in this process with the person's key; `gh` is a stand-in script that answers
//! each `api` path from a fixture file and writes down every call.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PACKAGE_LOCK: &str = r#"{
  "name": "shop",
  "lockfileVersion": 3,
  "packages": {
    "": {"name": "shop"},
    "node_modules/a": {"resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz"},
    "node_modules/b": {"resolved": "https://registry.npmjs.org/b/-/b-2.0.0.tgz"},
    "node_modules/c": {"resolved": "git+ssh://git@example.org/x/c.git#abc"},
    "node_modules/d": {"resolved": "http://plain.example.com/d.tgz"}
  }
}"#;

const CARGO_LOCK: &str = "version = 4

[[package]]
name = \"one\"
version = \"1.0.0\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"

[[package]]
name = \"two\"
version = \"0.1.0\"
source = \"git+https://github.com/acme/two?rev=1#abcdef\"

[[package]]
name = \"three\"
version = \"0.2.0\"
source = \"git+https://git.example.net/acme/three#abcdef\"

[[package]]
name = \"four\"
version = \"0.3.0\"
source = \"registry+https://mirror.example.com/index\"
";

struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    calls: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("setup-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let calls = ghdir.path().join("calls");
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{calls}'\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\nif [ -f \"$f.403\" ]; then echo 'gh: Resource not accessible (HTTP 403)' >&2; exit 1; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            calls = calls.display(),
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            person,
            gh,
            answers,
            calls,
            _ghdir: ghdir,
        };
        org.answer(
            "repos/acme/shop",
            r#"{"full_name": "acme/shop", "default_branch": "main"}"#,
        );
        org.answer(
            "repos/acme/shop/git/trees/main?recursive=1",
            &json!({"truncated": false, "tree": [
                {"path": "package-lock.json", "type": "blob"},
                {"path": "Cargo.lock", "type": "blob"},
                {"path": "rust-toolchain.toml", "type": "blob"},
                {"path": "web", "type": "tree"},
                {"path": "web/yarn.lock", "type": "blob"},
                {"path": "node_modules/x/package-lock.json", "type": "blob"},
                {"path": ".github/workflows/ci.yml", "type": "blob"}
            ]})
            .to_string(),
        );
        org.answer(
            "repos/acme/shop/contents/package-lock.json?ref=main",
            PACKAGE_LOCK,
        );
        org.answer("repos/acme/shop/contents/Cargo.lock?ref=main", CARGO_LOCK);
        org
    }

    /// The stand-in's answer to the API path `path`.
    fn answer(&self, path: &str, body: &str) {
        let name: String = path
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.dir.join("state.db")).unwrap()
    }

    fn call(&self, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(&self.person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    }

    fn get(&self, key: &str, project: Option<&str>) -> Value {
        let mut args = json!({"action": "get", "key": key});
        if let Some(p) = project {
            args["project"] = p.into();
        }
        self.call("config", args).unwrap()["value"].clone()
    }

    fn count(&self, sql: &str) -> i64 {
        self.writer()
            .conn()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn config_sets(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'config_set'")
    }

    fn project_commands(&self) -> i64 {
        self.count("SELECT count(*) FROM commands WHERE verb = 'project'")
    }

    /// `makiba setup` with `input` as the terminal: its result and what it printed.
    fn setup(
        &self,
        repo: &str,
        slug: Option<&str>,
        input: &mut dyn std::io::BufRead,
    ) -> (Result<(), (ErrorKind, String)>, String) {
        let mut door = |verb: &str, args: Value| self.call(verb, args);
        let mut out = Vec::new();
        let r = setup::run(
            repo,
            slug,
            &self.gh.display().to_string(),
            &mut door,
            input,
            &mut out,
        );
        (r, String::from_utf8(out).unwrap())
    }
}

fn typed(s: &str) -> std::io::Cursor<Vec<u8>> {
    std::io::Cursor::new(s.as_bytes().to_vec())
}

/// A terminal that, when first read, has the door set `allowed_repo_owners` (another set made
/// between the read and the answer), then answers yes.
struct Meddle<'a> {
    org: &'a Org,
    done: bool,
}

impl Read for Meddle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        self.done = true;
        self.org
            .call(
                "config",
                json!({"action": "set", "key": "allowed_repo_owners", "value": "other,third"}),
            )
            .unwrap();
        buf[..2].copy_from_slice(b"y\n");
        Ok(2)
    }
}

/// A1: answered no, it shows every item with its reason, the hosts with their sources, the host
/// it may not list and the questions, and sets nothing.
#[test]
fn it_proposes_with_reasons_and_sets_nothing_on_no() {
    let org = Org::new();
    org.call(
        "config",
        json!({"action": "set", "key": "allowed_repo_owners", "value": "other"}),
    )
    .unwrap();
    let (sets, projects) = (org.config_sets(), org.project_commands());
    let (r, out) = org.setup("acme/shop", None, &mut typed("n\n"));
    assert_eq!(r, Ok(()), "{out}");
    for line in [
        "makiba setup acme/shop: read from GitHub at main; nothing changed yet.",
        "Proposed, applied together on yes:",
        "1. allowed_repo_owners: other,acme (acme added: the secretary may then register and fetch it again; this allows every repository of acme)",
        "2. project shop for acme/shop (the slug is the repository's name)",
        "3. network_hosts of shop: git.example.net,index.crates.io,registry.npmjs.org,static.crates.io,static.rust-lang.org",
        "   - registry.npmjs.org: resolved in package-lock.json (2 packages)",
        "   - index.crates.io: crates.io, named in Cargo.lock",
        "   - static.crates.io: crates.io, named in Cargo.lock",
        "   - git.example.net: a git source in Cargo.lock",
        "   - static.rust-lang.org: rustup downloads the toolchain rust-toolchain.toml pins",
        "Not proposed:",
        "Questions for you (not guessed):",
        "- web/yarn.lock: makiba does not read this lockfile; which hosts does its install reach?",
        "- Does the build or a test fetch anything else (web fonts, a CDN, an API)? makiba cannot tell from the files.",
        "Apply 1 to 3? [y/N] ",
        "Nothing applied.",
    ] {
        assert!(out.contains(line), "missing {line:?} in:\n{out}");
    }
    assert!(
        out.contains("- github.com: a git source in Cargo.lock; "),
        "github.com is not proposed:\n{out}"
    );
    assert!(
        !out.contains("node_modules/x"),
        "a lockfile under node_modules is not read:\n{out}"
    );
    assert_eq!(org.config_sets(), sets, "nothing set on no");
    assert_eq!(org.project_commands(), projects, "no project on no");
    assert_eq!(org.get("allowed_repo_owners", None), json!("other"));
}

/// A3: forms makiba does not read are questions naming what they are, and give no host.
#[test]
fn forms_it_does_not_read_are_questions_not_hosts() {
    let org = Org::new();
    let (r, out) = org.setup("acme/shop", None, &mut typed("n\n"));
    assert_eq!(r, Ok(()), "{out}");
    for q in [
        "- package-lock.json: package \"node_modules/c\" is resolved from \"git+ssh://git@example.org/x/c.git#abc\", a form makiba does not read; which host does it need?",
        "- package-lock.json: package \"node_modules/d\" is resolved from \"http://plain.example.com/d.tgz\", a form makiba does not read; which host does it need?",
        "- Cargo.lock: \"registry+https://mirror.example.com/index\" is a source makiba does not read; which hosts does it need?",
    ] {
        assert!(out.contains(q), "missing {q:?} in:\n{out}");
    }
    for host in ["example.org", "plain.example.com", "mirror.example.com"] {
        let proposed = out
            .lines()
            .find(|l| l.starts_with("3. network_hosts"))
            .unwrap();
        assert!(!proposed.contains(host), "{host} proposed: {proposed}");
    }

    // A lockfile of version 1 is not read at all.
    org.answer(
        "repos/acme/shop/contents/package-lock.json?ref=main",
        r#"{"lockfileVersion": 1, "dependencies": {"a": {"resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz"}}}"#,
    );
    let (_, out) = org.setup("acme/shop", None, &mut typed("n\n"));
    assert!(
        out.contains("- package-lock.json: makiba reads only lockfileVersion 2 or 3; which hosts does its install reach?"),
        "{out}"
    );
    assert!(!out.contains("registry.npmjs.org"), "{out}");
}

/// A2: yes applies exactly what was shown, and nothing else.
#[test]
fn yes_applies_exactly_what_was_shown() {
    let org = Org::new();
    org.call(
        "config",
        json!({"action": "set", "key": "allowed_repo_owners", "value": "other"}),
    )
    .unwrap();
    let sets = org.config_sets();
    let (r, out) = org.setup("acme/shop", None, &mut typed("yes\n"));
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Applied 3."), "{out}");
    assert_eq!(org.get("allowed_repo_owners", None), json!("other,acme"));
    assert_eq!(
        org.get("network_hosts", Some("shop")),
        json!(
            "git.example.net,index.crates.io,registry.npmjs.org,static.crates.io,static.rust-lang.org"
        )
    );
    assert_eq!(org.config_sets(), sets + 2, "two settings set");
    let (n, repo): (i64, String) = org
        .writer()
        .conn()
        .query_row(
            "SELECT count(*), max(json_extract(args_json, '$.repo')) FROM commands
             WHERE verb = 'project' AND status = 'accepted'
               AND json_extract(args_json, '$.slug') = 'shop'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((n, repo.as_str()), (1, "acme/shop"));
}

/// A4: no answer at all applies nothing.
#[test]
fn end_of_input_applies_nothing() {
    let org = Org::new();
    let (sets, projects) = (org.config_sets(), org.project_commands());
    let (r, out) = org.setup("acme/shop", None, &mut typed(""));
    assert_eq!(r, Ok(()), "{out}");
    assert!(out.contains("Nothing applied."), "{out}");
    assert_eq!(org.config_sets(), sets);
    assert_eq!(org.project_commands(), projects);
}

/// A5: a set made between the read and the answer is not replaced: the apply is refused and
/// stops there.
#[test]
fn a_setting_changed_since_the_read_is_not_replaced() {
    let org = Org::new();
    org.call(
        "config",
        json!({"action": "set", "key": "allowed_repo_owners", "value": "other"}),
    )
    .unwrap();
    let projects = org.project_commands();
    let mut input = BufReader::new(Meddle {
        org: &org,
        done: false,
    });
    let (r, out) = org.setup("acme/shop", None, &mut input);
    let Err((kind, _)) = r else {
        panic!("applied over a change:\n{out}");
    };
    assert_eq!(kind, ErrorKind::Conflict, "{out}");
    assert!(out.contains("Not applied 1: conflict: "), "{out}");
    assert!(out.contains("Run makiba setup again."), "{out}");
    assert_eq!(org.get("allowed_repo_owners", None), json!("other,third"));
    assert_eq!(
        org.project_commands(),
        projects,
        "no project after the refusal"
    );
    assert_eq!(org.get("network_hosts", Some("shop")), Value::Null);
}

/// A6: the door's `expect` on a set.
#[test]
fn a_set_with_expect_is_refused_when_the_stored_value_differs() {
    let org = Org::new();
    let set = |value: &str, expect: &str| {
        org.call(
            "config",
            json!({"action": "set", "key": "network_hosts", "project": "shop",
                   "value": value, "expect": expect}),
        )
    };
    set("a.example.com", "").unwrap();
    let before = org.config_sets();
    let refused = set("b.example.com", "").unwrap_err();
    assert_eq!(refused.0, ErrorKind::Conflict, "{refused:?}");
    assert_eq!(org.config_sets(), before, "nothing written");
    assert_eq!(
        org.get("network_hosts", Some("shop")),
        json!("a.example.com")
    );
    set("b.example.com", "a.example.com").unwrap();
    assert_eq!(
        org.get("network_hosts", Some("shop")),
        json!("b.example.com")
    );

    let refused = org
        .call(
            "config",
            json!({"action": "set", "key": "allowed_repo_owners", "value": "x", "expect": "y"}),
        )
        .unwrap_err();
    assert_eq!(refused.0, ErrorKind::Conflict, "{refused:?}");
    assert_eq!(org.get("allowed_repo_owners", None), Value::Null);
}

/// A7: a registered project keeps its slug and its hosts; only the new hosts are added, with the
/// stored value as `expect`.
#[test]
fn a_registered_project_keeps_its_slug_and_hosts() {
    let org = Org::new();
    org.writer()
        .ensure_project("store", None, Some("https://github.com/acme/shop"))
        .unwrap();
    org.call(
        "config",
        json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"}),
    )
    .unwrap();
    org.call(
        "config",
        json!({"action": "set", "key": "network_hosts", "project": "store",
               "value": "zz.example.com,registry.npmjs.org"}),
    )
    .unwrap();
    let projects = org.project_commands();
    let (r, out) = org.setup("acme/shop", None, &mut typed("y\n"));
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("1. network_hosts of store: zz.example.com,registry.npmjs.org,git.example.net,index.crates.io,static.crates.io,static.rust-lang.org"),
        "{out}"
    );
    assert!(
        out.contains("   - zz.example.com, registry.npmjs.org: already listed"),
        "{out}"
    );
    assert!(out.contains("Apply 1? [y/N] "), "{out}");
    assert!(!out.contains("allowed_repo_owners:"), "{out}");
    assert!(!out.contains("project store for"), "{out}");
    assert_eq!(org.project_commands(), projects);
    assert_eq!(
        org.get("network_hosts", Some("store")),
        json!(
            "zz.example.com,registry.npmjs.org,git.example.net,index.crates.io,static.crates.io,static.rust-lang.org"
        )
    );
}

/// A8: the operator is refused before anything is read.
#[test]
fn the_operator_is_refused_before_anything_runs() {
    let org = Org::new();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["setup", "acme/shop"])
        .env("MAKIBA_ACTOR", "operator")
        .env("MAKIBA_GH", &org.gh)
        .env("MAKIBA_DOOR", "none")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(ErrorKind::Denied.exit_code()),
        "{err}"
    );
    assert!(err.contains("the operator may not setup"), "{err}");
    assert!(!Path::new(&org.calls).exists(), "gh was called");
}
