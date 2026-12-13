//! Issue 2043, slice 1 of 2: a worker stopped by a refused read reports the path, and only the
//! person's yes opens it.
//!
//! - A worker's blocked report carries `refused_read`, the one path the sandbox or the hook
//!   worker-boundary refused it; makibad records it (`read_refused`, with its outcome).
//! - A path no read list crosses (`read_scope::crossing`: `/mnt`, `~/.ssh`, `~/.aws`, `~/.docker`,
//!   credential files, also through links), a path holding a comma or a character the sandbox
//!   reads as a pattern, and a path where nothing is, are refused at the report and on the yes.
//! - Any other path becomes one pending entry for the person; nothing opens before the person's
//!   own yes (the secretary's, or a typed one, is refused), which adds it to the project's
//!   `read_paths` (`read_path_added`) and relaunches the worker, whose rebuilt settings hold it.
//!   A path inside a tool place (`read_scope::TOOLS`) asks too in this slice.
//! - A second run of the project, launched before the yes, is relaunched once when it reports the
//!   same path (`stale`); a report the rebuilt settings already allow is `listed`.
//! - A blocked report makibad put to the person or relaunches owes the secretary nothing
//!   (`stop_unanswered`); a refused one still does.
//!
//! One home and one set of makiba folders per test process (`world`), set before any test reads
//! the environment. The relaunch case runs `makibad` in this process on `Local` with the test
//! agent (as tests/belt_park.rs); the others use a door alone, with the run's settings file
//! written as `prepare` writes its read lists.

mod common;

use common::local::Local;
use common::makibad;
use makiba::agents::read_scope::{self, Lists};
use makiba::base::stub::Stub;
use makiba::base::{Base, Terminal};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const PARK_AFTER_MS: u64 = 300;
const WAIT: u64 = 60;

/// The test process's folders: `root` holds `home` and makiba's folders.
struct World {
    root: PathBuf,
    home: PathBuf,
}

/// Make the home and makiba's folders once and point the environment at them, before any test
/// reads it (every test calls this first). The home holds a data folder, the private places, a
/// tool place with a credential file in it, links into the private places and a folder whose
/// name holds a pattern character.
fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in ["tmp", "share", "workers", "docs", "repos"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in [
            "data/corpus",
            "data/other",
            "harmless",
            "odd*dir",
            ".ssh",
            ".aws",
            ".docker",
            "work",
            ".npm",
            ".cargo/registry/x",
            ".claude/shell-snapshots",
        ] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        for f in [
            ".ssh/id_ed25519",
            ".aws/config",
            ".docker/config.json",
            "work/.npmrc",
            ".npm/.npmrc",
            ".npmrc",
            ".gitconfig",
        ] {
            std::fs::write(home.join(f), "stand-in").unwrap();
        }
        for (link, to) in [
            (".npm/l-ssh", home.join(".ssh")),
            ("l-aws", home.join(".aws")),
            ("l-docker", home.join(".docker")),
            ("l-mnt", PathBuf::from("/mnt")),
        ] {
            std::os::unix::fs::symlink(to, home.join(link)).unwrap();
        }
        // SAFETY: set once, before any test of this process reads the environment: each test
        // waits on this initialiser first.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("MAKIBA_DOOR", "none");
            std::env::set_var(
                "MAKIBA_FAKE_AGENT",
                json!([AGENT, "record", "working", "idle", "hang"]).to_string(),
            );
            std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "3000");
            std::env::set_var("MAKIBA_PARK_AFTER_MS", PARK_AFTER_MS.to_string());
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

/// Poll until `f` holds, for up to `secs` seconds.
fn wait_for(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The `allowRead` entries of the settings file of `task` in the state folder `state`.
fn allow_read(state: &Path, task: &str) -> Vec<PathBuf> {
    settings(state, task)["sandbox"]["filesystem"]["allowRead"]
        .as_array()
        .unwrap_or_else(|| panic!("{task}: no allowRead"))
        .iter()
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .collect()
}

fn settings(state: &Path, task: &str) -> Value {
    let file = state.join("settings").join(format!("{task}.json"));
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    serde_json::from_str(&text).unwrap()
}

/// The records of one organization, read through their own connection.
struct Records {
    state: PathBuf,
}

impl Records {
    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.db();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, Option<String>>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap().unwrap_or_default()).unwrap_or(Value::Null))
            .collect()
    }

    /// The outcomes `read_refused` recorded for `task` and `path`, oldest first.
    fn outcomes(&self, task: &str, path: &str) -> Vec<String> {
        self.events("read_refused")
            .into_iter()
            .filter(|v| v["task_id"] == json!(task) && v["path"] == json!(path))
            .map(|v| v["outcome"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The newest `read_paths` value of project `p`, as `config_set` keeps it.
    fn read_paths(&self) -> Vec<String> {
        let v: Option<String> = self
            .db()
            .query_row(
                "SELECT json_extract(payload_json, '$.value') FROM events WHERE kind = 'config_set'
                   AND json_extract(payload_json, '$.key') = 'read_paths'
                   AND json_extract(payload_json, '$.project') = 'p' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(None);
        v.unwrap_or_default()
            .split(',')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect()
    }

    /// (id, status) of the entries of `task` whose context names `path` as `read_path`.
    fn entries(&self, task: &str, path: &str) -> Vec<(i64, String)> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT p.id, p.status FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 AND json_valid(p.context_json)
                   AND json_extract(p.context_json, '$.read_path') = ?2 ORDER BY p.id",
            )
            .unwrap();
        q.query_map(params![task, path], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Whether the secretary owes `stop_unanswered` for `task` now.
    fn owes_stop(&self, task: &str) -> bool {
        makiba::daemon::duties::read(&self.db())
            .unwrap()
            .iter()
            .any(|d| d.task == task && d.kind == "stop_unanswered")
    }

    fn run_id(&self, task: &str) -> i64 {
        self.db()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// A fresh key of the worker of `task` (a park revokes the earlier ones).
    fn worker_key(&self, task: &str) -> String {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        issue_key(
            &w,
            Role::Worker,
            &format!("w-{task}"),
            Some(self.run_id(task)),
            None,
        )
        .unwrap()
    }
}

/// `report blocked` of the worker of `task`, naming `path` as its refused read.
fn report(
    door: &Door,
    rec: &Records,
    task: &str,
    path: &str,
) -> Result<Value, (ErrorKind, String)> {
    door.handle(
        Some(&rec.worker_key(task)),
        "report",
        json!({"state": "blocked", "task": task,
               "text": format!("The sandbox refused a read of {path}; the task needs it."),
               "refused_read": path}),
        None,
        true,
    )
    .map_err(|e| (e.kind, e.message))
}

fn answer(door: &Door, key: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
    door.handle(Some(key), "answer", args, None, true)
        .map_err(|e| (e.kind, e.message))
}

// ---- a door alone, with the run's settings written as `prepare` writes its read lists ---------

struct DoorOrg {
    _tmp: tempfile::TempDir,
    rec: Records,
    door: Door,
    secretary: String,
    person: String,
}

impl DoorOrg {
    /// Runs `tasks` of project p at work, each with a settings file that denies home and `/mnt`
    /// and reopens its own folder; with `range`, they belong to an active range.
    fn new(tasks: &[&str], range: bool) -> DoorOrg {
        let World { root, home } = world();
        let tmp = tempfile::tempdir_in(root.join("tmp")).unwrap();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        if range {
            w.conn()
                .execute(
                    "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks,
                                         brief_head, proposed_by, status, approved_by, approved_at)
                     VALUES (?1, '[5]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                             strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                    [project],
                )
                .unwrap();
            let range_id = w.conn().last_insert_rowid();
            let approved = w
                .append_event(&NewEvent {
                    kind: "range_approved",
                    actor: Some("makibad"),
                    payload: Some(&json!({"range_id": range_id})),
                    ..Default::default()
                })
                .unwrap();
            w.append_event(&NewEvent {
                kind: "range_read",
                actor: Some("makibad"),
                payload: Some(
                    &json!({"range_id": range_id, "complete": true, "activation": approved}),
                ),
                ..Default::default()
            })
            .unwrap();
        }
        std::fs::create_dir_all(state.join("settings")).unwrap();
        for task in tasks {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
            if range {
                w.conn()
                    .execute(
                        "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = ?1",
                        [task],
                    )
                    .unwrap();
            }
            let workplace = state.join(format!("work-{task}"));
            std::fs::create_dir_all(&workplace).unwrap();
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                             conversation_id, kind)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's-' || ?1, 'fake', 'b',
                             ?2, 'verified', 'c-' || ?1, 'document')",
                    params![task, workplace.to_string_lossy()],
                )
                .unwrap();
            let s = json!({"sandbox": {"filesystem": {
                "denyRead": [home.to_string_lossy(), "/mnt"],
                "allowRead": [workplace.to_string_lossy()],
            }}});
            std::fs::write(
                state.join("settings").join(format!("{task}.json")),
                s.to_string(),
            )
            .unwrap();
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        DoorOrg {
            _tmp: tmp,
            rec: Records { state },
            door,
            secretary,
            person,
        }
    }

    fn report(&self, task: &str, path: &str) -> Result<Value, (ErrorKind, String)> {
        report(&self.door, &self.rec, task, path)
    }
}

/// No path that crosses a line, holds a comma or a pattern character, or names nothing is opened:
/// each is refused at the report with no entry (the secretary still owes the stop), and a path
/// that became one after its entry was made has its yes refused, the entry kept.
#[test]
fn no_crossing_path_is_opened_at_the_report_or_on_the_persons_yes() {
    let World { home, .. } = world();
    let org = DoorOrg::new(&["c1", "c2"], false);

    // At the report.
    for path in [
        "/mnt/c/x",
        "~/.ssh/id_ed25519",
        "~/.aws/config",
        "~/.docker/config.json",
        "~/work/.npmrc",
        "~/.npm/.npmrc",
        "~/.npm/l-ssh",
        "~/l-aws",
        "~/l-docker",
        "~/l-mnt",
        "~/a,b",
        "~/data/*",
        "~/data/[ab]",
        "~/data/a?",
        "~/data/none",
    ] {
        org.report("c1", path)
            .unwrap_or_else(|e| panic!("the report naming {path} was not taken: {e:?}"));
        assert_eq!(
            org.rec.outcomes("c1", path),
            vec!["refused".to_string()],
            "{path}: {:?}",
            org.rec.events("read_refused")
        );
        assert!(
            org.rec.entries("c1", path).is_empty(),
            "{path} made an entry"
        );
        assert!(org.rec.read_paths().is_empty(), "{path} opened something");
        assert!(
            org.rec.owes_stop("c1"),
            "a refused read of {path} must still ask the secretary"
        );
    }

    // A path inside a tool place asks the person in this slice; nothing is added by itself.
    org.report("c2", "~/.cargo/registry/x").unwrap();
    assert_eq!(
        org.rec.outcomes("c2", "~/.cargo/registry/x"),
        vec!["asked".to_string()]
    );
    assert_eq!(org.rec.entries("c2", "~/.cargo/registry/x").len(), 1);
    assert!(
        org.rec.read_paths().is_empty(),
        "{:?}",
        org.rec.read_paths()
    );
    assert!(org.rec.events("read_path_added").is_empty());

    // On the yes: each link points at a harmless folder at the report, and elsewhere after.
    let made: Vec<(&str, PathBuf)> = vec![
        ("y-mnt", PathBuf::from("/mnt")),
        ("y-ssh", home.join(".ssh")),
        ("y-aws", home.join(".aws")),
        ("y-docker", home.join(".docker")),
        ("y-cred", home.join(".npmrc")),
        ("y-wild", home.join("odd*dir")),
    ];
    for (name, _) in &made {
        std::os::unix::fs::symlink(home.join("harmless"), home.join(name)).unwrap();
    }
    std::fs::create_dir_all(home.join("y-gone")).unwrap();
    let mut asked = Vec::new();
    for name in made.iter().map(|(n, _)| *n).chain(["y-gone"]) {
        let path = format!("~/{name}");
        org.report("c1", &path).unwrap();
        assert_eq!(org.rec.outcomes("c1", &path), vec!["asked".to_string()]);
        let entries = org.rec.entries("c1", &path);
        assert_eq!(entries.len(), 1, "{path}: {entries:?}");
        asked.push((path, entries[0].0));
    }
    for (name, to) in &made {
        std::fs::remove_file(home.join(name)).unwrap();
        std::os::unix::fs::symlink(to, home.join(name)).unwrap();
    }
    std::fs::remove_dir(home.join("y-gone")).unwrap();
    for (path, id) in &asked {
        let r = answer(&org.door, &org.person, json!({"id": id, "answer": "yes"}));
        assert!(
            matches!(r, Err((ErrorKind::Conflict, _))),
            "the yes to {path} was not refused: {r:?}"
        );
        assert_eq!(
            org.rec.entries("c1", path),
            vec![(*id, "escalated".to_string())],
            "{path}"
        );
        assert!(org.rec.read_paths().is_empty(), "{path} opened something");
    }
    assert!(org.rec.events("read_path_added").is_empty());
}

/// Issue 2044: a bin folder a relaunch would reopen only as its parts (it holds a credential-named
/// file) is refused at the report: a yes to it would not take effect.
#[test]
fn a_split_bin_folder_is_refused_at_the_report() {
    let World { home, .. } = world();
    for f in [".cargo/bin/cargo", ".cargo/bin/credentials.toml"] {
        std::fs::create_dir_all(home.join(".cargo/bin")).unwrap();
        std::fs::write(home.join(f), "stand-in").unwrap();
    }
    let org = DoorOrg::new(&["b1"], false);
    let path = "~/.cargo/bin";
    org.report("b1", path)
        .unwrap_or_else(|e| panic!("the report naming {path} was not taken: {e:?}"));
    assert_eq!(
        org.rec.outcomes("b1", path),
        vec!["refused".to_string()],
        "{:?}",
        org.rec.events("read_refused")
    );
    assert!(
        org.rec.entries("b1", path).is_empty(),
        "{path} made an entry"
    );
    assert!(org.rec.read_paths().is_empty(), "{path} opened something");
}

/// In a run of a range, a withdrawn entry does not swallow a later report of the same path.
#[test]
fn a_withdrawn_read_entry_is_asked_again_on_a_new_report() {
    world();
    let org = DoorOrg::new(&["r1"], true);
    org.report("r1", "~/data/other").unwrap();
    let first = org.rec.entries("r1", "~/data/other");
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].1, "escalated");
    assert!(
        !org.rec.owes_stop("r1"),
        "a report put to the person owes no stop"
    );
    org.door
        .handle(
            Some(&org.secretary),
            "pending",
            json!({"action": "withdraw", "id": first[0].0, "reason": "asked again later"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("withdraw refused: {e:?}"));
    org.report("r1", "~/data/other").unwrap();
    let after = org.rec.entries("r1", "~/data/other");
    assert_eq!(after.len(), 2, "{after:?}");
    assert_eq!(after[0], (first[0].0, "withdrawn".to_string()));
    assert_eq!(after[1].1, "escalated");
    assert_eq!(
        org.rec.outcomes("r1", "~/data/other"),
        vec!["asked".to_string(), "asked".to_string()]
    );
    assert!(org.rec.read_paths().is_empty());
}

// ---- makibad in this process (as tests/belt_park.rs) ------------------------------------------

/// Ends every terminal of the base when the test ends, passed or failed.
struct EndAll(Local);

impl Drop for EndAll {
    fn drop(&mut self) {
        for t in self.0.list().unwrap_or_default() {
            let _ = self.0.end(&t.id);
        }
    }
}

struct Org {
    rec: Records,
    local: Local,
    _end_all: EndAll,
    door: Door,
    secretary: String,
    person: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// Queued document runs `tasks` of project p, each in its own workplace; their agent names
    /// its conversation `conv-<task>`, which can be resumed.
    fn new(tasks: &[&str]) -> Org {
        let World { root, .. } = world();
        let state =
            std::fs::canonicalize(tempfile::tempdir_in(root.join("tmp")).unwrap().keep()).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        for task in tasks {
            let work = state.join(format!("work-{task}"));
            std::fs::create_dir_all(&work).unwrap();
            let conversation = format!("conv-{task}");
            std::fs::write(work.join(".fake-conversation"), &conversation).unwrap();
            std::fs::write(work.join(&conversation), "[]").unwrap();
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("queued"),
                ..Default::default()
            })
            .unwrap();
            w.conn()
                .execute(
                    "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'spawn-' || ?1,
                             'document', 'fake', 'the brief of ' || ?1, ?2)",
                    params![task, work.to_string_lossy()],
                )
                .unwrap();
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let local = Local::new();
        let door = Door::new(w, Arc::new(local.clone()), "fake".into());
        let stop = Arc::new(AtomicBool::new(false));
        let daemon = {
            let (dir, local, flag) = (state.clone(), local.clone(), Arc::clone(&stop));
            Some(std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(local.clone()), flag)
            }))
        };
        Org {
            rec: Records { state },
            _end_all: EndAll(local.clone()),
            local,
            door,
            secretary,
            person,
            stop,
            daemon,
        }
    }

    fn status(&self, task: &str) -> String {
        self.rec
            .db()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

    /// The number of launches of `task`, and whether the newest is verified.
    fn launches(&self, task: &str) -> (i64, bool) {
        self.rec
            .db()
            .query_row(
                "SELECT count(*), coalesce(max(CASE WHEN l.id = (SELECT max(id) FROM run_launch
                           WHERE run_id = r.id) THEN l.stage = 'verified' END), 0)
                 FROM run_launch l JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn terminals(&self, task: &str) -> Vec<Terminal> {
        self.local
            .list()
            .unwrap()
            .into_iter()
            .filter(|t| t.alive && t.tags.get("makiba.task_id").map(String::as_str) == Some(task))
            .collect()
    }

    /// `task` is at work on launch `n`, verified, and its terminal has said `idle` since.
    fn at_work_and_idle(&self, task: &str, n: i64) {
        let ok = wait_for(WAIT, || {
            self.status(task) == "in_use"
                && self.launches(task) == (n, true)
                && self
                    .rec
                    .db()
                    .query_row(
                        "SELECT count(*) FROM events e WHERE e.kind = 'terminal_status'
                           AND json_extract(e.payload_json, '$.state') = 'idle'
                           AND json_extract(e.payload_json, '$.spawn_id') = (SELECT l.spawn_id
                               FROM run_launch l WHERE l.run_id = e.run_id
                               ORDER BY l.id DESC LIMIT 1)
                           AND e.run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                        [task],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    >= 1
        });
        assert!(
            ok,
            "{task} not at work and idle on launch {n}: {} {:?}",
            self.status(task),
            self.launches(task)
        );
    }

    fn holds(&self, task: &str, p: &Path) -> bool {
        allow_read(&self.rec.state, task)
            .iter()
            .any(|a| p.starts_with(a))
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.daemon.take() {
            let _ = t.join();
        }
    }
}

/// A refused read outside every list makes one entry for the person and opens nothing; the
/// secretary's yes and a typed yes are refused; the person's yes adds it, and the worker comes
/// back on a launch whose settings hold it. Another run launched before the yes is relaunched once
/// when it reports the same path.
#[test]
fn a_refused_read_waits_for_the_persons_yes_and_the_worker_is_relaunched() {
    let World { home, .. } = world();
    let org = Org::new(&["q1", "q2"]);
    let corpus = home.join("data/corpus");
    let path = "~/data/corpus";
    org.at_work_and_idle("q1", 1);
    org.at_work_and_idle("q2", 1);
    assert!(
        !org.holds("q1", &corpus),
        "q1 reads the corpus before any yes"
    );

    report(&org.door, &org.rec, "q1", path).unwrap();
    assert_eq!(org.rec.outcomes("q1", path), vec!["asked".to_string()]);
    let entries = org.rec.entries("q1", path);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].1, "escalated");
    let entry = entries[0].0;
    assert!(
        org.rec.read_paths().is_empty(),
        "{:?}",
        org.rec.read_paths()
    );
    assert!(org.rec.events("read_path_added").is_empty());
    assert!(
        !org.rec.owes_stop("q1"),
        "a report put to the person owes no stop"
    );

    // Nobody but the person, and never typed.
    let r = answer(
        &org.door,
        &org.secretary,
        json!({"id": entry, "answer": "yes"}),
    );
    assert!(r.is_err(), "the secretary's yes was taken: {r:?}");
    let r = answer(
        &org.door,
        &org.person,
        json!({"id": entry, "answer": "yes", "typed": true}),
    );
    assert!(r.is_err(), "a typed yes was taken: {r:?}");
    // A second report of the same path asks nothing more.
    report(&org.door, &org.rec, "q1", path).unwrap();
    assert_eq!(org.rec.entries("q1", path).len(), 1);
    assert!(org.rec.read_paths().is_empty());
    assert!(org.rec.events("read_path_added").is_empty());
    assert!(
        !org.holds("q1", &corpus),
        "q1 reads the corpus before the yes"
    );
    // The worker waits on the person: its run lets its terminal go (tests/belt_park.rs).
    assert!(
        wait_for(WAIT, || org.status("q1") == "parked"),
        "q1 was not parked while its entry waits: {} {:?}",
        org.status("q1"),
        org.launches("q1")
    );

    answer(
        &org.door,
        &org.person,
        json!({"id": entry, "answer": "yes"}),
    )
    .unwrap_or_else(|e| panic!("the person's yes was refused: {e:?}"));
    assert_eq!(org.rec.read_paths(), vec![path.to_string()]);
    let added = org.rec.events("read_path_added");
    assert_eq!(added.len(), 1, "{added:?}");
    assert_eq!(added[0]["task_id"], json!("q1"), "{added:?}");
    assert_eq!(added[0]["path"], json!(path), "{added:?}");
    assert_eq!(added[0]["pending_id"], json!(entry), "{added:?}");

    // q1 comes back on a new launch whose settings hold the path.
    org.at_work_and_idle("q1", 2);
    assert!(
        org.holds("q1", &corpus),
        "{:?}",
        allow_read(&org.rec.state, "q1")
    );
    assert_eq!(org.terminals("q1").len(), 1);
    report(&org.door, &org.rec, "q1", path).unwrap();
    assert_eq!(
        org.rec.outcomes("q1", path).last().map(String::as_str),
        Some("listed")
    );

    // q2, launched before the yes, is relaunched once when it reports the same path.
    assert!(
        !org.holds("q2", &corpus),
        "q2's first launch reads the corpus"
    );
    report(&org.door, &org.rec, "q2", path).unwrap();
    assert_eq!(org.rec.outcomes("q2", path), vec!["stale".to_string()]);
    assert!(org.rec.entries("q2", path).is_empty());
    assert!(
        !org.rec.owes_stop("q2"),
        "a report makibad relaunches owes no stop"
    );
    assert_eq!(org.rec.read_paths(), vec![path.to_string()]);
    assert_eq!(org.rec.events("read_path_added").len(), 1);
    org.at_work_and_idle("q2", 2);
    assert!(
        org.holds("q2", &corpus),
        "{:?}",
        allow_read(&org.rec.state, "q2")
    );
    report(&org.door, &org.rec, "q2", path).unwrap();
    assert_eq!(
        org.rec.outcomes("q2", path),
        vec!["stale".to_string(), "listed".to_string()]
    );
    std::thread::sleep(Duration::from_millis(PARK_AFTER_MS * 4));
    assert_eq!(org.launches("q2").0, 2, "q2 was relaunched more than once");

    // Each launch's read lists read as the hook applies them: the corpus, never `~/.ssh`.
    let lists = Lists::of(&settings(&org.rec.state, "q2"), home);
    assert!(lists.may_read(&corpus.join("a")));
    assert!(!lists.may_read(&home.join(".ssh/id_ed25519")));
    assert!(read_scope::crossing("~/data/corpus", home).is_none());
}
