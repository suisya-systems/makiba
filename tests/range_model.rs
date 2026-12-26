//! Issue 1258: a range carries one worker model, chosen at proposal and shown at approval, and
//! every task it dispatches runs on it (option (a) of the Issue's comment).
//!
//! - A range proposed with `model` `sonnet` launches its task with `run_launch.model` `sonnet`, and
//!   the read surface shows it: `ranges[].model` and the run's `runs[].model`.
//! - A range proposed without one keeps Claude Code's default: all three are null.
//! - A model that is not a plain name (or not a string) is refused as `usage`; no range is stored.
//! - `makiba range propose --model <m>` sends it, and `makiba range approve <id>` prints it
//!   (`Model: sonnet`, or `Model: default`) before it asks.
//! - The secretary's `range` tool, as its `tools/list` shows it, takes `model`.
//!
//! The range tests open a state of their own with project `p` (GitHub `o/p`), the person's and the
//! secretary's keys and a door on the stand-in base, in this process; the read and the dispatch
//! are the belt's own pass with `gh` a stand-in script answering from files, so no test reaches
//! the network. The tool test runs `makiba daemon` on the stand-in base with the person's socket
//! off and reads `tools/list` over the agents' MCP door with a secretary's key. A time cap is only
//! a hang watchdog.

mod common;

use clap::Parser;
use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::belt::{Belt, read_ranges};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{DoorError, ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// `gh issue|pr list --repo github.com/<o>/<n> --state <s> ...`: the file `<what>-<state>.json`
/// of the repository's folder, else `[]`; `gh issue|pr view <n> ...`: the file `<what>-<n>.json`,
/// else a failure. Anything else is refused.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
repo=; state=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
else
  f="$dir/${what%% *}-$state.json"
  if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the stand-in and its answers (#5 open in `o/p`), the clones and
/// the workplaces.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in ["answers/o_p", "goals", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let five = json!({"number": 5, "title": "Five", "body": "Do five.", "labels": [],
                          "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
                          "updatedAt": "2026-11-01T00:00:00Z", "comments": []});
        std::fs::write(
            root.join("answers/o_p/issue-open.json"),
            json!([five]).to_string(),
        )
        .unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            tmp,
            db,
            w,
            door,
            person,
            secretary,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The secretary proposes a range of [5] with `extra` merged into the arguments.
    fn propose(&self, extra: Value) -> Result<Value, DoorError> {
        let mut args = json!({"action": "propose", "project": "p", "issues": [5], "at_once": 1,
                              "budget_tasks": 1, "brief_head": "The brief head."});
        for (k, v) in extra.as_object().unwrap() {
            args[k] = v.clone();
        }
        self.door
            .handle(Some(&self.secretary), "range", args, None, true)
    }

    /// The person approves range `id` on read `read`, under makibad's mode.
    fn approve(&self, id: i64, read: i64) {
        let v = self
            .door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "approve", "id": id, "read": read,
                       "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("approve {id}: {e:?}"));
        assert_eq!(v["status"], json!("active"), "{v}");
    }

    /// The id of range `id`'s newest complete read newer than event `after`, if any.
    fn read_after(&self, id: i64, after: i64) -> Option<i64> {
        self.conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?2
                   AND json_extract(payload_json, '$.range_id') = ?1
                   AND json_extract(payload_json, '$.complete') = 1",
                params![id, after],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The belt's passes run until range `id` has a complete read newer than event `after`.
    fn read(&self, belt: &mut Belt, id: i64, after: i64) -> i64 {
        let start = Instant::now();
        loop {
            self.w
                .transaction(|w| belt.pass(w))
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            if let Some(read) = self.read_after(id, after) {
                return read;
            }
            assert!(start.elapsed() < WAIT, "watchdog: range {id} was not read");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The id of the newest event.
    fn newest(&self) -> i64 {
        self.conn()
            .query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))
            .unwrap()
    }

    /// Whether the belt dispatched `task`.
    fn dispatched(&self, task: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'belt_dispatched'
                                AND json_extract(payload_json, '$.task_id') = ?1)",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The range `id` on the read surface.
    fn range(&self, id: i64) -> Value {
        read_ranges(&self.conn())
            .unwrap()
            .into_iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("range {id} not listed"))
    }

    /// `run_launch.model` of `task`'s launches, oldest first.
    fn launch_models(&self, task: &str) -> Vec<Option<String>> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT l.model FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id",
            )
            .unwrap();
        q.query_map([task], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The run `task` of `makiba status --json`, as the person's local status reads it.
    fn status_run(&self, task: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        status["runs"]
            .as_array()
            .unwrap_or_else(|| panic!("no runs[]: {status}"))
            .iter()
            .find(|r| r["task_id"] == json!(task))
            .cloned()
            .unwrap_or_else(|| panic!("no run {task} in status: {status}"))
    }

    /// What `makiba range approve <id>` prints before it asks, answered no (stdin closed).
    fn approve_preview(&self, id: i64) -> String {
        let home = self.tmp.path().join("home");
        std::fs::create_dir_all(home.join("config")).unwrap();
        let out = Command::new(MAKIBA)
            .args(["range", "approve", &id.to_string()])
            .env("MAKIBA_STATE_DIR", self.tmp.path())
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_RUNTIME_DIR", &home)
            .env_remove("MAKIBA_ACTOR")
            .env_remove("MAKIBA_PERSON_KEY")
            .env_remove(makiba::daemon::gate::MODE_ENV)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            text.contains(&format!("Range {id} of p")),
            "no preview: stdout {text:?}, stderr {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    }

    /// A range of [5] proposed with `extra`, shown by `makiba range approve` before its approval,
    /// approved and read again, its task dispatched by the belt. The range id and the preview.
    fn dispatch_one(&self, extra: Value) -> (i64, String) {
        let id = self
            .propose(extra)
            .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap();
        let clones = tempfile::tempdir().unwrap();
        let mut belt = Belt::from_env(clones.path().to_path_buf());
        let draft = self.read(&mut belt, id, 0);
        let preview = self.approve_preview(id);
        self.approve(id, draft);
        let since = self.newest();
        self.read(&mut belt, id, since);
        let task = format!("r{id}-5");
        let start = Instant::now();
        while !self.dispatched(&task) {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: {task} was not dispatched: {}",
                self.range(id)
            );
            self.w
                .transaction(|w| belt.pass(w))
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            std::thread::sleep(Duration::from_millis(20));
        }
        (id, preview)
    }
}

/// The Issue's case: the range's model reaches the launch and both read surfaces, and the
/// approval preview shows it.
#[test]
fn a_range_with_a_model_launches_each_task_on_it() {
    let org = Org::new();
    let (id, preview) = org.dispatch_one(json!({"model": "sonnet"}));
    let task = format!("r{id}-5");
    assert_eq!(org.launch_models(&task), [Some("sonnet".to_string())]);
    let range = org.range(id);
    assert_eq!(range["model"], json!("sonnet"), "{range}");
    let run = org.status_run(&task);
    assert_eq!(run["model"], json!("sonnet"), "{run}");
    assert!(
        preview.lines().any(|l| l == "Model: sonnet"),
        "the preview does not name the model: {preview}"
    );
}

/// A range that names no model keeps Claude Code's default: nothing is passed, and the read
/// surfaces say null.
#[test]
fn a_range_without_a_model_keeps_the_default() {
    let org = Org::new();
    let (id, preview) = org.dispatch_one(json!({}));
    let task = format!("r{id}-5");
    assert_eq!(org.launch_models(&task), [None]);
    let range = org.range(id);
    assert!(
        range.get("model").is_some_and(Value::is_null),
        "ranges[].model is not null: {range}"
    );
    let run = org.status_run(&task);
    assert!(
        run.get("model").is_some_and(Value::is_null),
        "runs[].model is not null: {run}"
    );
    assert!(
        preview.lines().any(|l| l == "Model: default"),
        "the preview does not say the default: {preview}"
    );
}

/// A model that is not a plain name, or not a string, is refused as `usage`, and nothing is
/// stored.
#[test]
fn a_model_that_is_not_a_plain_name_is_refused() {
    let org = Org::new();
    for bad in [json!(""), json!("-x"), json!("a b"), json!("a;b"), json!(5)] {
        match org.propose(json!({"model": bad})) {
            Err(e) => assert_eq!(e.kind, ErrorKind::Usage, "model {bad}: {e:?}"),
            Ok(v) => panic!("model {bad} was taken: {v}"),
        }
    }
    let ranges: i64 = org
        .conn()
        .query_row("SELECT count(*) FROM ranges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ranges, 0);
}

/// `makiba range propose --model <m>` sends `model`; without the flag nothing is sent.
#[test]
fn the_command_sends_the_model_it_is_given() {
    let req = |extra: &[&str]| {
        let mut argv = vec![
            "makiba",
            "range",
            "propose",
            "--project",
            "p",
            "--issues",
            "5",
            "--at-once",
            "1",
            "--budget-tasks",
            "1",
        ];
        argv.extend_from_slice(extra);
        let m = makiba::cli::Makiba::try_parse_from(argv).unwrap_or_else(|e| panic!("{e}"));
        makiba::cli::request(m.verb).unwrap()
    };
    let (verb, args) = req(&["--model", "sonnet"]);
    assert_eq!(verb, "range");
    assert_eq!(args["model"], json!("sonnet"), "{args}");
    let (_, args) = req(&[]);
    assert!(args.get("model").is_none(), "{args}");
}

const SECRETARY_KEY: &str = "5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5ec5e";

/// The daemon, stopped when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The port makibad's standard error (in `log`) says its agents' door listens on; panics with
/// that text if makibad ends first. The cap only stops a hang.
fn door_port(log: &Path, child: &mut Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .lines()
            .find_map(|l| l.strip_prefix(SAID))
            .and_then(|p| p.trim().parse().ok())
        {
            return port;
        }
        if let Some(st) = child.try_wait().unwrap() {
            panic!("makibad ended ({st}) without naming its port: {text}");
        }
        assert!(
            Instant::now() < until,
            "watchdog: makibad never named its port: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The secretary's `tools/list`, from `makiba daemon` started in `root`.
fn secretary_tools(root: &Path) -> Value {
    for d in ["home", "state", "config", "data", "run", "xdg-state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // not an executable: the run folder, kept to its owner
    std::fs::set_permissions(root.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('secretary', 'secretary', ?1)",
            [makiba::daemon::door::sha256_hex(SECRETARY_KEY)],
        )
        .unwrap();
    drop(w);
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.with(|c| {
        c.env("HOME", root.join("home"))
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_SUBSCRIBE_DELAY_MS", "0")
            // Only the agents' entrance is read: the person's socket stays off.
            .env("MAKIBA_DOOR", "none");
        for v in [
            "MAKIBA_PERSON_KEY",
            "MAKIBA_SHARE_DIR",
            "MAKIBA_WORKERS_DIR",
            "MAKIBA_DOCS_DIR",
        ] {
            c.env_remove(v);
        }
    });
    let child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut d = Daemon(child);
    let port = door_port(&log, &mut d.0);
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {}}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nAuthorization: Bearer {SECRETARY_KEY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).unwrap();
    let body = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    serde_json::from_str(body).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"))
}

/// The secretary's `range` tool takes `model`, a string, and its description names it.
#[test]
fn the_secretarys_range_tool_takes_a_model() {
    let tmp = tempfile::tempdir().unwrap();
    let r = secretary_tools(tmp.path());
    let range = r["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tool list: {r}"))
        .iter()
        .find(|t| t["name"] == "range")
        .cloned()
        .unwrap_or_else(|| panic!("the secretary has no range tool: {r}"));
    assert_eq!(
        range["inputSchema"]["properties"]["model"]["type"],
        json!("string"),
        "{range}"
    );
    let description = range["description"].as_str().unwrap();
    assert!(
        description.contains("model:"),
        "the range tool's description does not name model: {description}"
    );
}
