//! Issue 2139: the secretary hands a task a file it prepared without widening any read list.
//!
//! - The secretary's `transfer` names a file under its folder (`<state>/secretary`) and a task;
//!   makibad opens it without following a link and without blocking, refuses anything but a
//!   regular file of at most 16 MiB, holds a copy of its bytes and puts one pending entry to the
//!   person; nothing is copied yet and `read_paths` stays as it was.
//! - Only the person's own yes copies it (the secretary's, a worker's and a typed one are
//!   refused), into the task's `.makiba-keep/transferred/<name>`, through no link; the worker is
//!   told, and a parked run of a range is woken. A no or a withdrawal removes the held copy.
//! - The read surface carries what the entry copies in fields of their own (`pending[].transfer`)
//!   and words it in the conversation language (`own.transfer.*`).
//! - The launch makibad prepared for the task lets its worker read the copy; another run's does
//!   not.
//!
//! One home per test process (`world`), set before any test reads the environment; the state
//! folder and the workplaces lie under it, as `~/.local/state/makiba` and `~/makiba-workers` do.
//! The first test runs `makibad` in this process on `Local` with the test agent (as
//! tests/read_extend_2043.rs); the others use a door alone.

mod common;

use common::local::Local;
use common::makibad;
use makiba::agents::read_scope::Lists;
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
const KEEP: &str = ".makiba-keep";
const BYTES: &[u8] = b"{\"issues\": [1, 2, 3]}\n";

struct World {
    home: PathBuf,
}

/// Make the home and makiba's folders once and point the environment at them, before any test
/// reads it (every test calls this first).
fn world() -> &'static World {
    static WORLD: OnceLock<World> = OnceLock::new();
    WORLD.get_or_init(|| {
        makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in ["tmp", "share", "docs", "repos"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for d in [".ssh", ".local/state", "makiba-workers", "elsewhere"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::fs::write(home.join(".ssh/id_ed25519"), "stand-in key").unwrap();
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
            std::env::set_var("MAKIBA_WORKERS_DIR", home.join("makiba-workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("TMPDIR", root.join("tmp"));
        }
        World { home }
    })
}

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

/// A new state folder under home, with its secretary's folder.
fn new_state() -> PathBuf {
    let World { home, .. } = world();
    let state = std::fs::canonicalize(
        tempfile::tempdir_in(home.join(".local/state"))
            .unwrap()
            .keep(),
    )
    .unwrap();
    std::fs::create_dir_all(state.join("secretary/notes")).unwrap();
    state
}

/// A new workplace of `task` under home, with its kept folder made as `run_repo::keep` makes it.
fn new_workplace(task: &str) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    let World { home, .. } = world();
    let base = tempfile::tempdir_in(home.join("makiba-workers"))
        .unwrap()
        .keep();
    let work = std::fs::canonicalize(base)
        .unwrap()
        .join(format!("work-{task}"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::DirBuilder::new()
        // not an executable: the kept folder (0700), as `run_repo::keep` makes it
        .mode(0o700)
        .create(work.join(KEEP))
        .unwrap();
    work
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

    /// (id, status) of the transfer entries of `task`, oldest first.
    fn entries(&self, task: &str) -> Vec<(i64, String)> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT p.id, p.status FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 AND json_valid(p.context_json)
                   AND json_extract(p.context_json, '$.stop_line') = 'transfer' ORDER BY p.id",
            )
            .unwrap();
        q.query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The newest `read_paths` value of project p, if any was set.
    fn read_paths(&self) -> Option<String> {
        self.db()
            .query_row(
                "SELECT json_extract(payload_json, '$.value') FROM events WHERE kind = 'config_set'
                   AND json_extract(payload_json, '$.key') = 'read_paths'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(None)
    }

    /// The bodies of the messages makibad sent to the worker of `task`.
    fn told(&self, task: &str) -> Vec<String> {
        let c = self.db();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([format!("w-{task}")], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The staged folder of entry `id`.
    fn staged(&self, id: i64) -> PathBuf {
        self.state.join("transfers").join(id.to_string())
    }

    fn run_id(&self, task: &str) -> i64 {
        self.db()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap()
    }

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

    /// Set the conversation language as `config set` records it.
    fn language(&self, value: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({"project": "", "key": "conversation_language", "value": value})),
            ..Default::default()
        })
        .unwrap();
    }
}

fn call(door: &Door, key: &str, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
    door.handle(Some(key), verb, args, None, true)
        .map_err(|e| (e.kind, e.message))
}

/// The `pending[]` row of entry `id`, as the door's `status` reads it.
fn row(door: &Door, key: &str, id: i64) -> Value {
    let status = call(door, key, "status", json!({})).unwrap();
    status["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == json!(id))
        .unwrap_or_else(|| panic!("entry {id} is not listed: {status}"))
        .clone()
}

fn settings(state: &Path, task: &str) -> Value {
    let file = state.join("settings").join(format!("{task}.json"));
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    serde_json::from_str(&text).unwrap()
}

// ---- makibad in this process -----------------------------------------------------------------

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
    secretary: String,
    person: String,
    work: Vec<PathBuf>,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// Queued document runs `tasks` of project p, each in its own workplace under home.
    fn new(tasks: &[&str]) -> Org {
        let state = new_state();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        let mut work = Vec::new();
        for task in tasks {
            let place = new_workplace(task);
            let conversation = format!("conv-{task}");
            std::fs::write(place.join(".fake-conversation"), &conversation).unwrap();
            std::fs::write(place.join(&conversation), "[]").unwrap();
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
                    params![task, place.to_string_lossy()],
                )
                .unwrap();
            work.push(place);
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
            door,
            secretary,
            person,
            work,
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

    fn verified(&self, task: &str) -> bool {
        self.rec
            .db()
            .query_row(
                "SELECT count(*) FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 AND l.stage = 'verified'",
                [task],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            >= 1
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

/// The secretary's transfer makes one entry for the person and copies nothing; the read surface
/// names the file, its size and its task, in English and in Japanese; only the person's own yes
/// copies the held bytes into the task's kept folder, which the task's launch lets its worker
/// read and another run's does not; no read list changes.
#[test]
fn the_persons_yes_copies_a_held_file_into_one_runs_kept_folder() {
    let World { home, .. } = world();
    let org = Org::new(&["q1", "q2"]);
    for task in ["q1", "q2"] {
        assert!(
            wait_for(WAIT, || org.status(task) == "in_use" && org.verified(task)),
            "{task} not at work: {}",
            org.status(task)
        );
    }
    let source = org.rec.state.join("secretary/notes/big.json");
    std::fs::write(&source, BYTES).unwrap();

    let asked = call(
        &org.door,
        &org.secretary,
        "transfer",
        json!({"task": "q1", "file": "notes/big.json", "reason": "the inventory it reads"}),
    )
    .unwrap_or_else(|e| panic!("the transfer was refused: {e:?}"));
    let entries = org.rec.entries("q1");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].1, "escalated");
    let id = entries[0].0;
    assert_eq!(asked["pending_id"], json!(id), "{asked}");
    let at = org.rec.events("transfer_asked");
    assert_eq!(at.len(), 1, "{at:?}");
    assert_eq!(at[0]["pending_id"], json!(id));
    let copy = org.work[0].join(KEEP).join("transferred/big.json");
    assert!(!copy.exists(), "copied before any yes");
    assert!(org.rec.events("file_transferred").is_empty());
    assert_eq!(org.rec.read_paths(), None, "a read list changed");

    // The read surface: fields of their own, and words in the conversation language.
    let p = row(&org.door, &org.secretary, id);
    let size = BYTES.len() as u64;
    assert_eq!(p["transfer"]["task"], json!("q1"), "{p}");
    assert_eq!(p["transfer"]["name"], json!("big.json"), "{p}");
    assert_eq!(p["transfer"]["size"], json!(size), "{p}");
    assert_eq!(
        p["transfer"]["sha256"].as_str().map(str::len),
        Some(64),
        "{p}"
    );
    org.rec.language("en");
    let en = row(&org.door, &org.secretary, id)["plain"]["question"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    for part in ["big.json", &size.to_string(), "q1", "copy"] {
        assert!(en.contains(part), "{part} not in {en:?}");
    }
    org.rec.language("ja");
    let ja = row(&org.door, &org.secretary, id)["plain"]["question"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    for part in [
        "big.json",
        &size.to_string(),
        "q1",
        "\u{30b3}\u{30d4}\u{30fc}",
    ] {
        assert!(ja.contains(part), "{part} not in {ja:?}");
    }
    assert_ne!(ja, en);

    // Nobody but the person, and never typed.
    let worker = org.rec.worker_key("q1");
    for (who, key, typed) in [
        ("the secretary", &org.secretary, false),
        ("a worker", &worker, false),
        ("the person, typed", &org.person, true),
    ] {
        let r = call(
            &org.door,
            key,
            "answer",
            json!({"id": id, "answer": "yes", "typed": typed}),
        );
        assert!(r.is_err(), "{who}'s yes was taken: {r:?}");
        assert!(!copy.exists(), "{who}'s yes copied the file");
    }
    assert_eq!(org.rec.entries("q1"), vec![(id, "escalated".to_string())]);

    call(
        &org.door,
        &org.person,
        "answer",
        json!({"id": id, "answer": "yes"}),
    )
    .unwrap_or_else(|e| panic!("the person's yes was refused: {e:?}"));
    assert_eq!(std::fs::read(&copy).unwrap(), BYTES);
    let done = org.rec.events("file_transferred");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["pending_id"], json!(id));
    assert!(!org.rec.staged(id).exists(), "the held copy stayed");
    assert_eq!(org.rec.read_paths(), None, "a read list changed");
    assert!(
        org.rec
            .told("q1")
            .iter()
            .any(|b| b.contains("big.json") && b.contains("transferred")),
        "{:?}",
        org.rec.told("q1")
    );

    // The launches makibad prepared: q1 reads the copy, q2 does not; neither reads the held copies
    // or the secretary's folder.
    let q1 = Lists::of(&settings(&org.rec.state, "q1"), home);
    let q2 = Lists::of(&settings(&org.rec.state, "q2"), home);
    assert!(q1.may_read(&copy), "q1's worker cannot read its copy");
    assert!(!q2.may_read(&copy), "q2's worker reads q1's copy");
    for lists in [&q1, &q2] {
        assert!(!lists.may_read(&org.rec.staged(id).join("big.json")));
        assert!(!lists.may_read(&org.rec.state.join("transfers")));
        assert!(!lists.may_read(&source));
    }
}

// ---- a door alone --------------------------------------------------------------------------------

struct DoorOrg {
    rec: Records,
    door: Door,
    secretary: String,
    person: String,
    work: PathBuf,
}

impl DoorOrg {
    /// Run `task` of project p at work in a workplace under home; with `range`, it belongs to an
    /// active range and is parked.
    fn new(task: &str, range: bool) -> DoorOrg {
        let state = new_state();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            title: Some("T"),
            status: Some(if range { "parked" } else { "in_use" }),
            ..Default::default()
        })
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
            w.conn()
                .execute(
                    "UPDATE runs SET range_id = (SELECT max(id) FROM ranges) WHERE task_id = ?1",
                    [task],
                )
                .unwrap();
        }
        let work = new_workplace(task);
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                         conversation_id, kind)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's-' || ?1, 'fake', 'b',
                         ?2, 'verified', 'c-' || ?1, 'document')",
                params![task, work.to_string_lossy()],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        DoorOrg {
            rec: Records { state },
            door,
            secretary,
            person,
            work,
        }
    }

    fn transfer(&self, task: &str, file: &str) -> Result<Value, (ErrorKind, String)> {
        call(
            &self.door,
            &self.secretary,
            "transfer",
            json!({"task": task, "file": file, "reason": "the task reads it"}),
        )
    }

    fn yes(&self, id: i64) -> Result<Value, (ErrorKind, String)> {
        call(
            &self.door,
            &self.person,
            "answer",
            json!({"id": id, "answer": "yes"}),
        )
    }

    fn write(&self, rel: &str, bytes: &[u8]) {
        let path = self.rec.state.join("secretary").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn copy(&self, name: &str) -> PathBuf {
        self.work.join(KEEP).join("transferred").join(name)
    }

    /// Nothing was asked and nothing is held.
    fn nothing_asked(&self, what: &str) {
        assert!(self.rec.entries("t").is_empty(), "{what} made an entry");
        assert!(
            self.rec.events("transfer_asked").is_empty(),
            "{what} was recorded"
        );
        let held = self.rec.state.join("transfers");
        let any = std::fs::read_dir(&held)
            .map(|d| d.count() > 0)
            .unwrap_or(false);
        assert!(!any, "{what} left a held copy");
    }
}

/// A file through a link, outside the secretary's folder, not a regular file (a FIFO does not
/// hold the door), missing, over 16 MiB, or for no task, is refused at the ask with no entry and
/// nothing held.
#[test]
fn what_is_not_a_plain_file_of_the_secretarys_is_refused_at_the_ask() {
    let World { home, .. } = world();
    let org = DoorOrg::new("t", false);
    let secretary = org.rec.state.join("secretary");
    std::os::unix::fs::symlink(home.join(".ssh/id_ed25519"), secretary.join("notes/link")).unwrap();
    std::os::unix::fs::symlink(home.join(".ssh"), secretary.join("ssh")).unwrap();
    std::fs::write(home.join("elsewhere/x.txt"), "outside").unwrap();
    let fifo =
        std::ffi::CString::new(secretary.join("notes/pipe").to_string_lossy().as_bytes()).unwrap();
    // SAFETY: a valid C string naming a path in the test's own folder.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let big = std::fs::File::create(secretary.join("notes/big.bin")).unwrap();
    big.set_len((16 << 20) + 1).unwrap();
    drop(big);
    org.write("notes/ok.txt", BYTES);
    let outside = home.join("elsewhere/x.txt").to_string_lossy().into_owned();
    for (task, file) in [
        ("t", "notes/link"),
        ("t", "ssh/id_ed25519"),
        ("t", "notes/../../secretary/notes/ok.txt"),
        ("t", "../secretary/notes/ok.txt"),
        ("t", outside.as_str()),
        ("t", "notes/pipe"),
        ("t", "notes/none.txt"),
        ("t", "notes/big.bin"),
        ("nobody", "notes/ok.txt"),
    ] {
        let r = org.transfer(task, file);
        assert!(
            matches!(r, Err((ErrorKind::Conflict, _))),
            "{task} {file}: not refused: {r:?}"
        );
        org.nothing_asked(file);
    }
    // The absolute spelling of a file under the folder is taken.
    let absolute = secretary
        .join("notes/ok.txt")
        .to_string_lossy()
        .into_owned();
    org.transfer("t", &absolute)
        .unwrap_or_else(|e| panic!("{absolute} was refused: {e:?}"));
    assert_eq!(org.rec.entries("t").len(), 1);
}

/// At the yes nothing is written through a link the worker planted, nor for a launch other than
/// the one asked for, nor over a file of another content; a copy already in place with the held
/// sha256 (a yes given again after a failed commit) is recorded, whether or not the held copy is
/// still there; a no and a withdrawal remove the held copy and copy nothing.
#[test]
fn the_yes_writes_through_no_link_and_recovers_a_copy_in_place() {
    let World { home, .. } = world();

    // A kept folder replaced by a link.
    let org = DoorOrg::new("t", false);
    org.write("a.txt", BYTES);
    org.transfer("t", "a.txt").unwrap();
    let (id, _) = org.rec.entries("t")[0].clone();
    let target = tempfile::tempdir_in(home.join("elsewhere")).unwrap();
    std::fs::remove_dir(org.work.join(KEEP)).unwrap();
    std::os::unix::fs::symlink(target.path(), org.work.join(KEEP)).unwrap();
    let r = org.yes(id);
    assert!(matches!(r, Err((ErrorKind::Conflict, _))), "{r:?}");
    assert!(
        !target.path().join("transferred").exists(),
        "written through the link"
    );
    assert!(org.rec.events("file_transferred").is_empty());
    assert_eq!(org.rec.entries("t"), vec![(id, "escalated".to_string())]);
    assert!(
        org.rec.staged(id).exists(),
        "the held copy went with a refused yes"
    );

    // A launch after the ask.
    let org = DoorOrg::new("t", false);
    org.write("a.txt", BYTES);
    org.transfer("t", "a.txt").unwrap();
    let (id, _) = org.rec.entries("t")[0].clone();
    {
        let w = StateWriter::open(&org.rec.state.join("state.db")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, kind)
                 SELECT run_id, 's-again', agent, brief, worktree, 'verified', kind
                 FROM run_launch ORDER BY id DESC LIMIT 1",
                [],
            )
            .unwrap();
    }
    let r = org.yes(id);
    assert!(matches!(r, Err((ErrorKind::Conflict, _))), "{r:?}");
    assert!(!org.copy("a.txt").exists());

    // Another content under the same name is never replaced.
    let org = DoorOrg::new("t", false);
    org.write("a.txt", BYTES);
    org.transfer("t", "a.txt").unwrap();
    let (first, _) = org.rec.entries("t")[0].clone();
    org.yes(first).unwrap();
    assert_eq!(std::fs::read(org.copy("a.txt")).unwrap(), BYTES);
    org.write("a.txt", b"other bytes");
    org.transfer("t", "a.txt").unwrap();
    let (second, _) = org.rec.entries("t")[1].clone();
    let r = org.yes(second);
    assert!(matches!(r, Err((ErrorKind::Conflict, _))), "{r:?}");
    assert_eq!(std::fs::read(org.copy("a.txt")).unwrap(), BYTES);
    assert_eq!(org.rec.events("file_transferred").len(), 1);

    // Recovery: the copy in place with the held sha256, the held copy still there or gone.
    for keep_held in [true, false] {
        let org = DoorOrg::new("t", false);
        org.write("r.txt", BYTES);
        org.transfer("t", "r.txt").unwrap();
        let (id, _) = org.rec.entries("t")[0].clone();
        std::fs::create_dir_all(org.copy("r.txt").parent().unwrap()).unwrap();
        std::fs::write(org.copy("r.txt"), BYTES).unwrap();
        if !keep_held {
            std::fs::remove_dir_all(org.rec.staged(id)).unwrap();
        }
        org.yes(id)
            .unwrap_or_else(|e| panic!("the yes given again was refused ({keep_held}): {e:?}"));
        let done = org.rec.events("file_transferred");
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!(done[0]["recovered"], json!(true), "{done:?}");
        assert_eq!(std::fs::read(org.copy("r.txt")).unwrap(), BYTES);
        assert!(!org.rec.staged(id).exists());
    }

    // A no, and a withdrawal.
    let org = DoorOrg::new("t", false);
    org.write("n.txt", BYTES);
    org.write("w.txt", BYTES);
    org.transfer("t", "n.txt").unwrap();
    org.transfer("t", "w.txt").unwrap();
    let ids: Vec<i64> = org.rec.entries("t").into_iter().map(|(i, _)| i).collect();
    assert_eq!(ids.len(), 2);
    assert!(org.rec.staged(ids[0]).exists() && org.rec.staged(ids[1]).exists());
    call(
        &org.door,
        &org.person,
        "answer",
        json!({"id": ids[0], "answer": "no"}),
    )
    .unwrap();
    call(
        &org.door,
        &org.secretary,
        "pending",
        json!({"action": "withdraw", "id": ids[1]}),
    )
    .unwrap();
    for id in &ids {
        assert!(
            !org.rec.staged(*id).exists(),
            "entry {id} kept its held copy"
        );
    }
    assert!(!org.copy("n.txt").exists() && !org.copy("w.txt").exists());
    assert!(org.rec.events("file_transferred").is_empty());

    // A request for a name that already waits answers that entry again.
    org.write("again.txt", BYTES);
    let one = org.transfer("t", "again.txt").unwrap();
    let two = org.transfer("t", "again.txt").unwrap();
    assert_eq!(one["pending_id"], two["pending_id"], "{one} {two}");
    assert_eq!(org.rec.events("transfer_asked").len(), 3);
}

/// A run of a range is asked through a belt stop, whose answer goes to the secretary: the person's
/// yes still copies the file, tells the worker and wakes the parked run.
#[test]
fn a_parked_run_of_a_range_is_woken_by_its_copy() {
    world();
    let org = DoorOrg::new("t", true);
    org.write("r.txt", BYTES);
    org.transfer("t", "r.txt").unwrap();
    let entries = org.rec.entries("t");
    assert_eq!(entries.len(), 1, "{entries:?}");
    let id = entries[0].0;
    let range: Option<i64> = org
        .rec
        .db()
        .query_row(
            "SELECT json_extract(context_json, '$.range_id') FROM pending WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(range.is_some(), "not a belt stop");
    org.yes(id)
        .unwrap_or_else(|e| panic!("the yes was refused: {e:?}"));
    assert_eq!(std::fs::read(org.copy("r.txt")).unwrap(), BYTES);
    let woken = org.rec.events("run_unparked");
    assert!(
        woken.iter().any(|e| e["reason"] == json!("transfer")),
        "{woken:?}"
    );
    assert!(
        org.rec.told("t").iter().any(|b| b.contains("r.txt")),
        "{:?}",
        org.rec.told("t")
    );
}
