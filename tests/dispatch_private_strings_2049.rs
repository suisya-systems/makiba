//! Issue 2049: the door's `dispatch` refuses a brief holding a string makibad knows to be private
//! to the person's machine (the list of Issue 2010, `hooks::private_strings`), names its kind and
//! never its value, and records nothing.
//!
//! No daemon and no git: document dispatches through the door in this process on the stand-in
//! base. `HOME` and git's global config of this process are stand-ins, so no real value of the
//! machine is derived, apart from its host name, which no brief here holds.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::hooks::private_strings;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// The values in the list a case writes to the hooks folder, as makibad's start would.
const LISTED_HOME: &str = "/home/listed-standin";
const LISTED_EMAIL: &str = "listed@example.com";

/// The values of this process's own stand-in machine, which the door derives without a list.
const ENV_HOME: &str = "/home/derived-standin";
const ENV_EMAIL: &str = "derived@example.com";

/// The stand-in global git config of this process, set before any case dispatches.
fn init() -> &'static Path {
    static ROOT: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    let (_, config) = ROOT.get_or_init(|| {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("gitconfig");
        std::fs::write(&config, format!("[user]\n\temail = {ENV_EMAIL}\n")).unwrap();
        // SAFETY: every case calls this first, and no case has started a thread of its own.
        unsafe {
            std::env::set_var("HOME", ENV_HOME);
            std::env::set_var("GIT_CONFIG_GLOBAL", &config);
            std::env::set_var("MAKIBA_WORKERS_DIR", tmp.path().join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", tmp.path().join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", tmp.path().join("repos"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", tmp.path().join("knowledge"));
        }
        (tmp, config)
    });
    config
}

/// One organization: its state folder, its door and the secretary's key.
struct Org {
    tmp: tempfile::TempDir,
    door: Door,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            tmp,
            door,
            secretary,
        }
    }

    /// An organization whose hooks folder holds the list of the listed stand-ins.
    fn listed() -> Org {
        let org = Org::new();
        let list = private_strings::derive(
            Some(Path::new(LISTED_HOME)),
            None,
            Some(LISTED_EMAIL.to_string()),
            None,
        );
        private_strings::write(&org.tmp.path().join("git-hooks"), &list).unwrap();
        org
    }

    fn dispatch(&self, task: &str, brief: &str) -> Response {
        let args = json!({"kind": "document", "task_id": task, "title": "a note", "brief": brief});
        self.door
            .handle(Some(&self.secretary), "dispatch", args, Some(task), true)
    }

    /// The rows of `runs`, `run_launch`, `commands` and `events`.
    fn rows(&self) -> [i64; 4] {
        let c = Connection::open_with_flags(
            self.tmp.path().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        ["runs", "run_launch", "commands", "events"].map(|table| {
            c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        })
    }

    /// `brief` is refused naming `kind`, never `value`, and nothing is recorded.
    fn assert_refused(&self, brief: &str, kind: &str, value: &str) {
        let before = self.rows();
        let e = self
            .dispatch("t1", brief)
            .expect_err("a brief holding a known private string was dispatched");
        assert!(e.message.contains(kind), "{e:?}");
        let shown = format!("{} {}", e.message, e.hint);
        assert!(!shown.contains(value), "the refusal shows the value: {e:?}");
        assert_eq!(self.rows(), before, "the refusal recorded something");
    }
}

/// A caller refused for who it is is refused and recorded as before, but not with the brief.
#[test]
fn a_refused_callers_record_does_not_hold_the_brief() {
    let org = Org::listed();
    let args = json!({"kind": "document", "task_id": "t4", "title": "a note",
                      "brief": format!("Read {LISTED_HOME}/notes.")});
    let e = org
        .door
        .handle(Some("no-such-key"), "dispatch", args, None, true)
        .expect_err("dispatched without a key");
    assert!(!e.message.contains(LISTED_HOME), "{e:?}");
    let c = Connection::open_with_flags(
        org.tmp.path().join("state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let (recorded, holding): (i64, i64) = c
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(instr(args_json, ?1) > 0), 0) FROM commands",
            [LISTED_HOME],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (recorded, holding),
        (1, 0),
        "the denial's record holds the brief"
    );
}

#[test]
fn a_brief_holding_the_home_path_is_refused_and_nothing_is_recorded() {
    let org = Org::listed();
    org.assert_refused(
        &format!("Read the notes.\nThey are in {LISTED_HOME}/notes."),
        "the home folder path",
        LISTED_HOME,
    );
}

#[test]
fn a_brief_holding_the_email_is_refused_and_nothing_is_recorded() {
    let org = Org::listed();
    org.assert_refused(
        &format!("Write to {LISTED_EMAIL} when done."),
        "git's user.email",
        LISTED_EMAIL,
    );
}

#[test]
fn a_brief_with_stand_in_words_is_dispatched() {
    let org = Org::listed();
    let answer = org
        .dispatch("t2", "Read <home>/notes and write to someone@example.com.")
        .unwrap_or_else(|e| panic!("refused: {e:?}"));
    assert_eq!(answer["status"], json!("queued"), "{answer}");
    assert_eq!(org.rows()[0], 1);
}

/// Without a list in the hooks folder the door derives the same list itself, and refuses every
/// brief when it cannot. One function: no other case reads the global config this one breaks.
#[test]
fn without_a_list_the_door_derives_it_and_refuses_when_it_cannot() {
    let org = Org::new();
    org.assert_refused(
        &format!("Read {ENV_HOME}/notes."),
        "the home folder path",
        ENV_HOME,
    );
    std::fs::write(init(), "[\n").unwrap();
    let before = org.rows();
    let e = org
        .dispatch("t3", "A brief holding nothing private.")
        .expect_err("dispatched though the list cannot be known");
    assert!(e.message.contains("private strings"), "{e:?}");
    assert_eq!(org.rows(), before, "the refusal recorded something");
}
