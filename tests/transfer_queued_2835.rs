//! Issue 2835: a `transfer` asked for a task that has not started does not keep it from starting,
//! and no yes of the person is lost to it.
//!
//! - The secretary's `transfer` to a `queued` task is refused at once, whether or not its worktree
//!   is there already: no entry is put to the person, nothing is recorded and no copy is held.
//! - The dispatcher then takes the task, and once it is at work the same `transfer` is put to the
//!   person, whose yes copies the bytes.
//! - The control: a queued task that waits for another question of the person is still not taken,
//!   until that question is answered.
//!
//! The door and the dispatcher's pass (`Dispatch::pass`, the one step that holds a waiting run
//! back) are the real ones, in this process. What a launch does after it is taken is written as
//! its records and folders (`Org::start`): a worker's sandbox on macOS cannot prepare a launch.

use makiba::base::stub::Stub;
use makiba::daemon::dispatch::Dispatch;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const KEEP: &str = ".makiba-keep";
const BYTES: &[u8] = b"{\"issues\": [1, 2, 3]}\n";

struct Org {
    root: PathBuf,
    _dir: tempfile::TempDir,
    /// The dispatcher's connection, beside the door's own.
    w: StateWriter,
    door: Door,
    secretary: String,
    person: String,
}

/// The folders of a run whose worktree makibad has made.
fn make_workplace(work: &Path) {
    std::fs::create_dir_all(work.join(KEEP)).unwrap();
}

impl Org {
    /// The queued runs `tasks`, oldest first, none with a worktree folder.
    fn new(tasks: &[&str]) -> Org {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("secretary")).unwrap();
        std::fs::write(root.join("secretary/big.json"), BYTES).unwrap();
        let db = root.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for task in tasks {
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
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's-' || ?1, 'code', 'fake',
                             'b', ?2)",
                    params![task, root.join("work").join(task).to_string_lossy()],
                )
                .unwrap();
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            root,
            _dir: dir,
            w,
            door,
            secretary,
            person,
        }
    }

    fn work(&self, task: &str) -> PathBuf {
        self.root.join("work").join(task)
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(key), verb, args, None, true)
            .map_err(|e| (e.kind, e.message))
    }

    fn transfer(&self, task: &str) -> Result<Value, (ErrorKind, String)> {
        self.call(
            &self.secretary,
            "transfer",
            json!({"task": task, "file": "big.json", "reason": "the inventory it reads"}),
        )
    }

    fn yes(&self, key: &str, id: i64) -> Result<Value, (ErrorKind, String)> {
        self.call(key, "answer", json!({"id": id, "answer": "yes"}))
    }

    /// The tasks one pass of the dispatcher takes, with free places for all.
    fn taken(&self) -> Vec<String> {
        Dispatch::new(4).pass(&self.w).unwrap()
    }

    /// What the taken launch of `task` leaves once it is verified.
    fn start(&self, task: &str) {
        make_workplace(&self.work(task));
        for sql in [
            "UPDATE run_launch SET stage = 'verified'
             WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            "UPDATE runs SET status = 'in_use' WHERE task_id = ?1",
        ] {
            assert_eq!(self.w.conn().execute(sql, [task]).unwrap(), 1);
        }
    }

    fn count(&self, sql: &str, task: &str) -> i64 {
        self.w.conn().query_row(sql, [task], |r| r.get(0)).unwrap()
    }

    /// The status of each pending entry of `task`, oldest first.
    fn entries(&self, task: &str) -> Vec<String> {
        let mut q = self
            .w
            .conn()
            .prepare(
                "SELECT p.status FROM pending p JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 ORDER BY p.id",
            )
            .unwrap();
        q.query_map([task], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

#[test]
fn a_transfer_to_a_queued_task_neither_holds_it_nor_loses_a_yes() {
    let org = Org::new(&["t", "u", "v"]);
    // The worktree of `v` is there while it is still queued, as during a launch.
    make_workplace(&org.work("v"));

    // The control: `u` waits for a question of the person that is no transfer.
    let asked = org
        .call(
            &org.secretary,
            "pending",
            json!({"action": "add", "task": "u", "question": "Go on now?",
                   "background": "the task can wait", "if_yes": "it starts",
                   "if_no": "it is closed", "recommend": "yes",
                   "why": "nothing speaks against it"}),
        )
        .unwrap();
    let question = asked["id"].as_i64().unwrap();
    org.call(
        &org.secretary,
        "pending",
        json!({"action": "escalate", "id": question}),
    )
    .unwrap();

    for task in ["t", "v"] {
        let refused = org.transfer(task);
        let Err((ErrorKind::Conflict, why)) = &refused else {
            panic!("a transfer to the queued {task} was not refused: {refused:?}");
        };
        assert!(
            why.contains("queued") && why.contains("ask again"),
            "{task}: {why}"
        );
        assert!(org.entries(task).is_empty(), "{task}: the person was asked");
    }
    let asked = "SELECT count(*) FROM events WHERE kind = 'transfer_asked' AND ?1 = ?1";
    assert_eq!(org.count(asked, ""), 0);
    let held = std::fs::read_dir(org.root.join("transfers")).map_or(0, |d| d.count());
    assert_eq!(held, 0, "a refused transfer left a held copy");

    // Neither is held back; `u` is, and stays so.
    assert_eq!(org.taken(), ["t", "v"]);
    assert_eq!(org.entries("u"), ["escalated"]);

    // Asked again once the task is at work: the person's yes copies the bytes.
    org.start("t");
    let asked = org
        .transfer("t")
        .unwrap_or_else(|e| panic!("refused after the start: {e:?}"));
    let id = asked["pending_id"].as_i64().unwrap();
    assert_eq!(org.entries("t"), ["escalated"]);
    let copy = org.work("t").join(KEEP).join("transferred/big.json");
    let r = org.yes(&org.secretary, id);
    assert!(r.is_err(), "the secretary's yes was taken: {r:?}");
    assert!(!copy.exists(), "copied before the person's yes");
    org.yes(&org.person, id)
        .unwrap_or_else(|e| panic!("the person's yes was refused: {e:?}"));
    assert_eq!(std::fs::read(&copy).unwrap(), BYTES);
    let copied = "SELECT count(*) FROM events WHERE kind = 'file_transferred'
                    AND json_extract(payload_json, '$.task_id') = ?1";
    assert_eq!(org.count(copied, "t"), 1);

    // The question alone held `u`.
    assert!(org.taken().is_empty(), "u was taken while it waits");
    org.yes(&org.person, question).unwrap();
    assert_eq!(org.taken(), ["u"]);
}
