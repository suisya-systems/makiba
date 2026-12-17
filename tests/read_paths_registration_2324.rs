//! Issue 2324: a project is registered with the tool groups its workers will need, stated by
//! name, so its first worker has them before any manifest shows them.
//!
//! - The `project` verb takes `groups`, names that are keys of the fixed `GROUPS` table; each
//!   group's own `~/` folders are stored in the project's `read_paths`, merged after what is
//!   there, without the `setup` review.
//! - An unknown name is refused and nothing is stored; so is a group one of whose folders crosses
//!   a line (`read_scope::crossing`), the whole call refused.
//! - The secretary (its tool) and the person may state it; a worker may not register.
//! - A `groups` call between a setup's read and its apply makes the apply refuse (the list
//!   changed since it was read), as any other change of `read_paths` does.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// One home per test process: `.cargo` and `.rustup` are plain folders, `.npm` is a link into
/// `.ssh`, so the node group crosses a line.
fn home() -> &'static PathBuf {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in [
            ".cargo/bin",
            ".cargo/registry",
            ".cargo/git",
            ".rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin",
            ".ssh",
        ] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::write(home.join(".rustup/settings.toml"), "x").unwrap();
        std::os::unix::fs::symlink(home.join(".ssh"), home.join(".npm")).unwrap();
        // SAFETY: set once, before any test of this process reads it: every test calls `home`
        // first.
        unsafe { std::env::set_var("HOME", &home) };
        home
    })
}

struct Org {
    door: Door,
    person: String,
    secretary: String,
    worker: String,
    _dir: tempfile::TempDir,
}

fn org() -> Org {
    home();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let worker = issue_key(&w, Role::Worker, "worker", None, None).unwrap();
    drop(w);
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let set = door.handle(
        Some(&person),
        "config",
        json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"}),
        None,
        false,
    );
    assert!(set.is_ok(), "{set:?}");
    Org {
        door,
        person,
        secretary,
        worker,
        _dir: dir,
    }
}

impl Org {
    fn project(&self, key: &str, slug: &str, groups: Value, tool: bool) -> Response {
        let mut args = json!({"slug": slug, "repo": format!("acme/{slug}")});
        if !groups.is_null() {
            args["groups"] = groups;
        }
        self.door.handle(Some(key), "project", args, None, tool)
    }

    fn reads(&self, slug: &str) -> Vec<String> {
        let v = self
            .door
            .handle(
                Some(&self.person),
                "config",
                json!({"action": "get", "key": "read_paths", "project": slug}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("config get read_paths of {slug}: {e:?}"));
        v["value"]
            .as_str()
            .unwrap_or_default()
            .split(',')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect()
    }
}

const RUST: &[&str] = &[
    "~/.rustup",
    "~/.cargo/bin",
    "~/.cargo/registry",
    "~/.cargo/git",
    "~/.cargo/config.toml",
    "~/.cargo/config",
    "~/.cache/sccache",
];

#[test]
fn a_stated_group_is_stored_as_its_fixed_folders_by_the_secretary_and_the_person() {
    let o = org();
    let r = o.project(&o.secretary, "kureha", json!(["rust"]), true);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.reads("kureha"), RUST);
    let r = o.project(&o.person, "other", json!(["rust"]), false);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.reads("other"), RUST);
}

#[test]
fn an_unknown_group_is_refused_and_nothing_is_stored() {
    let o = org();
    let r = o.project(&o.secretary, "kureha", json!(["rust", "cobol"]), true);
    assert!(r.is_err(), "{r:?}");
    assert!(o.reads("kureha").is_empty());
    let r = o.project(&o.secretary, "kureha", json!(["~/.ssh"]), true);
    assert!(r.is_err(), "{r:?}");
    assert!(o.reads("kureha").is_empty());
}

#[test]
fn a_group_already_stored_is_not_stored_twice() {
    let o = org();
    // A second call for the slug is refused while the first one's fetch is under way, so the
    // group is named twice in one call.
    let r = o.project(&o.secretary, "kureha", json!(["rust", "rust"]), true);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.reads("kureha"), RUST);
}

#[test]
fn a_group_that_crosses_a_line_refuses_the_whole_call() {
    let o = org();
    // `~/.npm` is a link into `~/.ssh`.
    let r = o.project(&o.secretary, "kureha", json!(["rust", "node"]), true);
    assert!(r.is_err(), "{r:?}");
    assert!(o.reads("kureha").is_empty(), "the rust group was kept");
}

#[test]
fn a_worker_may_not_register() {
    let o = org();
    let r = o.project(&o.worker, "kureha", json!(["rust"]), true);
    assert!(r.is_err(), "{r:?}");
    assert!(o.reads("kureha").is_empty());
}
