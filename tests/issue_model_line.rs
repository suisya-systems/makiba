//! Issue 1513: a line `Model: sonnet` in an Issue's body puts that Issue's task on Sonnet.
//!
//! - A range's task of an Issue with the line is launched on `sonnet`, over the range's model; one
//!   of an Issue without it as before: on the range's model, else Claude Code's default.
//! - `opus` (Issue 1698) or `sonnet` alone on the body's `Model:` lines, in any case, is read;
//!   another name, more than one, a mention inside a sentence or a line in a comment is as no line.
//! - A dispatch that names an Issue and no model reads the line too; a model it names wins.
//! - The person sees it when approving the range: `ranges[].candidates[].model`, and the preview
//!   of `makiba range approve`.
//! - The issue skill, as the binary carries it, holds the line and how its name is chosen.
//!
//! Each test opens a state of its own with a project of its own (GitHub `o/<slug>`) and a door on
//! the stand-in base, in this process. The read and the dispatch are the belt's own pass with `gh`
//! a stand-in script answering from files, so no test reaches the network. A launch goes to a base
//! that keeps every launch spec and runs nothing. A time cap is only a hang watchdog.

mod common;

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::belt::{Belt, read_ranges};
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::Launch;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const LINE: &str = "Do it.\n\nModel: sonnet\n";
const NO_LINE: &str = "Do it.\n";

/// `gh issue list --state open` and `gh issue view <n>`: the files `open.json` and `<n>.json` of
/// the repository's folder. Every other list is empty, every other call a failure.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; num=$3; all="$*"; repo=
while [ $# -gt 0 ]; do
  case "$1" in --repo) repo=${2#github.com/}; shift ;; esac
  shift
done
dir="$FAKE_GH_DIR/${repo#*/}"
case "$what" in
  "issue list") case "$all" in *"--state open"*) cat "$dir/open.json" ;; *) echo '[]' ;; esac ;;
  "issue view") cat "$dir/$num.json" ;;
  "pr list") echo '[]' ;;
  *) echo "not found" >&2; exit 1 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// What the tests of this file share: the stand-in `gh` and the folders `makibad` is told of.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "20");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// The stand-in base, with every launch spec kept.
struct Recording {
    stub: Stub,
    launched: Arc<Mutex<Vec<LaunchSpec>>>,
}

impl Base for Recording {
    fn name(&self) -> &'static str {
        self.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.launched.lock().unwrap().push(spec.clone());
        self.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.stub.worker_denies()
    }
}

/// An open Issue as `gh` answers it, with a comment when `comment` is not empty.
fn issue(number: i64, body: &str, comment: &str) -> Value {
    let comments = if comment.is_empty() {
        json!([])
    } else {
        json!([{"id": "C1", "author": {"login": "someone"}, "body": comment,
                "createdAt": "2026-11-02T00:00:00Z"}])
    };
    json!({"number": number, "title": format!("Issue {number}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": comments})
}

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    issues: Vec<i64>,
}

impl Org {
    /// An organization with project `slug`, whose repository has the open Issues `issues`.
    fn new(slug: &str, issues: &[Value]) -> Org {
        let answers = init().join("answers").join(slug);
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(answers.join("open.json"), json!(issues).to_string()).unwrap();
        for i in issues {
            std::fs::write(answers.join(format!("{}.json", i["number"])), i.to_string()).unwrap();
        }
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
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
            slug: slug.into(),
            issues: issues
                .iter()
                .map(|i| i["number"].as_i64().unwrap())
                .collect(),
        }
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The belt's passes run until `sql` (of `arg`) answers a number.
    fn pass_until(&self, belt: &mut Belt, what: &str, sql: &str, arg: i64) -> i64 {
        let start = Instant::now();
        loop {
            self.w
                .transaction(|w| belt.pass(w))
                .unwrap_or_else(|e| panic!("pass: {e:?}"));
            let found: Option<i64> = self
                .conn()
                .query_row(sql, params![arg], |r| r.get(0))
                .unwrap();
            if let Some(found) = found {
                return found;
            }
            assert!(start.elapsed() < WAIT, "watchdog: no {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A range of every Issue, proposed with `model` (null: none) and read: its id and the read's.
    fn propose(&self, belt: &mut Belt, model: Value) -> (i64, i64) {
        let n = self.issues.len();
        let id = self
            .door
            .handle(
                Some(&self.secretary),
                "range",
                json!({"action": "propose", "project": self.slug, "issues": self.issues,
                       "at_once": n, "budget_tasks": n, "brief_head": "The brief head.",
                       "model": model}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("propose: {e:?}"))["id"]
            .as_i64()
            .unwrap();
        let read = self.pass_until(
            belt,
            "read of the draft",
            "SELECT max(id) FROM events WHERE kind = 'range_read' AND id > ?1
               AND json_extract(payload_json, '$.complete') = 1",
            0,
        );
        (id, read)
    }

    /// A range of every Issue, proposed with `model`, approved, and every task dispatched: its id.
    fn run_range(&self, model: Value) -> i64 {
        let clones = tempfile::tempdir().unwrap();
        let mut belt = Belt::from_env(clones.path().to_path_buf());
        let (id, read) = self.propose(&mut belt, model);
        self.door
            .handle(
                Some(&self.person),
                "range",
                json!({"action": "approve", "id": id, "read": read,
                       "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("approve: {e:?}"));
        self.pass_until(
            &mut belt,
            "dispatch of every Issue",
            "SELECT CASE WHEN count(*) = ?1 THEN 1 END FROM run_launch",
            self.issues.len() as i64,
        );
        id
    }

    /// Dispatch `task` on Issue `n` outside a range, with `model` (null: none).
    fn dispatch(&self, task: &str, n: i64, model: Value) {
        let answer = self
            .door
            .handle(
                Some(&self.secretary),
                "dispatch",
                json!({"kind": "code", "task_id": task, "title": "fix", "project": self.slug,
                       "brief": "The brief.", "issue": n, "model": model}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("dispatch: {e:?}"));
        assert_eq!(answer["issue_text"], json!("read"), "{answer}");
    }

    /// `run_launch.model` of `task`'s one launch.
    fn launch_model(&self, task: &str) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT l.model FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1",
                [task],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// `runs[].model` of `task` in `makiba status --json`.
    fn status_model(&self, task: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        status["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["task_id"] == json!(task))
            .unwrap_or_else(|| panic!("no run {task}: {status}"))["model"]
            .clone()
    }

    /// Every launch put at `settings_ready` for Claude Code's module and launched: the argument
    /// vector of the task of Issue `n`, for each of `self.issues`.
    fn launch_argvs(&self) -> Vec<Vec<String>> {
        let workplace = self.tmp.path().join("work");
        std::fs::create_dir_all(&workplace).unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE run_launch SET stage = 'settings_ready', agent = 'claude_code',
                        worktree = ?1",
                [workplace.to_string_lossy()],
            )
            .unwrap();
        let launched = Arc::new(Mutex::new(Vec::new()));
        let base = Recording {
            stub: Stub::new(),
            launched: Arc::clone(&launched),
        };
        let launch = Launch::new(self.tmp.path(), "127.0.0.1:1".into());
        for _ in &self.issues {
            launch
                .pass(&self.w, &base)
                .unwrap_or_else(|e| panic!("launch: {e:?}"));
        }
        let specs = launched.lock().unwrap();
        self.issues
            .iter()
            .map(|n| {
                let head = format!("Issue #{n}:");
                specs
                    .iter()
                    .find(|s| s.argv.last().is_some_and(|brief| brief.contains(&head)))
                    .unwrap_or_else(|| panic!("no launch of #{n}: {specs:?}"))
                    .argv
                    .clone()
            })
            .collect()
    }
}

/// The value the argument vector gives `--model`, if any.
fn model_argument(argv: &[String]) -> Option<&str> {
    argv.windows(2)
        .find(|w| w[0] == "--model")
        .map(|w| w[1].as_str())
}

/// T1: the Issue's case, in a range that names no model.
#[test]
fn an_issue_with_the_line_is_launched_on_sonnet_and_one_without_on_the_default() {
    let org = Org::new("t1", &[issue(5, LINE, ""), issue(6, NO_LINE, "")]);
    let id = org.run_range(Value::Null);
    let (with, without) = (format!("r{id}-5"), format!("r{id}-6"));
    assert_eq!(org.launch_model(&with).as_deref(), Some("sonnet"));
    assert_eq!(org.launch_model(&without), None);
    assert_eq!(org.status_model(&with), json!("sonnet"));
    assert_eq!(org.status_model(&without), Value::Null);
    let argvs = org.launch_argvs();
    assert_eq!(model_argument(&argvs[0]), Some("sonnet"), "{:?}", argvs[0]);
    assert!(
        !argvs[1].iter().any(|a| a.starts_with("--model")),
        "{:?}",
        argvs[1]
    );
}

/// T2: the line wins over the range's model, for its own Issue only.
#[test]
fn the_line_wins_over_the_ranges_model() {
    let org = Org::new("t2", &[issue(5, LINE, ""), issue(6, NO_LINE, "")]);
    let id = org.run_range(json!("opus"));
    assert_eq!(
        org.launch_model(&format!("r{id}-5")).as_deref(),
        Some("sonnet")
    );
    assert_eq!(
        org.launch_model(&format!("r{id}-6")).as_deref(),
        Some("opus")
    );
}

/// T3: what is read as the line, and what is as no line.
#[test]
fn only_opus_or_sonnet_alone_on_the_bodys_model_lines_is_read() {
    let cases = [
        (5, LINE, "", "sonnet"),
        (6, "model:  Sonnet\nDo it.", "", "sonnet"),
        (7, "Model: opus", "", "opus"),
        (8, "Model: sonnet opus", "", "haiku"),
        (9, "Model: sonnet\nModel: opus", "", "haiku"),
        (10, "Run it on Model: sonnet please.", "", "haiku"),
        (11, NO_LINE, "Model: sonnet", "haiku"),
    ];
    let issues: Vec<Value> = cases.iter().map(|(n, b, c, _)| issue(*n, b, c)).collect();
    let org = Org::new("t3", &issues);
    let id = org.run_range(json!("haiku"));
    for (n, body, comment, model) in cases {
        assert_eq!(
            org.launch_model(&format!("r{id}-{n}")).as_deref(),
            Some(model),
            "body {body:?}, comment {comment:?}"
        );
    }
    // The comment of #11 is in its brief, and is still no line of the body.
    let brief: String = org
        .conn()
        .query_row(
            "SELECT l.brief FROM run_launch l JOIN runs r ON r.id = l.run_id
             WHERE r.task_id = ?1",
            [format!("r{id}-11")],
            |r| r.get(0),
        )
        .unwrap();
    assert!(brief.contains("Model: sonnet"), "{brief}");
}

/// T4: a dispatch outside a range reads the line of the Issue it names; a model it names wins.
#[test]
fn a_dispatch_naming_an_issue_reads_its_line() {
    let org = Org::new("t4", &[issue(5, LINE, ""), issue(6, NO_LINE, "")]);
    org.dispatch("line", 5, Value::Null);
    org.dispatch("named", 5, json!("opus"));
    org.dispatch("plain", 6, Value::Null);
    assert_eq!(org.launch_model("line").as_deref(), Some("sonnet"));
    assert_eq!(org.launch_model("named").as_deref(), Some("opus"));
    assert_eq!(org.launch_model("plain"), None);
}

/// T5: the person sees each Issue's model before approving the range.
#[test]
fn the_approval_shows_the_model_an_issue_chooses() {
    let org = Org::new("t5", &[issue(5, LINE, ""), issue(6, NO_LINE, "")]);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let (id, _) = org.propose(&mut belt, Value::Null);

    let range = read_ranges(&org.conn())
        .unwrap()
        .into_iter()
        .find(|r| r["id"] == json!(id))
        .unwrap();
    let models: Vec<(&Value, Option<&Value>)> = range["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (&c["issue"], c.get("model")))
        .collect();
    assert_eq!(
        models,
        [
            (&json!(5), Some(&json!("sonnet"))),
            (&json!(6), Some(&Value::Null))
        ],
        "{range}"
    );

    let preview = approve_preview(org.tmp.path(), id);
    for line in [
        "Model: default",
        "  #5 Issue 5 - admitted, Model: sonnet",
        "  #6 Issue 6 - admitted",
    ] {
        assert!(
            preview.lines().any(|l| l == line),
            "{line:?} is not in the preview: {preview}"
        );
    }
}

/// What `makiba range approve <id>` prints before it asks, answered no (stdin closed).
fn approve_preview(state: &Path, id: i64) -> String {
    let home = state.join("home");
    std::fs::create_dir_all(home.join("config")).unwrap();
    let out = Command::new(MAKIBA)
        .args(["range", "approve", &id.to_string()])
        .env("MAKIBA_STATE_DIR", state)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_RUNTIME_DIR", &home)
        .env_remove("MAKIBA_ACTOR")
        .env_remove("MAKIBA_PERSON_KEY")
        .env_remove(makiba::daemon::gate::MODE_ENV)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// T6: the issue skill, as the binary carries it, holds the line and its checklist.
#[test]
fn the_issue_skill_holds_the_checklist() {
    init();
    makiba::agents::place_skills().unwrap();
    let path = makiba::agents::plugin_dir().join("skills/issue/SKILL.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "Every Issue carries one line `Model: opus` or `Model: sonnet`, on a line of its own",
        "Write `Model: opus` only when one of these holds",
        "it is about the look of a screen (a change of a screen's words only is not)",
        "it needs a large design",
        "it touches the landing checks, the keys, the hooks or the review rules",
        "Otherwise, and when you are not sure, write `Model: sonnet`",
    ] {
        assert!(text.contains(phrase), "{phrase:?} is not in the skill");
    }
}
