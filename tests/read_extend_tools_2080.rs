//! Issue 2080 (slice 2 of #2043): a refused read inside a tool place is added by makibad itself.
//!
//! - A worker's blocked report names a refused read whose resolved path lies inside a place that
//!   `read_scope::places` keeps for a `read_scope::TOOLS` entry: makibad adds that place, as its
//!   own spelling, to the project's `read_paths` (`read_path_added`, actor makibad, no pending
//!   entry), records the outcome `added` (`read_refused`), and the worker is relaunched with it.
//!   The secretary owes no stop for it.
//! - A split bin folder keeps only its plain files: the place added is the file, and the
//!   credential-named entry beside it stays unreadable in the relaunched settings.
//! - Nothing that crosses a line (`/mnt`, `~/.ssh`, `~/.aws`, `~/.docker`, a credential file inside
//!   a tool place) is added, and a tool place that is a link to home is never added.
//! - Once per run and place: another run of the project is relaunched once (`stale`, with the
//!   place); a report from that run of another file in the place after its relaunch is refused.
//!
//! One home and one set of makiba folders per test process (`world`), set before any test reads
//! the environment. The relaunch case runs `makibad` in this process on `Local` with the test
//! agent (as tests/read_extend_2043.rs); the others use a door alone, with each run's settings
//! file written as `prepare` writes its read lists.

mod common;

use common::local::Local;
use common::makibad;
use makiba::agents::read_scope::{Lists, MOUNT_ROOT};
use makiba::base::Base;
use makiba::base::stub::Stub;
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

/// The tool place the cargo cases report into, and its spelling.
const REGISTRY: &str = "~/.cargo/registry";

struct World {
    root: PathBuf,
    home: PathBuf,
}

/// Make the home and makiba's folders once and point the environment at them, before any test
/// reads it (every test calls this first). The home holds a cargo registry (a tool place kept
/// whole), a yarn bin folder holding a credential-named file (a split bin folder), the private
/// places, a credential file inside a tool place, and tool places that are links to home, `/mnt`
/// and the private places.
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
            ".cargo/registry/x",
            ".yarn/bin",
            ".ssh",
            ".aws",
            ".docker",
            ".npm",
            ".cache",
            "harmless",
            ".claude/shell-snapshots",
        ] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        for f in [
            ".cargo/registry/x/a.crate",
            ".cargo/registry/x/b.crate",
            ".cargo/registry/x/c.crate",
            ".yarn/bin/tool",
            ".yarn/bin/.npmrc",
            ".ssh/id_ed25519",
            ".aws/config",
            ".docker/config.json",
            ".npm/.npmrc",
            "harmless/h",
        ] {
            std::fs::write(home.join(f), "stand-in").unwrap();
        }
        for (link, to) in [
            (".cache/uv", home.clone()),
            (".cache/deno", PathBuf::from(MOUNT_ROOT)),
            (".cache/pre-commit", home.join(".ssh")),
            (".cache/puppeteer", home.join(".aws")),
            (".cache/ms-playwright", home.join(".docker")),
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

fn settings(state: &Path, task: &str) -> Value {
    let file = state.join("settings").join(format!("{task}.json"));
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    serde_json::from_str(&text).unwrap()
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

    /// The (actor, payload) of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<(Option<String>, Value)> {
        let c = self.db();
        let mut q = c
            .prepare("SELECT actor, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })
        .unwrap()
        .map(|r| {
            let (actor, p) = r.unwrap();
            (
                actor,
                serde_json::from_str(&p.unwrap_or_default()).unwrap_or(Value::Null),
            )
        })
        .collect()
    }

    /// The `read_refused` payloads of `task` and `path`, oldest first.
    fn refused(&self, task: &str, path: &str) -> Vec<Value> {
        self.events("read_refused")
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| v["task_id"] == json!(task) && v["path"] == json!(path))
            .collect()
    }

    /// The outcomes `read_refused` recorded for `task` and `path`, oldest first.
    fn outcomes(&self, task: &str, path: &str) -> Vec<String> {
        self.refused(task, path)
            .iter()
            .map(|v| v["outcome"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The newest `read_paths` value of project p, as `config_set` keeps it.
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

    /// The number of pending entries of the run of `task`.
    fn entries(&self, task: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT count(*) FROM pending p JOIN runs r ON r.id = p.run_id WHERE r.task_id = ?1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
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

// ---- a door alone, with the run's settings written as `prepare` writes its read lists ---------

struct DoorOrg {
    _tmp: tempfile::TempDir,
    rec: Records,
    door: Door,
}

impl DoorOrg {
    /// Runs `tasks` of project p at work, each with a settings file that denies home and `/mnt`
    /// and reopens its own folder.
    fn new(tasks: &[&str]) -> DoorOrg {
        let World { root, home } = world();
        let tmp = tempfile::tempdir_in(root.join("tmp")).unwrap();
        let state = std::fs::canonicalize(tmp.path()).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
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
                "denyRead": [home.to_string_lossy(), MOUNT_ROOT],
                "allowRead": [workplace.to_string_lossy()],
            }}});
            std::fs::write(
                state.join("settings").join(format!("{task}.json")),
                s.to_string(),
            )
            .unwrap();
        }
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        DoorOrg {
            _tmp: tmp,
            rec: Records { state },
            door,
        }
    }

    fn report(&self, task: &str, path: &str) -> Result<Value, (ErrorKind, String)> {
        report(&self.door, &self.rec, task, path)
    }
}

/// Nothing that crosses a line is added on the tool route: a link from a tool place into `/mnt`,
/// `~/.ssh`, `~/.aws` or `~/.docker`, and a credential file inside a tool place, are refused; a
/// tool place that is a link to home is never added (its path is put to the person as slice 1
/// does).
#[test]
fn nothing_crossing_is_added_on_the_tool_route() {
    world();
    let org = DoorOrg::new(&["c1"]);
    for path in [
        "~/.cache/deno/c",
        "~/.cache/pre-commit/id_ed25519",
        "~/.cache/puppeteer/config",
        "~/.cache/ms-playwright/config.json",
        "~/.npm/.npmrc",
    ] {
        org.report("c1", path)
            .unwrap_or_else(|e| panic!("the report naming {path} was not taken: {e:?}"));
        assert_eq!(
            org.rec.outcomes("c1", path),
            vec!["refused".to_string()],
            "{path}: {:?}",
            org.rec.events("read_refused")
        );
        assert_eq!(org.rec.entries("c1"), 0, "{path} made an entry");
        assert!(org.rec.read_paths().is_empty(), "{path} opened something");
        assert!(org.rec.events("read_path_added").is_empty(), "{path}");
        assert!(
            org.rec.owes_stop("c1"),
            "a refused read of {path} must still ask the secretary"
        );
    }

    let path = "~/.cache/uv/harmless";
    org.report("c1", path).unwrap();
    assert_eq!(
        org.rec.outcomes("c1", path),
        vec!["asked".to_string()],
        "{:?}",
        org.rec.events("read_refused")
    );
    assert!(
        org.rec.read_paths().is_empty(),
        "{:?}",
        org.rec.read_paths()
    );
    assert!(org.rec.events("read_path_added").is_empty());
}

/// A place makibad added relaunches another run of the project once: that run's report is
/// `stale` with the place, and after a relaunch that did not take effect, a report of another
/// file in the same place is refused.
#[test]
fn a_place_relaunches_a_run_once() {
    world();
    let org = DoorOrg::new(&["d1", "d2"]);
    let a = "~/.cargo/registry/x/a.crate";
    org.report("d1", a).unwrap();
    assert_eq!(org.rec.outcomes("d1", a), vec!["added".to_string()]);
    assert_eq!(org.rec.read_paths(), vec![REGISTRY.to_string()]);
    assert_eq!(org.rec.entries("d1"), 0);

    let b = "~/.cargo/registry/x/b.crate";
    org.report("d2", b).unwrap();
    let stale = org.rec.refused("d2", b);
    assert_eq!(stale.len(), 1, "{stale:?}");
    assert_eq!(stale[0]["outcome"], json!("stale"), "{stale:?}");
    assert_eq!(stale[0]["place"], json!(REGISTRY), "{stale:?}");
    assert_eq!(org.rec.entries("d2"), 0);
    assert!(
        !org.rec.owes_stop("d2"),
        "a report makibad relaunches owes no stop"
    );
    assert_eq!(
        makiba::daemon::read_extend::relaunch_cause(&org.rec.db(), "d2").unwrap(),
        Some(REGISTRY.to_string()),
        "the woken worker is told the place"
    );

    // A relaunch of d2 that did not take effect: a new spawn, its settings unchanged.
    let w = StateWriter::open(&org.rec.state.join("state.db")).unwrap();
    w.append_event(&NewEvent {
        kind: "worker_spawned",
        actor: Some("makibad"),
        payload: Some(&json!({"task_id": "d2", "spawn_id": "s-d2-2"})),
        run_task_id: Some("d2"),
        ..Default::default()
    })
    .unwrap();
    drop(w);
    let c = "~/.cargo/registry/x/c.crate";
    org.report("d2", c).unwrap();
    assert_eq!(
        org.rec.outcomes("d2", c),
        vec!["refused".to_string()],
        "{:?}",
        org.rec.events("read_refused")
    );
    assert_eq!(org.rec.events("read_path_added").len(), 1);
    assert_eq!(org.rec.read_paths(), vec![REGISTRY.to_string()]);
}

// ---- makibad in this process (as tests/read_extend_2043.rs) -----------------------------------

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
    _end_all: EndAll,
    door: Door,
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
            _end_all: EndAll(local),
            door,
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

/// A refused read inside a tool place is added by makibad itself, with a record and no pending
/// entry, and the worker comes back on a launch whose settings hold the place. A place kept whole
/// (the cargo registry) is readable as a whole; a split bin folder is added as the plain file
/// reported, and its credential-named entry stays unreadable.
#[test]
fn a_refused_read_inside_a_tool_place_is_added_and_the_worker_relaunched() {
    let World { home, .. } = world();
    let org = Org::new(&["q1", "q2"]);
    org.at_work_and_idle("q1", 1);
    org.at_work_and_idle("q2", 1);
    let crate_a = home.join(".cargo/registry/x/a.crate");
    let tool = home.join(".yarn/bin/tool");
    let npmrc = home.join(".yarn/bin/.npmrc");
    assert!(!org.holds("q1", &crate_a), "q1 reads the registry already");
    assert!(!org.holds("q2", &tool), "q2 reads the yarn bin already");

    // The cargo registry: a tool place kept whole.
    let a = "~/.cargo/registry/x/a.crate";
    report(&org.door, &org.rec, "q1", a).unwrap();
    assert_eq!(
        org.rec.outcomes("q1", a),
        vec!["added".to_string()],
        "{:?}",
        org.rec.events("read_refused")
    );
    assert_eq!(org.rec.refused("q1", a)[0]["place"], json!(REGISTRY));
    assert_eq!(org.rec.entries("q1"), 0, "an entry was made");
    assert_eq!(org.rec.read_paths(), vec![REGISTRY.to_string()]);
    let added = org.rec.events("read_path_added");
    assert_eq!(added.len(), 1, "{added:?}");
    assert_eq!(added[0].0.as_deref(), Some("makibad"), "{added:?}");
    assert_eq!(added[0].1["task_id"], json!("q1"), "{added:?}");
    assert_eq!(added[0].1["path"], json!(REGISTRY), "{added:?}");
    assert!(added[0].1.get("pending_id").is_none(), "{added:?}");
    assert!(
        !org.rec.owes_stop("q1"),
        "a report makibad added a place for owes no stop"
    );

    // The yarn bin: split, so the place is the plain file reported.
    let t = "~/.yarn/bin/tool";
    report(&org.door, &org.rec, "q2", t).unwrap();
    assert_eq!(
        org.rec.outcomes("q2", t),
        vec!["added".to_string()],
        "{:?}",
        org.rec.events("read_refused")
    );
    assert_eq!(org.rec.entries("q2"), 0, "an entry was made");
    assert_eq!(
        org.rec.read_paths(),
        vec![REGISTRY.to_string(), t.to_string()]
    );
    let added = org.rec.events("read_path_added");
    assert_eq!(added.len(), 2, "{added:?}");
    assert_eq!(added[1].0.as_deref(), Some("makibad"), "{added:?}");
    assert_eq!(added[1].1["path"], json!(t), "{added:?}");

    // Both come back on a new launch whose settings hold the place.
    org.at_work_and_idle("q1", 2);
    org.at_work_and_idle("q2", 2);
    let lists = Lists::of(&settings(&org.rec.state, "q1"), home);
    assert!(
        lists.may_read(&crate_a),
        "{:?}",
        allow_read(&org.rec.state, "q1")
    );
    assert!(lists.may_read(&home.join(".cargo/registry/x/b.crate")));
    assert!(!lists.may_read(&home.join(".ssh/id_ed25519")));
    let lists = Lists::of(&settings(&org.rec.state, "q2"), home);
    assert!(
        lists.may_read(&tool),
        "{:?}",
        allow_read(&org.rec.state, "q2")
    );
    assert!(
        !lists.may_read(&npmrc),
        "the credential-named file beside the tool is readable: {:?}",
        allow_read(&org.rec.state, "q2")
    );

    // A report of another file of the place, on the new launch, changes nothing.
    let b = "~/.cargo/registry/x/b.crate";
    report(&org.door, &org.rec, "q1", b).unwrap();
    assert_eq!(org.rec.outcomes("q1", b), vec!["listed".to_string()]);
    assert_eq!(org.rec.events("read_path_added").len(), 2);
    std::thread::sleep(Duration::from_millis(PARK_AFTER_MS * 4));
    assert_eq!(org.launches("q1").0, 2, "q1 was relaunched more than once");
}
