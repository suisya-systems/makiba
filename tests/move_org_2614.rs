//! Issue 2614: `makiba move out <file>` and `makiba move in <file>` take the history in `state.db`
//! to another machine. Both machines are temporary folders with a made-up ledger; no `makibad`
//! and no base runs. The file is kept under the target folder, since `move out` refuses a
//! temporary folder, where an agent may write.

mod common;

use makiba::daemon::usage::Pass;
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::move_org;
use makiba::spec::ErrorKind;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Once;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const AT: &str = "2026-12-01T10:00:00.000Z";

/// A machine: a home with its state folder, and a folder no agent writes for the moved file.
struct Machine {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Machine {
    fn new() -> Machine {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config", "carried"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        Machine { _tmp: tmp, root }
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    fn db(&self) -> PathBuf {
        self.state().join("state.db")
    }

    /// Where the test puts the moved file: no agent writes there.
    fn file(&self) -> PathBuf {
        self.root.join("carried/moved.db")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(MAKIBA);
        c.args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("MAKIBA_STATE_DIR", self.state())
            .env("MAKIBA_KNOWLEDGE_DIR", self.root.join("knowledge"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null());
        c
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&ok(&self.cli(args))).unwrap()
    }

    fn moved(&self, action: &str, file: &Path) -> Output {
        self.cli(&["move", action, file.to_str().unwrap()])
    }

    fn metrics(&self) -> Value {
        self.json(&["metrics", "--json"])
    }

    fn holder_cost(&self, to: i64) -> Value {
        self.json(&[
            "holder-cost",
            "--from",
            "1",
            "--to",
            &to.to_string(),
            "--json",
        ])
    }

    fn usage(&self) -> Value {
        makiba::status_local::read(&self.db()).unwrap()["usage"].clone()
    }
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn ok(o: &Output) -> String {
    assert!(o.status.success(), "{}", text(o));
    String::from_utf8(o.stdout.clone()).unwrap()
}

/// The command refused as `kind`; what it said.
fn refused(o: &Output, kind: ErrorKind) -> String {
    let said = text(o);
    assert_eq!(o.status.code(), Some(kind.exit_code()), "{said}");
    said
}

/// The library asks for the base as the command does: here it is the stand-in.
fn stub_base() {
    static ONCE: Once = Once::new();
    // SAFETY: once, and no test of this file reads or writes the variable another way.
    ONCE.call_once(|| unsafe { std::env::set_var("MAKIBA_BASE", "stub") });
}

fn event(w: &StateWriter, kind: &str, task: Option<&str>, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        occurred_at: Some(AT),
        ..Default::default()
    })
    .unwrap()
}

fn one(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn read(db: &Path) -> Connection {
    Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// A finished run of `task` that landed, with one worker launch in `folder`.
fn landed(m: &Machine, w: &StateWriter, task: &str, pr: i64) -> PathBuf {
    let c = w.conn();
    c.execute(
        "INSERT INTO runs (task_id, project_id, pattern, title, status)
         VALUES (?1, 1, 'B', ?1, 'completed')",
        [task],
    )
    .unwrap();
    let run = c.last_insert_rowid();
    let folder = launch(m, w, Some(run), "worker", task, "verified");
    event(w, "delegate_sent", Some(task), json!({}));
    event(
        w,
        "command_received",
        Some(task),
        json!({"verb": "close", "actor": "person", "task_id": task}),
    );
    event(
        w,
        "pr_opened",
        Some(task),
        json!({"repo": "acme/widget", "pr": pr}),
    );
    event(
        w,
        "pr_merged",
        Some(task),
        json!({"repo": "acme/widget", "pr": pr, "title": "T", "merged_at": AT,
               "merge_commit": format!("{pr:0>40}"), "head_oid": format!("{pr:1>40}"),
               "task_id": task, "merged_by": "someone", "merged_via": "gate"}),
    );
    event(
        w,
        "run_closed",
        Some(task),
        json!({"task_id": task, "status": "completed", "reason": null, "limit": null}),
    );
    folder
}

fn launch(
    m: &Machine,
    w: &StateWriter,
    run: Option<i64>,
    role: &str,
    name: &str,
    stage: &str,
) -> PathBuf {
    let folder = m.root.join("work").join(name);
    fs::create_dir_all(&folder).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage)
             VALUES (?1, ?2, ?3, 'fake', 'b', ?4, ?5)",
            params![
                run,
                role,
                format!("spawn-{name}"),
                folder.display().to_string(),
                stage
            ],
        )
        .unwrap();
    folder
}

/// Write `n` model calls of `tokens` input tokens each into the session file `name` of `folder`.
fn session(folder: &Path, name: &str, n: usize, tokens: u64) {
    let dir = folder.join(".fake-usage");
    fs::create_dir_all(&dir).unwrap();
    let mut out = String::new();
    for i in 0..n {
        let id = format!("{}-{name}-{i}", folder.display());
        let line = json!({
            "type": "assistant", "isSidechain": false, "timestamp": AT,
            "message": {"id": id, "model": "m-one", "content": [], "usage": {
                "input_tokens": tokens, "output_tokens": 2,
                "cache_creation_input_tokens": 3, "cache_read_input_tokens": 4}},
        });
        out.push_str(&format!("{line}\n"));
    }
    fs::write(dir.join(name), out).unwrap();
}

/// The old machine, with nothing open: two landed runs, a stop and its answer, an entry waiting,
/// a key, a setting that names a path, a launch and a command under way. The writer is kept: while
/// it is open its writes stay in the WAL.
fn old() -> (Machine, StateWriter) {
    let m = Machine::new();
    let w = StateWriter::open(&m.db()).unwrap();
    w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
        .unwrap();
    session(&landed(&m, &w, "t1", 1), "s1.jsonl", 3, 10);
    session(&landed(&m, &w, "t2", 2), "s1.jsonl", 2, 100);
    let c = w.conn();
    for (status, answer) in [("answered", Some("yes")), ("escalated", None)] {
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status, answer)
             VALUES (1, 'question', 'q', '{}', ?1, ?2)",
            params![status, answer],
        )
        .unwrap();
        let id = c.last_insert_rowid();
        event(
            &w,
            "belt_stopped",
            Some("t1"),
            json!({"range_id": 1, "task_id": "t1", "line": "merge", "pending_id": id}),
        );
    }
    c.execute(
        "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('secretary', 'secretary', 'h')",
        [],
    )
    .unwrap();
    event(
        &w,
        "config_set",
        None,
        json!({"key": "notify_command", "value": "/opt/old-machine/tell --all"}),
    );
    launch(&m, &w, None, "curator", "curator", "planned");
    c.execute(
        "INSERT INTO commands (actor, verb) VALUES ('person', 'push')",
        [],
    )
    .unwrap();
    (m, w)
}

/// Every token read, as a `makibad` that ran long enough leaves it.
fn all_read(w: &StateWriter) {
    Pass::new().every_zero().run(w).unwrap();
}

fn newest(db: &Path) -> i64 {
    one(&read(db), "SELECT max(id) FROM events")
}

fn pending(db: &Path) -> Vec<(i64, String, String, Option<String>)> {
    read(db)
        .prepare("SELECT id, question, status, answer FROM pending ORDER BY id")
        .unwrap()
        .query_map([], |r| r.try_into())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The names in a folder, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    out.sort();
    out
}

/// Every file of a folder with its bytes, the lock files left out: a refused command may make
/// one, and it holds nothing.
fn bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
    names(dir)
        .into_iter()
        .filter(|n| !n.ends_with(".lock") && !n.ends_with("-shm") && dir.join(n).is_file())
        .map(|n| {
            let b = fs::read(dir.join(&n)).unwrap();
            (n, b)
        })
        .collect()
}

fn mode(p: &Path) -> u32 {
    fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// `old()` moved out: the machine and its file.
fn moved_out() -> (Machine, PathBuf) {
    let (m, w) = old();
    all_read(&w);
    ok(&m.moved("out", &m.file()));
    let file = m.file();
    (m, file)
}

#[test]
fn the_numbers_of_the_old_machine_are_those_of_the_new_one_and_the_old_ledger_is_only_read() {
    let (a, w) = old();
    all_read(&w);
    let last = newest(&a.db());
    let (metrics, cost, usage) = (a.metrics(), a.holder_cost(last), a.usage());
    assert_eq!(metrics["runs"]["dispatched"], 2);
    assert_eq!(metrics["stops"]["total"], 2);
    assert_eq!(cost["landed"].as_array().unwrap().len(), 2, "{cost}");
    assert_eq!(usage["tasks"].as_array().unwrap().len(), 2, "{usage}");
    // The writer is still open, so what it wrote is in the WAL.
    let before = bytes(&a.state());
    assert!(
        before
            .iter()
            .any(|(n, b)| n == "state.db-wal" && !b.is_empty())
    );

    let said = ok(&a.moved("out", &a.file()));
    assert_eq!(
        bytes(&a.state()),
        before,
        "the old ledger was written to: {said}"
    );
    assert_eq!(names(&a.root.join("carried")), ["moved.db"]);
    assert_eq!(mode(&a.file()), 0o600);
    // The setting is named, its value is not shown.
    assert!(said.contains("notify_command"), "{said}");
    assert!(!said.contains("/opt/old-machine"), "{said}");

    let b = Machine::new();
    let carried = fs::read(a.file()).unwrap();
    let said_in = ok(&b.moved("in", &a.file()));
    assert_eq!(fs::read(a.file()).unwrap(), carried);
    assert_eq!(mode(&b.db()), 0o600);
    assert!(
        !names(&b.state())
            .iter()
            .any(|n| n.starts_with("state.db.") || n.starts_with("state.db-"))
    );
    // Both print the same counts, and the new machine's folder of the secretary's memory.
    for line in ["events: ", "runs: 2", "pending entries: 2", "tokens: "] {
        let of = |s: &str| s.lines().find(|l| l.starts_with(line)).map(String::from);
        assert!(of(&said).is_some(), "no {line:?} in {said}");
        assert_eq!(of(&said), of(&said_in));
    }
    assert!(
        said_in.contains(b.state().join("memory").to_str().unwrap()),
        "{said_in}"
    );

    assert_eq!(b.metrics(), metrics);
    assert_eq!(b.holder_cost(last), cost);
    assert_eq!(b.usage()["tasks"], usage["tasks"]);

    // Work on the new machine: a period across the move counts both sides once.
    let w = StateWriter::open(&b.db()).unwrap();
    session(&landed(&b, &w, "t3", 3), "s1.jsonl", 1, 1000);
    all_read(&w);
    let across = b.metrics();
    assert_eq!(across["runs"]["dispatched"], 3);
    assert_eq!(across["runs"]["closed"]["total"], 3);
    assert_eq!(across["pull_requests"]["landed"], 3);
    let cost = b.holder_cost(newest(&b.db()));
    assert_eq!(cost["landed"].as_array().unwrap().len(), 3, "{cost}");
    let usage = b.usage();
    let input = |task: &str| {
        usage["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["task_id"] == task)
            .unwrap_or_else(|| panic!("no {task} in {usage}"))["input"]
            .clone()
    };
    assert_eq!(
        [input("t1"), input("t2"), input("t3")],
        [json!(30), json!(200), json!(1000)]
    );
}

#[test]
fn a_moved_ledger_holds_no_live_key_and_nothing_under_way_and_its_entries_as_they_were() {
    let (a, file) = moved_out();
    let waiting = pending(&a.db());
    let b = Machine::new();
    ok(&b.moved("in", &file));
    let c = read(&b.db());
    let none = |sql: &str| assert_eq!(one(&c, sql), 0, "{sql}");
    none("SELECT count(*) FROM agents WHERE revoked_at IS NULL");
    none("SELECT count(*) FROM commands WHERE status = 'accepted'");
    none("SELECT count(*) FROM run_launch WHERE stage NOT IN ('verified', 'failed')");
    none("SELECT count(*) FROM usage_folders WHERE settled_at IS NULL");
    assert_eq!(
        one(&c, "SELECT count(*) FROM run_launch WHERE stage = 'failed'"),
        1
    );
    assert_eq!(pending(&b.db()), waiting);
    // The record of the move is the newest event, with counts and no path.
    let (kind, payload): (String, String) = c
        .query_row(
            "SELECT kind, payload_json FROM events ORDER BY id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .unwrap();
    assert_eq!(kind, move_org::MOVED);
    assert!(!payload.contains('/'), "{payload}");
    // The old machine's own is as it was.
    let c = read(&a.db());
    assert_eq!(
        one(
            &c,
            "SELECT count(*) FROM agents WHERE revoked_at IS NULL AND agent_id = 'secretary'"
        ),
        1
    );
    assert_eq!(
        one(
            &c,
            "SELECT count(*) FROM events WHERE kind = 'ledger_moved'"
        ),
        0
    );
}

#[test]
fn the_tokens_no_pass_had_read_are_in_the_copy_past_every_budget() {
    stub_base();
    let (a, w) = old();
    // One file longer than the budget of a file, more files than the budget of a pass, and the
    // secretary's folder, which never settles by itself.
    let t1 = a.root.join("work/t1");
    session(&t1, "long.jsonl", 40, 1);
    for n in 0..6 {
        session(&t1, &format!("more-{n}.jsonl"), 4, 1);
    }
    let secretary = launch(&a, &w, None, "secretary", "secretary", "verified");
    session(&secretary, "s1.jsonl", 9, 1);
    // Every line is shorter than the line cap.
    let pass = Pass::new().caps(2000, 2001, 4000);
    let counted = move_org::take_out(&a.state(), &a.file(), pass).unwrap();
    assert_eq!(counted["usage_calls"], 3 + 2 + 40 + 6 * 4 + 9);
    assert_eq!(counted["input"], 30 + 200 + 40 + 24 + 9);
    let c = read(&a.file());
    assert_eq!(
        one(
            &c,
            "SELECT sum(input) FROM usage_calls WHERE task_id = 't1'"
        ),
        30 + 40 + 24
    );
    assert_eq!(
        one(
            &c,
            "SELECT sum(input) FROM usage_calls WHERE task_id = 't2'"
        ),
        200
    );
    // Not in the old ledger: it was only read.
    assert_eq!(one(w.conn(), "SELECT count(*) FROM usage_calls"), 0);
}

#[test]
fn a_session_file_that_cannot_be_read_stops_the_move_by_name() {
    let (a, _w) = old();
    let unreadable = a.root.join("work/t1/.fake-usage/s1.jsonl");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let said = refused(&a.moved("out", &a.file()), ErrorKind::Unavailable);
    assert!(said.contains(unreadable.to_str().unwrap()), "{said}");
    assert!(names(&a.root.join("carried")).is_empty());
}

#[test]
fn move_out_names_everything_in_its_way_at_once_and_writes_nothing() {
    let (a, w) = old();
    all_read(&w);
    let c = w.conn();
    c.execute_batch(
        "UPDATE runs SET status = 'review' WHERE task_id = 't1';
         INSERT INTO ranges (project_id, at_once, budget_tasks, brief_head, proposed_by, status)
         VALUES (1, 1, 1, 'h', 'secretary', 'active'), (1, 1, 1, 'h', 'secretary', 'paused');",
    )
    .unwrap();
    fs::write(a.file(), "mine").unwrap();
    let said = refused(&a.moved("out", &a.file()), ErrorKind::Conflict);
    for part in ["t1", "makiba range pause 1", "moved.db is there already"] {
        assert!(said.contains(part), "no {part:?} in {said}");
    }
    assert!(!said.contains("t2"), "{said}");
    assert!(!said.contains("range pause 2"), "{said}");
    assert_eq!(fs::read(a.file()).unwrap(), b"mine");
    c.execute_batch(
        "UPDATE runs SET status = 'completed'; UPDATE ranges SET status = 'paused' WHERE id = 1;",
    )
    .unwrap();

    // A place an agent writes, and a copy left by a move cut short.
    let inside = a.state().join("moved.db");
    let said = refused(&a.moved("out", &inside), ErrorKind::Conflict);
    assert!(said.contains("which an agent may write"), "{said}");
    let left = a.root.join("carried/other.db.partial");
    fs::write(&left, "left").unwrap();
    let said = refused(
        &a.moved("out", &a.root.join("carried/other.db")),
        ErrorKind::Conflict,
    );
    assert!(said.contains("other.db.partial"), "{said}");
    assert_eq!(fs::read(&left).unwrap(), b"left");
    assert_eq!(
        names(&a.root.join("carried")),
        ["moved.db", "other.db.partial"]
    );

    // No ledger.
    let said = refused(
        &Machine::new().moved("out", &a.root.join("carried/none.db")),
        ErrorKind::NotFound,
    );
    assert!(said.contains("no ledger"), "{said}");
}

#[test]
fn a_run_opened_after_the_first_look_stops_the_move_at_the_copy() {
    stub_base();
    let (a, w) = old();
    w.conn()
        .execute("UPDATE runs SET status = 'in_use' WHERE task_id = 't2'", [])
        .unwrap();
    let (kind, said) = move_org::take_out(&a.state(), &a.file(), Pass::new()).unwrap_err();
    assert_eq!(kind, ErrorKind::Conflict);
    assert!(said.contains("t2"), "{said}");
    assert!(names(&a.root.join("carried")).is_empty());
}

#[test]
fn neither_half_runs_inside_an_agent_or_for_the_operator() {
    let (a, w) = old();
    all_read(&w);
    for action in ["out", "in"] {
        for (name, value) in [("CLAUDECODE", "1"), ("MAKIBA_ACTOR", "operator")] {
            let file = a.file();
            let o = a
                .command(&["move", action, file.to_str().unwrap()])
                .env(name, value)
                .output()
                .unwrap();
            refused(&o, ErrorKind::Denied);
        }
    }
    assert!(names(&a.root.join("carried")).is_empty());
}

#[test]
fn while_a_move_runs_no_local_verb_writes_the_ledger() {
    let (a, w) = old();
    drop(w);
    let lock = File::create(a.state().join(move_org::LOCK)).unwrap();
    lock.lock().unwrap();
    let before = bytes(&a.state());
    for args in [
        &["up", "--no-secretary"][..],
        &["down"],
        &["approval-key", "--make"],
        &["approval-key", "--operator"],
    ] {
        let said = refused(&a.cli(args), ErrorKind::Conflict);
        assert!(said.contains("makiba move"), "{args:?}: {said}");
        assert_eq!(bytes(&a.state()), before, "{args:?} wrote: {said}");
        assert!(names(&a.root.join("config")).is_empty(), "{args:?}: {said}");
    }
}

#[test]
fn a_move_waits_for_no_lock_another_holds() {
    let (a, w) = old();
    all_read(&w);
    let (_other, file) = moved_out();
    let b = Machine::new();
    // A local verb that runs holds `move.lock` shared; a `makibad` holds its own lock.
    for (name, shared, word) in [
        (move_org::LOCK, true, "another makiba command"),
        ("makibad.lock", false, "makibad runs"),
    ] {
        for (m, action, target) in [(&a, "out", a.file()), (&b, "in", file.clone())] {
            let lock = File::create(m.state().join(name)).unwrap();
            if shared {
                lock.lock_shared().unwrap();
            } else {
                lock.lock().unwrap();
            }
            let said = refused(&m.moved(action, &target), ErrorKind::Conflict);
            assert!(said.contains(word), "{action} {name}: {said}");
        }
    }
    assert!(names(&a.root.join("carried")).is_empty());
    assert!(!b.db().exists());
    // Both go on once the locks are free.
    ok(&a.moved("out", &a.file()));
    ok(&b.moved("in", &file));
}

#[test]
fn a_base_not_shown_to_be_stopped_stops_the_move_out() {
    let (a, w) = old();
    all_read(&w);
    event(
        &w,
        "dispatcher_started",
        None,
        json!({"base_session": "other"}),
    );
    let sockets = a.root.join("run/herdr-core");
    fs::create_dir_all(&sockets).unwrap();
    let out = || {
        let file = a.file();
        a.command(&["move", "out", file.to_str().unwrap()])
            .env_remove("MAKIBA_BASE")
            .env(common::stand_in::ENV.0, common::stand_in::ENV.1)
            .output()
            .unwrap()
    };
    // The session this shell names, and the one the last makibad used.
    for session in ["makiba", "other"] {
        let live = common::stand_in::listen(&sockets.join(format!("{session}.sock")));
        let said = refused(&out(), ErrorKind::Conflict);
        assert!(said.contains(&format!("session {session} ")), "{said}");
        assert!(
            said.contains("makiba down --secretary --stop-base"),
            "{said}"
        );
        drop(live);
    }
    // A socket that cannot be asked for another reason is not a stopped base.
    fs::set_permissions(&sockets, fs::Permissions::from_mode(0o000)).unwrap();
    let said = out();
    // not an executable: the sockets' folder, opened again
    fs::set_permissions(&sockets, fs::Permissions::from_mode(0o700)).unwrap();
    let said = refused(&said, ErrorKind::Conflict);
    assert!(said.contains("cannot be told"), "{said}");
    assert!(names(&a.root.join("carried")).is_empty());
    // Nothing at either socket: stopped.
    ok(&out());
}

#[test]
fn move_in_never_writes_over_a_ledger() {
    let (_a, file) = moved_out();
    let b = Machine::new();
    ok(&b.moved("in", &file));
    let before = bytes(&b.state());
    let said = refused(&b.moved("in", &file), ErrorKind::Conflict);
    assert!(said.contains("is there already"), "{said}");
    assert!(said.contains("aside"), "{said}");
    assert_eq!(bytes(&b.state()), before);

    // Ended between its last two steps, a move left the ledger a second name; it is taken away.
    let second = b.state().join(move_org::MOVING);
    fs::hard_link(b.db(), &second).unwrap();
    refused(&b.moved("in", &file), ErrorKind::Conflict);
    assert!(!second.exists());
    assert_eq!(bytes(&b.state()), before);

    // What SQLite keeps beside a ledger is a ledger's too.
    for side in ["state.db-wal", "state.db-shm", "state.db-journal"] {
        let b = Machine::new();
        fs::write(b.state().join(side), "x").unwrap();
        let said = refused(&b.moved("in", &file), ErrorKind::Conflict);
        assert!(said.contains(side), "{said}");
        assert!(!b.db().exists());
    }
}

#[test]
fn a_file_move_out_did_not_leave_as_it_is_puts_nothing_in_place() {
    let (_a, file) = moved_out();
    let b = Machine::new();
    let changed = |sql: &str| {
        let bad = b.root.join("carried/bad.db");
        fs::copy(&file, &bad).unwrap(); // not an executable: a database (0600)
        Connection::open(&bad).unwrap().execute_batch(sql).unwrap();
        bad
    };
    let refuses = |bad: &Path, word: &str| {
        let said = refused(&b.moved("in", bad), ErrorKind::Conflict);
        assert!(said.contains(word), "no {word:?} in {said}");
        assert!(
            !names(&b.state()).iter().any(|n| n.starts_with("state.db")),
            "{word}: {:?}",
            names(&b.state())
        );
    };
    refuses(
        &changed("INSERT INTO events (kind) VALUES ('raw_note_saved')"),
        "last event",
    );
    refuses(
        &changed("INSERT INTO schema_migrations (version, description) VALUES (999, 'later')"),
        "schema 999",
    );
    refuses(
        &changed("UPDATE runs SET status = 'in_use' WHERE id = 1"),
        "open",
    );
    refuses(
        &changed("UPDATE usage_calls SET input = input + 1"),
        "counts",
    );
    // Cut short on its way.
    let cut = b.root.join("carried/cut.db");
    let whole = fs::read(&file).unwrap();
    fs::write(&cut, &whole[..whole.len() / 2]).unwrap();
    refuses(&cut, "cannot be taken");
    // The ledger itself, copied by hand.
    let (c, w) = old();
    w.conn()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let hand = b.root.join("carried/hand.db");
    fs::copy(c.db(), &hand).unwrap(); // not an executable: a database
    refuses(&hand, "cannot be taken");

    // The whole file is still taken, also over what a move cut short left.
    fs::write(b.state().join(move_org::MOVING), "half").unwrap();
    ok(&b.moved("in", &file));
    assert!(b.db().exists());
    assert!(!b.state().join(move_org::MOVING).exists());
}
