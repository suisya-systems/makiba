//! Issue 2394 (follow-up of Issue 2330): makiba's four lists (`trust-paths`, `check-paths`,
//! `serial-folders`, `acceptance-check`) may also be set per project at the door, by the person
//! alone (`config set <list> --project <slug>`), as a third place beside `.github/` and
//! `.makiba/`.
//!
//! - Each list set at the door gives the same verdicts as the same list in `.github/`, and the
//!   verdict's text names `door:<list>` as the place.
//! - `config set` of a list by the secretary or a worker is refused and stores nothing; the
//!   person's set is read back by `config get`, and an empty value removes it.
//! - Where more than one place holds a list: trust-paths, check-paths and serial-folders are the
//!   union; a place that cannot be read (a file or the stored value) closes the list; two
//!   different acceptance check names refuse.
//! - A value of one project is not read for another; the stamp of the door's lists moves with a
//!   set, which makes a readiness reading cached against an unchanged base read again.
//!
//! No daemon runs: each repository is a local one, git only; the door is a state of its own.

use makiba::base::stub::Stub;
use makiba::daemon::design_approval::{
    self as da, DOOR_ACCEPTANCE, DOOR_CHECK, DOOR_SERIAL, DOOR_TRUST,
};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::daemon::landing::{self, CheckPaths};
use makiba::daemon::ready::{self, Reading};
use makiba::daemon::serial::Folders;
use makiba::db::writer::StateWriter;
use makiba::spec::{DoorError, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `files` in `dir`, commit them on the current branch and give the commit.
fn commit_in(dir: &Path, message: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(dir, &["add", path]);
    }
    git(dir, &["commit", "-q", "--allow-empty", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A clone whose `main` holds `files` and a readme, pushed to a local bare origin, and an open
/// head `makiba/o` that changes only `pkg/a.go`, pushed too: (folder, clone, base, head).
fn world(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let clone = dir.path().join("clone");
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut all = vec![("README.md", "r\n")];
    all.extend_from_slice(files);
    let base = commit_in(&clone, "first", &all);
    let origin = dir.path().join("origin.git");
    git(
        dir.path(),
        &["init", "-q", "--bare", &origin.to_string_lossy()],
    );
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["switch", "-q", "-c", "makiba/o"]);
    let head = commit_in(&clone, "code", &[("pkg/a.go", "package a\n")]);
    git(&clone, &["push", "-q", "origin", "makiba/o"]);
    git(&clone, &["switch", "-q", "main"]);
    (dir, clone, base, head)
}

/// The door of one state, with a project, and the keys of each role.
struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
    worker: String,
}

impl Org {
    fn new(slugs: &[&str]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for slug in slugs {
            w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
                .unwrap();
        }
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            w,
            door,
            person,
            operator,
            secretary,
            worker,
        }
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        list: &str,
        value: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, DoorError> {
        let args = json!({"action": action, "key": list, "value": value, "project": project});
        self.door.handle(Some(key), "config", args, None, false)
    }

    /// The person sets `list` of `project`.
    fn set(&self, project: &str, list: &str, value: &str) {
        self.config(&self.person, "set", list, Some(value), Some(project))
            .unwrap_or_else(|e| panic!("set {list}: {e:?}"));
    }

    /// The lists of `project` as the readers get them.
    fn lists(&self, project: &str) -> da::Door {
        da::Door::load(self.w.conn(), project).unwrap()
    }

    fn sets(&self) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'config_set'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

// ---- each list, set at the door, gives the verdicts of the file ----------------------------------

#[test]
fn the_trust_list_set_at_the_door_gives_the_verdicts_of_the_file() {
    let org = Org::new(&["p"]);
    let text = "# the door's\nsrc/x.rs\ntests/test_listed.py\n";
    org.set("p", DOOR_TRUST, text);
    let door = org.lists("p");
    assert_eq!(door.trust.as_deref(), Some(text));

    let tests = [
        ("tests/test_listed.py", "def test_b():\n    assert True\n"),
        ("tests/test_other.py", "def test_a():\n    assert True\n"),
    ];
    let mut with_file = vec![(".github/trust-paths", text)];
    with_file.extend(tests);
    let (_d1, file_repo, file_base, _) = world(&with_file);
    let (_d2, door_repo, door_base, _) = world(&tests);

    let from_file = da::trust_list(&file_repo, &file_base).expect("the file's list");
    let from_door = da::trust_list_with(&door_repo, &door_base, &door).expect("the door's list");
    assert_eq!(from_door, from_file);
    assert_eq!(
        da::trust_list(&door_repo, &door_base),
        None,
        "no door, no list"
    );
    let sourced = da::trust_list_sourced(&door_repo, &door_base, &door).unwrap();
    assert!(
        sourced
            .iter()
            .all(|(_, place)| *place == "door:trust-paths"),
        "{sourced:?}"
    );

    // The push of a design makibad approved: a path the list covers is refused, named with its
    // place; an uncovered one goes.
    for (repo, base, door, place) in [
        (&file_repo, &file_base, &da::Door::none(), None),
        (&door_repo, &door_base, &door, Some("(door:trust-paths)")),
    ] {
        git(repo, &["switch", "-q", "-c", "touch", base]);
        let sent = commit_in(repo, "touch", &[("src/x.rs", "fn f() {}\n")]);
        let refused = da::push_refusal_with(repo, base, &sent, &[], door)
            .expect("a path the trust list covers is refused");
        assert!(refused.contains("src/x.rs"), "{refused}");
        assert_eq!(
            refused.contains("door:trust-paths"),
            place.is_some(),
            "{refused}"
        );
        if let Some(place) = place {
            assert!(refused.contains(&format!("src/x.rs {place}")), "{refused}");
        }
        git(repo, &["switch", "-q", "main"]);
        git(repo, &["switch", "-q", "-c", "other", base]);
        let fine = commit_in(repo, "other", &[("src/y.rs", "fn g() {}\n")]);
        assert_eq!(da::push_refusal_with(repo, base, &fine, &[], door), None);
        git(repo, &["switch", "-q", "main"]);
    }

    // The everyday-test rule reads the same list.
    for (repo, base, door) in [
        (&file_repo, &file_base, &da::Door::none()),
        (&door_repo, &door_base, &door),
    ] {
        git(repo, &["switch", "-q", "-c", "everyday", base]);
        let head = commit_in(
            repo,
            "e",
            &[("tests/test_other.py", "def test_a():\n    pass\n")],
        );
        let listed = commit_in(
            repo,
            "l",
            &[("tests/test_listed.py", "def test_b():\n    pass\n")],
        );
        let ok = gate::everyday_only_with(repo, base, &head, &["tests/test_other.py"], door);
        assert!(ok, "an everyday test the list does not cover");
        let no = gate::everyday_only_with(repo, base, &listed, &["tests/test_listed.py"], door);
        assert!(!no, "a test the list covers is no everyday test");
        git(repo, &["switch", "-q", "main"]);
    }
}

/// What one landing that changes `path` does, with `main` at its tip, under `door`.
fn land(clone: &Path, name: &str, path: &str, head: &str, door: &da::Door) -> Landed {
    let before = git(clone, &["rev-parse", "main"]);
    git(clone, &["switch", "-q", "-c", name]);
    let change = commit_in(clone, name, &[(path, "// changed\n")]);
    let check_paths = gate::check_paths_with(clone, &before, &change, door).unwrap();
    let holds = landing::holds_open_tests(&check_paths);
    git(clone, &["switch", "-q", "main"]);
    git(clone, &["merge", "-q", "--no-ff", "-m", name, name]);
    git(clone, &["push", "-q", "origin", "main"]);
    let tip = git(clone, &["rev-parse", "main"]);
    let cancel = AtomicBool::new(false);
    let scanned = landing::watched_changes_with(clone, &before, &tip, door, &cancel).unwrap();
    let not_ready =
        match ready::read_with_door(clone, "o", "main", "makiba/o", head, None, door, &cancel)
            .unwrap()
        {
            Reading::Read { landings, .. } => landings,
            other => panic!("makiba/o: not read: {other:?}"),
        };
    Landed {
        check_paths,
        holds,
        scanned,
        not_ready: not_ready.iter().flat_map(|l| l.paths.clone()).collect(),
    }
}

#[derive(Debug, PartialEq)]
struct Landed {
    check_paths: Vec<String>,
    holds: bool,
    scanned: Vec<String>,
    not_ready: Vec<String>,
}

#[test]
fn the_check_paths_set_at_the_door_give_the_verdicts_of_the_file() {
    let org = Org::new(&["p"]);
    org.set("p", DOOR_CHECK, "# the door's\ninternal/testutil/\n");
    let door = org.lists("p");
    let code = [
        ("go.mod", "module a\n"),
        ("internal/testutil/h.go", "package t\n"),
    ];
    let mut with_file = vec![(".github/check-paths", "# the file's\ninternal/testutil/\n")];
    with_file.extend(code);
    let (_d1, file_clone, _, file_head) = world(&with_file);
    let (_d2, door_clone, _, door_head) = world(&code);

    for path in ["internal/testutil/h.go", "tools/tools.go"] {
        let name = path.replace('/', "-");
        let by_file = land(&file_clone, &name, path, &file_head, &da::Door::none());
        let by_door = land(&door_clone, &name, path, &door_head, &door);
        assert_eq!(by_door, by_file, "{path}");
        let without = land(
            &door_clone,
            &format!("{name}-again"),
            path,
            &door_head,
            &da::Door::none(),
        );
        if path.starts_with("internal") {
            assert_eq!(by_door.check_paths, vec![path.to_string()], "{path}");
            assert!(by_door.holds && !by_door.scanned.is_empty(), "{by_door:?}");
            assert!(without.check_paths.is_empty(), "no door: {without:?}");
            assert!(without.scanned.is_empty(), "no door: {without:?}");
        } else {
            assert!(by_door.check_paths.is_empty(), "{by_door:?}");
        }
    }
}

#[test]
fn the_serial_folders_set_at_the_door_give_the_verdicts_of_the_file() {
    let org = Org::new(&["p"]);
    org.set("p", DOOR_SERIAL, "# the door's\nsrc/a/\nlib/one.rs\n");
    let door = org.lists("p");
    let (_d1, file_repo, file_base, _) = world(&[(
        ".github/serial-folders",
        "# the file's\nsrc/a/\nlib/one.rs\n",
    )]);
    let (_d2, door_repo, door_base, _) = world(&[]);
    let by_file = Folders::at(&file_repo, &file_base);
    let by_door = Folders::at_with(&door_repo, &door_base, &door);
    for path in [
        "src/a/x.rs",
        "src/a/",
        "lib/one.rs",
        "lib/two.rs",
        "src/b/y.rs",
    ] {
        assert_eq!(by_door.covers(path), by_file.covers(path), "{path}");
    }
    assert!(by_door.covers("src/a/x.rs") && !by_door.covers("src/b/y.rs"));
    assert_eq!(
        by_door.file_of("src/a/x.rs").as_deref(),
        Some("door:serial-folders")
    );
    assert_eq!(
        by_file.file_of("src/a/x.rs").as_deref(),
        Some(".github/serial-folders")
    );
    assert!(
        !Folders::at(&door_repo, &door_base).covers("src/a/x.rs"),
        "no door"
    );
}

#[test]
fn the_acceptance_check_set_at_the_door_gives_the_verdicts_of_the_file() {
    let org = Org::new(&["p"]);
    org.set("p", DOOR_ACCEPTANCE, "  the check  \n");
    let door = org.lists("p");
    let (_d1, file_repo, file_base, _) = world(&[(".github/acceptance-check", "the check\n")]);
    let (_d2, door_repo, door_base, _) = world(&[]);
    assert_eq!(
        gate::repo_check(&file_repo, &file_base).unwrap(),
        Some("the check".to_string())
    );
    assert_eq!(
        gate::repo_check_with(&door_repo, &door_base, &door).unwrap(),
        Some("the check".to_string())
    );
    assert_eq!(
        gate::repo_check_from_with(&door_repo, &door_base, &door).unwrap(),
        Some(("the check".to_string(), "door:acceptance-check".to_string()))
    );
    assert_eq!(
        gate::repo_check(&door_repo, &door_base).unwrap(),
        None,
        "no door"
    );
}

// ---- the door's verb ---------------------------------------------------------------------------

#[test]
fn only_the_person_sets_a_list_and_an_empty_value_removes_it() {
    let org = Org::new(&["p"]);
    let before = org.sets();
    for list in da::DOOR_KEYS {
        // The door lets the person's key alone set anything with `config`; the secretary, a worker
        // and the operator's key are refused before the list is looked at.
        for key in [&org.secretary, &org.worker, &org.operator] {
            let r = org.config(key, "set", list, Some("src/\n"), Some("p"));
            let Err(e) = r else {
                panic!("{list}: a set by a worker or the secretary was taken");
            };
            assert_eq!(e.kind, makiba::spec::ErrorKind::Denied, "{e:?}");
        }
    }
    assert_eq!(org.sets(), before, "nothing refused was written");
    assert_eq!(org.lists("p"), da::Door::none());

    for list in da::DOOR_KEYS {
        let r = org.config(&org.person, "set", list, Some("src/\n"), None);
        assert!(r.is_err(), "{list} needs --project: {r:?}");
        assert_eq!(
            org.config(&org.person, "get", list, None, Some("p"))
                .unwrap()["value"],
            Value::Null
        );
    }
    // A value that no reader could read, or that names no one check, is refused and not stored.
    for (list, bad) in [
        (DOOR_TRUST, "a b\n"),
        (DOOR_CHECK, "../x\n"),
        (DOOR_SERIAL, "src/\n/abs\n"),
        (DOOR_ACCEPTANCE, "one\ntwo\n"),
    ] {
        let r = org.config(&org.person, "set", list, Some(bad), Some("p"));
        assert!(r.is_err(), "{list} took {bad:?}");
    }
    assert_eq!(org.sets(), before, "nothing refused was written");

    // The person's set is read back, by `get` and by the readers; an empty value removes it.
    for list in da::DOOR_KEYS {
        let value = if list == DOOR_ACCEPTANCE {
            "check\n"
        } else {
            "src/\n"
        };
        org.set("p", list, value);
        let got = org
            .config(&org.person, "get", list, None, Some("p"))
            .unwrap();
        assert_eq!(got["value"], json!(value), "{list}");
    }
    assert_ne!(org.lists("p"), da::Door::none());
    for list in da::DOOR_KEYS {
        org.set("p", list, "");
        let got = org
            .config(&org.person, "get", list, None, Some("p"))
            .unwrap();
        assert_eq!(got["value"], Value::Null, "{list} removed");
    }
    assert_eq!(org.lists("p"), da::Door::none());
}

#[test]
fn a_value_of_one_project_is_not_read_for_another() {
    let org = Org::new(&["p", "q"]);
    org.set("p", DOOR_TRUST, "src/\n");
    org.set("p", DOOR_ACCEPTANCE, "check\n");
    assert_eq!(org.lists("q"), da::Door::none());
    assert_eq!(org.lists("p").trust.as_deref(), Some("src/\n"));
    assert_eq!(
        org.config(&org.person, "get", DOOR_TRUST, None, Some("q"))
            .unwrap()["value"],
        Value::Null
    );
}

#[test]
fn a_set_moves_the_stamp_that_a_readiness_reading_is_cached_against() {
    let org = Org::new(&["p", "q"]);
    let stamp = |p: &str| da::Door::stamp(org.w.conn(), p).unwrap();
    assert_eq!(stamp("p"), 0);
    org.set("p", DOOR_CHECK, "tools/\n");
    let first = stamp("p");
    assert!(first > 0);
    assert_eq!(stamp("q"), 0, "another project's stamp does not move");
    org.set("p", DOOR_CHECK, "");
    assert!(stamp("p") > first, "a removal moves it too");
}

// ---- more than one place -----------------------------------------------------------------------

#[test]
fn a_door_value_and_files_make_the_union() {
    let org = Org::new(&["p"]);
    org.set("p", DOOR_TRUST, "door/\n");
    org.set("p", DOOR_CHECK, "door/\n");
    org.set("p", DOOR_SERIAL, "door/\n");
    let door = org.lists("p");
    let (_d, r, base, _) = world(&[
        (".github/trust-paths", "github/\n"),
        (".makiba/trust-paths", "makiba/\n"),
        (".github/check-paths", "github/\n"),
        (".makiba/check-paths", "makiba/\n"),
        (".github/serial-folders", "github/\n"),
        (".makiba/serial-folders", "makiba/\n"),
    ]);
    let list = da::trust_list_with(&r, &base, &door).unwrap();
    for e in ["door/", "github/", "makiba/"] {
        assert!(list.contains(&e.to_string()), "{e} in {list:?}");
    }
    let paths = CheckPaths::at_with(&r, &base, &door);
    let folders = Folders::at_with(&r, &base, &door);
    for p in ["door/x", "github/x", "makiba/x"] {
        assert!(paths.covers(p), "{p}");
        assert!(folders.covers(p), "{p}");
    }
    assert!(!paths.covers("other/x") && !folders.covers("other/x"));
    assert_eq!(
        folders.file_of("door/x").as_deref(),
        Some("door:serial-folders")
    );
}

#[test]
fn a_place_that_cannot_be_read_closes_the_list_whichever_place_it_is() {
    let org = Org::new(&["p", "q"]);
    // A good stored value beside a file that cannot be read.
    for (list, bad_file) in [
        (DOOR_TRUST, ".github/trust-paths"),
        (DOOR_CHECK, ".makiba/check-paths"),
        (DOOR_SERIAL, ".github/serial-folders"),
    ] {
        org.set("p", list, "door/\n");
        let (_d, r, base, _) = world(&[(bad_file, "not a path at all\n")]);
        let door = org.lists("p");
        match list {
            DOOR_TRUST => assert_eq!(da::trust_list_with(&r, &base, &door), None, "{bad_file}"),
            DOOR_CHECK => assert!(
                CheckPaths::at_with(&r, &base, &door).unreadable(),
                "{bad_file}"
            ),
            _ => assert!(
                Folders::at_with(&r, &base, &door).covers("any/thing"),
                "{bad_file}"
            ),
        }
        org.set("p", list, "");
    }

    // A stored value that cannot be read (stored another way than the verb takes it) with a good
    // file: written as an event, as a store from another version could be.
    for (list, good_file) in [
        (DOOR_TRUST, ".github/trust-paths"),
        (DOOR_CHECK, ".github/check-paths"),
        (DOOR_SERIAL, ".github/serial-folders"),
    ] {
        org.w
            .conn()
            .execute(
                "INSERT INTO events (kind, actor, payload_json, occurred_at)
                 VALUES ('config_set', 'person', ?1, '2026-01-01T00:00:00Z')",
                [json!({"project": "q", "key": list, "value": "has a space\n"}).to_string()],
            )
            .unwrap();
        let (_d, r, base, _) = world(&[(good_file, "file/\n")]);
        let door = org.lists("q");
        match list {
            DOOR_TRUST => assert_eq!(da::trust_list_with(&r, &base, &door), None, "{list}"),
            DOOR_CHECK => assert!(CheckPaths::at_with(&r, &base, &door).unreadable(), "{list}"),
            _ => assert!(
                Folders::at_with(&r, &base, &door).covers("any/thing"),
                "{list}"
            ),
        }
        org.w
            .conn()
            .execute(
                "INSERT INTO events (kind, actor, payload_json, occurred_at)
                 VALUES ('config_set', 'person', ?1, '2026-01-01T00:00:01Z')",
                [json!({"project": "q", "key": list, "value": ""}).to_string()],
            )
            .unwrap();
    }
}

#[test]
fn two_different_acceptance_check_names_refuse_across_the_door_and_the_files() {
    let org = Org::new(&["p"]);
    org.set("p", DOOR_ACCEPTANCE, "check a\n");
    let door = org.lists("p");

    // The same name in the file and at the door: one check, named in both places.
    let (_d, r, base, _) = world(&[(".makiba/acceptance-check", "check a\n")]);
    let (name, named_in) = gate::repo_check_from_with(&r, &base, &door)
        .unwrap()
        .unwrap();
    assert_eq!(name, "check a");
    assert_eq!(
        named_in,
        "door:acceptance-check and .makiba/acceptance-check"
    );

    // A different name in a file: refused, whichever file.
    for file in [".github/acceptance-check", ".makiba/acceptance-check"] {
        let (_d, r, base, _) = world(&[(file, "check b\n")]);
        let refused = gate::repo_check_with(&r, &base, &door).expect_err("two different names");
        assert!(refused.0.contains("different checks"), "{}", refused.0);
        assert!(refused.0.contains("door:acceptance-check"), "{}", refused.0);
    }
    // A file that cannot be read is refused whatever the door names.
    let (_d, r, base, _) = world(&[(".github/acceptance-check", "one\ntwo\n")]);
    assert!(gate::repo_check_with(&r, &base, &door).is_err());

    // A name is read as a file reads it: trimmed, spaces inside it, a leading `#` part of it.
    for name in ["the check --all", "#not a comment"] {
        org.set("p", DOOR_ACCEPTANCE, &format!("  {name}  \n\n"));
        let door = org.lists("p");
        let (_d, r, base, _) = world(&[(".github/acceptance-check", &format!("{name}\n"))]);
        assert_eq!(
            gate::repo_check_with(&r, &base, &door).unwrap(),
            Some(name.to_string()),
            "{name:?} at the door and in the file"
        );
        let (_d, r, base, _) = world(&[]);
        assert_eq!(
            gate::repo_check_with(&r, &base, &door).unwrap(),
            Some(name.to_string())
        );
    }
}
