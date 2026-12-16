//! Issue 2217: the secretary records the other steps only the person's shell can do: the install
//! of a released version (`step` install, `version`) and `makiba setup <OWNER/NAME>` (`step`
//! setup, `repo`), each with its place in the order (`after`). makibad builds each command from
//! its checked parts, and withdraws the step once it sees it done: the installed binary reads the
//! version, or the project's setup was applied (`setup_applied`) after the step was recorded.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::shell_step;
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::sync::Arc;

const INSTALL: &str = "cargo install --locked --force --git https://github.com/suisya-systems/makiba --tag v0.6.0 --bin makiba --root ~/.local makiba";

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    secretary: String,
    installed: RefCell<Option<String>>,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, Some("sp1")).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            _tmp: tmp,
            w,
            door,
            secretary,
            installed: RefCell::new(Some("0.5.6".into())),
        }
    }

    fn step(&self, args: Value) -> Result<Value, ErrorKind> {
        let mut args = args;
        args["action"] = json!("shell_step");
        args["why"] = json!("Only your own shell can do this.");
        self.door
            .handle(Some(&self.secretary), "pending", args, None, true)
            .map_err(|e| e.kind)
    }

    fn id(&self, args: Value) -> i64 {
        self.step(args).unwrap()["id"].as_i64().unwrap()
    }

    fn status(&self, id: i64) -> String {
        self.w
            .conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn settle(&self) -> usize {
        shell_step::settle_with(&self.w, &|| self.installed.borrow().clone()).unwrap()
    }

    /// Let the clock pass, so that a later record is later than an earlier one.
    fn later(&self) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    fn applied(&self, repo: &str) {
        self.later();
        self.w
            .append_event(&NewEvent {
                kind: "setup_applied",
                actor: Some("person"),
                payload: Some(&json!({"repo": repo, "read": 1})),
                ..Default::default()
            })
            .unwrap();
        self.later();
    }
}

#[test]
fn an_install_and_two_setups_in_order_each_leave_the_screen_once_done() {
    let o = Org::new();
    let install = o
        .step(json!({"step": "install", "version": "0.6.0"}))
        .unwrap();
    assert_eq!(install["command"], INSTALL, "{install}");
    let install = install["id"].as_i64().unwrap();
    let one = o
        .step(json!({"step": "setup", "repo": "Acme/Shop", "after": install}))
        .unwrap();
    assert_eq!(one["command"], "makiba setup Acme/Shop", "{one}");
    let one = one["id"].as_i64().unwrap();
    let two = o.id(json!({"step": "setup", "repo": "acme/api", "after": one}));
    for id in [install, one, two] {
        assert_eq!(o.status(id), "escalated");
    }

    // The same step again is the entry already open.
    let again = o
        .step(json!({"step": "install", "version": "0.6.0"}))
        .unwrap();
    assert_eq!(again["id"], json!(install));

    // The installed binary still reads the old version; a setup applied now waits for the install.
    assert_eq!(o.settle(), 0);
    o.applied("Acme/Shop");
    assert_eq!(
        o.settle(),
        0,
        "a setup does not leave before the step it follows"
    );

    *o.installed.borrow_mut() = Some("0.6.0".into());
    assert_eq!(o.settle(), 1);
    assert_eq!(o.status(install), "withdrawn");
    assert_eq!(
        o.status(one),
        "escalated",
        "applied before the install step was done"
    );

    // Another repository, or a setup applied before the step was recorded, is no evidence.
    o.applied("acme/other");
    assert_eq!(o.settle(), 0);
    o.applied("ACME/shop");
    assert_eq!(o.settle(), 1);
    assert_eq!(o.status(one), "withdrawn");
    assert_eq!(o.status(two), "escalated");

    o.applied("acme/api");
    assert_eq!(o.settle(), 1);
    assert_eq!(o.status(two), "withdrawn");
    assert_eq!(o.settle(), 0);
}

#[test]
fn a_binary_that_reads_no_version_leaves_the_install_open_and_a_newer_one_closes_it() {
    let o = Org::new();
    let id = o.id(json!({"step": "install", "version": "0.6.0"}));
    *o.installed.borrow_mut() = None;
    assert_eq!(o.settle(), 0);
    *o.installed.borrow_mut() = Some("0.7.1".into());
    assert_eq!(o.settle(), 1);
    assert_eq!(o.status(id), "withdrawn");
}

#[test]
fn a_restart_may_follow_an_install() {
    let o = Org::new();
    let install = o.id(json!({"step": "install", "version": "0.6.0"}));
    let restart = o.step(json!({"step": "restart", "how": "restart", "after": install}));
    assert!(restart.is_ok(), "{restart:?}");
}

#[test]
fn only_a_released_version_and_a_plain_repository_make_a_command() {
    assert_eq!(shell_step::install_line("0.6.0").as_deref(), Some(INSTALL));
    for bad in [
        "",
        "0.6",
        "v0.6.0",
        "0.6.0 --root /",
        "0.6.0;ls",
        "1.2.3.4",
        "-1.0.0",
    ] {
        assert_eq!(shell_step::install_line(bad), None, "{bad:?}");
    }
    assert_eq!(
        shell_step::setup_line("a-b/c_d.e").as_deref(),
        Some("makiba setup a-b/c_d.e")
    );
    for bad in [
        "", "ab", "a/", "/b", "a/b/c", "-a/b", "a/-b", "a/.b", "a b/c", "a/b;ls", "a/$b",
    ] {
        assert_eq!(shell_step::setup_line(bad), None, "{bad:?}");
    }
    let o = Org::new();
    assert_eq!(
        o.step(json!({"step": "install", "version": "0.6.0; ls"}))
            .err(),
        Some(ErrorKind::Usage)
    );
    assert_eq!(
        o.step(json!({"step": "setup", "repo": "a/b;ls"})).err(),
        Some(ErrorKind::Usage)
    );
    assert_eq!(
        o.step(json!({"step": "setup", "repo": "a/b", "after": 999}))
            .err(),
        Some(ErrorKind::Usage)
    );
}
