//! Issue 2117: a refused read a worker reports (`refused_read`) that holds a character the sandbox
//! reads as a pattern in a read list (`{`, `}` or `\`), as spelled or resolved, is refused at the
//! report and on the person's yes for that reason: `read_scope::plain` is the one owner of those
//! characters, as for the secretary's named read paths. Nothing is added to the project's
//! `read_paths`, so no relaunch puts it in `allowRead`.
//!
//! A door alone, with the run's settings file written as `prepare` writes its read lists (as
//! tests/read_extend_2043.rs).

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// The reported paths that hold a pattern character, each an existing folder under home.
const PATTERN: [&str; 3] = ["data/a{b", "data/c}d", "data/e\\f"];

/// The test process's folders: `root` holds `home` and makiba's folders.
struct World {
    root: PathBuf,
    home: PathBuf,
}

fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in ["tmp", "share", "workers", "docs", "repos"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in PATTERN
            .iter()
            .chain(&["harmless", "odd{dir", ".claude/shell-snapshots"])
        {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this process reads the environment: each test
        // waits on this initialiser first.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::remove_var("MAKIBA_MERGE_APPROVAL_MODE");
            std::env::set_var("MAKIBA_DOOR", "none");
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("TMPDIR", root.join("tmp"));
        }
        World { root, home }
    })
}

/// One organization with the run of `TASK` in project p, a door, and the person's key.
struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    door: Door,
    person: String,
}

const TASK: &str = "c1";

impl Org {
    fn new() -> Org {
        let World { root, home } = world();
        let tmp = tempfile::tempdir_in(root.join("tmp")).unwrap();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        std::fs::create_dir_all(state.join("settings")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let workplace = state.join(format!("work-{TASK}"));
        std::fs::create_dir_all(&workplace).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                         conversation_id, kind)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's-' || ?1, 'fake', 'b',
                         ?2, 'verified', 'c-' || ?1, 'document')",
                params![TASK, workplace.to_string_lossy()],
            )
            .unwrap();
        let s = json!({"sandbox": {"filesystem": {
            "denyRead": [home.to_string_lossy(), "/mnt"],
            "allowRead": [workplace.to_string_lossy()],
        }}});
        std::fs::write(
            state.join("settings").join(format!("{TASK}.json")),
            s.to_string(),
        )
        .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            _tmp: tmp,
            state,
            door,
            person,
        }
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The `read_refused` payloads of `path`, oldest first.
    fn refusals(&self, path: &str) -> Vec<Value> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'read_refused'
                   AND json_extract(payload_json, '$.path') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([path], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// Whether the project's `read_paths` was ever set.
    fn read_paths_set(&self) -> bool {
        self.db()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind IN ('read_path_added', 'config_set')
                   AND (kind = 'read_path_added'
                        OR json_extract(payload_json, '$.key') = 'read_paths'))",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// (id, status) of the entries whose context names `path` as `read_path`.
    fn entries(&self, path: &str) -> Vec<(i64, String)> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT id, status FROM pending WHERE json_valid(context_json)
                   AND json_extract(context_json, '$.read_path') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([path], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// `report blocked` of the worker, naming `path` as its refused read.
    fn report(&self, path: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let run: i64 = self
            .db()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [TASK], |r| {
                r.get(0)
            })
            .unwrap();
        let key = issue_key(&w, Role::Worker, &format!("w-{TASK}"), Some(run), None).unwrap();
        self.door
            .handle(
                Some(&key),
                "report",
                json!({"state": "blocked", "task": TASK,
                       "text": format!("The sandbox refused a read of {path}; the task needs it."),
                       "refused_read": path}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("the report naming {path} was not taken: {e:?}"));
    }
}

/// Whether `why` says the sandbox reads the path as a pattern.
fn says_pattern(why: &str) -> bool {
    why.contains("pattern")
}

/// 1. At the report: each path holding `{`, `}` or `\` is refused for that character, with no
///    entry and nothing added to `read_paths`.
#[test]
fn a_reported_path_holding_a_pattern_character_is_refused_for_it() {
    world();
    let org = Org::new();
    for n in PATTERN {
        let path = format!("~/{n}");
        org.report(&path);
        let refusals = org.refusals(&path);
        assert_eq!(refusals.len(), 1, "{path}: {refusals:?}");
        assert_eq!(
            refusals[0]["outcome"],
            json!("refused"),
            "{path}: {refusals:?}"
        );
        let why = refusals[0]["reason"].as_str().unwrap_or_default();
        assert!(
            says_pattern(why),
            "{path} was not refused as a pattern: {why}"
        );
        assert!(org.entries(&path).is_empty(), "{path} made an entry");
        assert!(!org.read_paths_set(), "{path} opened something");
    }
}

/// 2. On the yes: a link reported while it led to a harmless folder, then pointed at a folder
///    whose path holds `{`, has the person's yes refused for that character, the entry kept and
///    nothing added to `read_paths`.
#[test]
fn a_yes_to_a_path_resolving_to_a_pattern_character_is_refused_for_it() {
    let World { home, .. } = world();
    let org = Org::new();
    let link = home.join("y-brace");
    std::os::unix::fs::symlink(home.join("harmless"), &link).unwrap();
    let path = "~/y-brace";
    org.report(path);
    let refusals = org.refusals(path);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0]["outcome"], json!("asked"), "{refusals:?}");
    let entries = org.entries(path);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (id, status) = entries[0].clone();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(home.join("odd{dir"), &link).unwrap();
    let r = org
        .door
        .handle(
            Some(&org.person),
            "answer",
            json!({"id": id, "answer": "yes"}),
            None,
            true,
        )
        .map_err(|e| (e.kind, e.message));
    match &r {
        Err((ErrorKind::Conflict, why)) => assert!(
            says_pattern(why),
            "the yes to {path} was not refused as a pattern: {why}"
        ),
        other => panic!("the yes to {path} was not refused: {other:?}"),
    }
    assert_eq!(org.entries(path), vec![(id, status)], "{path}");
    assert!(!org.read_paths_set(), "{path} opened something");
}
