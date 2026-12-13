//! Issue 2085: `range propose` refuses a brief head holding a string makibad knows to be private
//! to the person's machine (the list of Issues 2010 and 2051, `hooks::private_strings`), names
//! its kind and line and never its value, and records nothing.
//!
//! No daemon and no git: proposals through the door in this process on the stand-in base, with the
//! list in the hooks folder, as makibad's start would write it.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::hooks::private_strings::{self, Kind, Known};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const LISTED_HOME: &str = "/home/listed-standin";
/// The repository of another project, listed as not known to be public.
const OTHER_REPO: &str = "standin-owner/other-repo";
/// The proposed project's own repository, listed the same way.
const OWN_REPO: &str = "standin-owner/own-repo";

struct Org {
    tmp: tempfile::TempDir,
    door: Door,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        w.ensure_project("p", None, Some(&format!("https://github.com/{OWN_REPO}")))
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let mut list = private_strings::derive(Some(Path::new(LISTED_HOME)), None, None, None);
        for repo in [OTHER_REPO, OWN_REPO] {
            list.push(Known {
                kind: Kind::PrivateRepo,
                value: repo.to_string(),
            });
        }
        private_strings::write(&tmp.path().join("git-hooks"), &list).unwrap();
        Org {
            tmp,
            door,
            secretary,
        }
    }

    fn args(head: Value) -> Value {
        json!({"action": "propose", "project": "p", "issues": [5], "at_once": 1,
               "budget_tasks": 1, "brief_head": head})
    }

    fn propose(&self, head: &str) -> Response {
        self.door.handle(
            Some(&self.secretary),
            "range",
            Org::args(json!(head)),
            None,
            true,
        )
    }

    fn read(&self) -> Connection {
        Connection::open_with_flags(
            self.tmp.path().join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The rows of `ranges`, `commands` and `events`.
    fn rows(&self) -> [i64; 3] {
        let c = self.read();
        ["ranges", "commands", "events"].map(|table| {
            c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        })
    }

    /// `head` is refused naming `kind` and `line`, never `value`, and nothing is recorded.
    fn assert_refused(&self, head: Value, kind: &str, line: usize, value: &str) {
        let before = self.rows();
        let e = self
            .door
            .handle(Some(&self.secretary), "range", Org::args(head), None, true)
            .expect_err("a brief head holding a known private string was proposed");
        assert!(e.message.contains(kind), "{e:?}");
        assert!(e.message.contains(&format!("line {line}")), "{e:?}");
        let shown = format!("{} {}", e.message, e.hint);
        assert!(!shown.contains(value), "the refusal shows the value: {e:?}");
        assert_eq!(self.rows(), before, "the refusal recorded something");
    }
}

#[test]
fn a_brief_head_holding_the_home_path_is_refused_and_nothing_is_recorded() {
    Org::new().assert_refused(
        json!(format!("Read the notes.\nThey are in {LISTED_HOME}/notes.")),
        "the home folder path",
        2,
        LISTED_HOME,
    );
}

#[test]
fn a_brief_head_naming_another_projects_private_repository_is_refused() {
    Org::new().assert_refused(
        json!(format!("Do as {OTHER_REPO} does.")),
        "the name of another project's repository",
        1,
        OTHER_REPO,
    );
}

/// A head that is not text is refused for its form, and that refusal would record it.
#[test]
fn a_brief_head_that_is_not_text_is_read_too() {
    Org::new().assert_refused(
        json!([format!("Read {LISTED_HOME}/notes.")]),
        "the home folder path",
        1,
        LISTED_HOME,
    );
}

/// The range's tasks work in the project's own repository, so its name may stand in the head.
#[test]
fn a_clean_brief_head_is_proposed() {
    let org = Org::new();
    let answer = org
        .propose(&format!("Work in {OWN_REPO}; read <home>/notes."))
        .unwrap_or_else(|e| panic!("refused: {e:?}"));
    assert_eq!(answer["status"], json!("proposed"), "{answer}");
    assert_eq!(org.rows()[0], 1);
}

/// A caller refused for who it is is refused and recorded as before, but not with the brief head.
#[test]
fn a_refused_callers_record_does_not_hold_the_brief_head() {
    let org = Org::new();
    let e = org
        .door
        .handle(
            Some("no-such-key"),
            "range",
            Org::args(json!(format!("Read {LISTED_HOME}/notes."))),
            None,
            true,
        )
        .expect_err("proposed without a key");
    assert!(!e.message.contains(LISTED_HOME), "{e:?}");
    let (recorded, holding): (i64, i64) = org
        .read()
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(instr(args_json, ?1) > 0), 0) FROM commands",
            [LISTED_HOME],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (recorded, holding),
        (1, 0),
        "the denial's record holds the brief head"
    );
}
