//! Issue 1698: a line `Model: opus` in an Issue's body is read as `Model: sonnet` is.
//!
//! - A range's task of such an Issue is launched with `--model opus`, over the range's model; one of
//!   an Issue without the line on the range's.
//! - A dispatch that names such an Issue and no model gets `opus`.
//! - The person sees it when approving the range: `ranges[].candidates[].model`, and the preview of
//!   `makiba range approve`. The help of `range propose` names the line.
//! - The issue skill, as the binary carries it, has every Issue name its model.
//!
//! The read and the dispatch are the belt's own pass with `gh` a stand-in script answering from
//! files, so no test reaches the network. A launch goes to a base that keeps every launch spec and
//! runs nothing. A time cap is only a hang watchdog.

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
const LINE: &str = "Do it.\n\nModel: opus\n";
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

/// An open Issue as `gh` answers it.
fn issue(number: i64, body: &str) -> Value {
    json!({"number": number, "title": format!("Issue {number}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

/// An organization with one project, whose repository has Issue 5 with the line and 6 without.
struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        let issues = [issue(5, LINE), issue(6, NO_LINE)];
        let answers = init().join("answers").join(slug);
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(answers.join("open.json"), json!(issues).to_string()).unwrap();
        for i in &issues {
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

    /// A range of both Issues, proposed with `model` and read: its id and the read's.
    fn propose(&self, belt: &mut Belt, model: &str) -> (i64, i64) {
        let id = self
            .door
            .handle(
                Some(&self.secretary),
                "range",
                json!({"action": "propose", "project": self.slug, "issues": [5, 6],
                       "at_once": 2, "budget_tasks": 2, "brief_head": "The brief head.",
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

    /// Both launches put at `settings_ready` for Claude Code's module and launched: the model each
    /// task's argument vector names, for Issues 5 and 6.
    fn argv_models(&self) -> Vec<Option<String>> {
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
        for _ in 0..2 {
            launch
                .pass(&self.w, &base)
                .unwrap_or_else(|e| panic!("launch: {e:?}"));
        }
        let specs = launched.lock().unwrap();
        [5, 6]
            .iter()
            .map(|n| {
                let head = format!("Issue #{n}:");
                let argv = &specs
                    .iter()
                    .find(|s| s.argv.last().is_some_and(|brief| brief.contains(&head)))
                    .unwrap_or_else(|| panic!("no launch of #{n}: {specs:?}"))
                    .argv;
                argv.windows(2)
                    .find(|w| w[0] == "--model")
                    .map(|w| w[1].clone())
            })
            .collect()
    }
}

/// What `makiba <args>` prints, with a state folder and a home of the test's own and stdin closed.
fn printed(state: &Path, args: &[&str]) -> String {
    let home = state.join("home");
    std::fs::create_dir_all(home.join("config")).unwrap();
    let out = Command::new(MAKIBA)
        .args(args)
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

#[test]
fn a_ranges_task_of_an_issue_with_opus_is_launched_on_it_over_the_ranges_model() {
    let org = Org::new("range");
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let (id, read) = org.propose(&mut belt, "sonnet");
    org.door
        .handle(
            Some(&org.person),
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
            None,
            false,
        )
        .unwrap_or_else(|e| panic!("approve: {e:?}"));
    org.pass_until(
        &mut belt,
        "dispatch of both Issues",
        "SELECT CASE WHEN count(*) = ?1 THEN 1 END FROM run_launch",
        2,
    );
    assert_eq!(
        org.launch_model(&format!("r{id}-5")).as_deref(),
        Some("opus")
    );
    assert_eq!(
        org.argv_models(),
        [Some("opus".to_string()), Some("sonnet".to_string())]
    );
}

#[test]
fn a_dispatch_naming_an_issue_with_opus_gets_it() {
    let org = Org::new("one-off");
    let answer = org
        .door
        .handle(
            Some(&org.secretary),
            "dispatch",
            json!({"kind": "code", "task_id": "line", "title": "fix", "project": org.slug,
                   "brief": "The brief.", "issue": 5}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("dispatch: {e:?}"));
    assert_eq!(answer["issue_text"], json!("read"), "{answer}");
    assert_eq!(org.launch_model("line").as_deref(), Some("opus"));
}

#[test]
fn the_approval_and_the_help_show_opus() {
    let org = Org::new("shown");
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let (id, _) = org.propose(&mut belt, "sonnet");
    let range = read_ranges(&org.conn())
        .unwrap()
        .into_iter()
        .find(|r| r["id"] == json!(id))
        .unwrap();
    assert_eq!(range["candidates"][0]["model"], json!("opus"), "{range}");

    let preview = printed(org.tmp.path(), &["range", "approve", &id.to_string()]);
    let line = "  #5 Issue 5 - admitted, Model: opus";
    assert!(
        preview.lines().any(|l| l == line),
        "{line:?} is not in the preview: {preview}"
    );

    let help = printed(org.tmp.path(), &["range", "propose", "--help"]);
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains("`Model: opus` or `Model: sonnet`"),
        "the help names no `Model: opus`: {help}"
    );
}

#[test]
fn the_issue_skill_has_every_issue_name_its_model() {
    init();
    makiba::agents::place_skills().unwrap();
    let path = makiba::agents::plugin_dir().join("skills/issue/SKILL.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "Every Issue carries one line `Model: opus` or `Model: sonnet`",
        "Write `Model: opus` only when one of these holds",
        "Otherwise, and when you are not sure, write `Model: sonnet`",
    ] {
        assert!(text.contains(phrase), "{phrase:?} is not in the skill");
    }
}
