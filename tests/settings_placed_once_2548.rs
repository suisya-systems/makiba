//! Issue 2548: a relaunch never opens the settings file of the worker that is still running. A
//! run's settings file is the one its earlier worker's hook reads at every call, and that worker's
//! terminal is ended only after the relaunch is prepared; so the file is put in place once, whole,
//! with its read lists in it.
//!
//! - A relaunch whose preparation is refused leaves the file as it was, and the hook
//!   `worker-boundary` of the worker still running goes on refusing a file held for the person's
//!   answer.
//! - Over many relaunches, no content of the file ever read lets the held file, the door files or
//!   the secretary's folder be read, or names another file as the read scope; and nothing but the
//!   file itself is left as a launch's settings.
//!
//! `Prepare` runs in this process, with no base: a document run of the test agent. One home per
//! test process, set before any test reads the environment; the state folder and the workplaces lie
//! under it, as `~/.local/state/makiba` does.

use makiba::agents::read_scope::{self, Lists};
use makiba::base::BaseDenies;
use makiba::daemon::launch::add_relaunch;
use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const TASK: &str = "t1";
/// Preparations the reader watches in one test.
const RELAUNCHES: usize = 40;

/// The home of this test process, made and named in the environment once.
fn home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let home = root.join("home");
        for d in [".local/state", ".cargo/bin", "work"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this process reads the environment: each test
        // waits on this initialiser first.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
        home
    })
}

struct Org {
    state: PathBuf,
    work: PathBuf,
    w: StateWriter,
    prepare: Prepare,
}

impl Org {
    /// A document run `TASK` of project p whose first launch is prepared, with a file held for the
    /// person's answer.
    fn new() -> Org {
        let new = |under: &str| {
            let dir = tempfile::tempdir_in(home().join(under)).unwrap().keep();
            std::fs::canonicalize(dir).unwrap()
        };
        let (state, work) = (new(".local/state"), new("work"));
        for d in ["transfers/1", "secretary", "doors"] {
            std::fs::create_dir_all(state.join(d)).unwrap();
        }
        std::fs::write(state.join("transfers/1/big.json"), "held").unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            status: Some("suspended"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'first', 'document', 'fake',
                         'the brief', ?2, 'worktree_ready')",
                [TASK, &work.to_string_lossy()],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "run_taken",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": TASK, "spawn_id": "first"})),
            run_task_id: Some(TASK),
            ..Default::default()
        })
        .unwrap();
        let places = Places {
            workers: state.join("workers"),
            docs: state.join("docs"),
            repos: state.join("repos"),
            settings: state.join("settings"),
            state_db: state.join("state.db"),
        };
        let org = Org {
            prepare: Prepare::new(places, BaseDenies::default()),
            state,
            work,
            w,
        };
        assert_eq!(org.prepare.pass(&org.w).unwrap(), [TASK]);
        org
    }

    fn file(&self) -> PathBuf {
        self.state.join("settings").join(format!("{TASK}.json"))
    }

    fn held(&self) -> PathBuf {
        self.state.join("transfers/1/big.json")
    }

    /// A relaunch of the run, taken by makibad: its spawn id.
    fn relaunch(&self) -> String {
        let from = self
            .w
            .conn()
            .query_row("SELECT max(id) FROM run_launch", [], |r| r.get(0))
            .unwrap();
        add_relaunch(&self.w, from, None, "makibad").unwrap()
    }

    /// Whether the hook `worker-boundary` of the run's worker lets its Read tool read `path`; the
    /// scope it reads is the file its launch named.
    fn hook_reads(&self, path: &Path) -> bool {
        let payload = json!({"tool_name": "Read", "tool_input": {"file_path": path}});
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "worker-boundary"])
            .env("CLAUDE_PROJECT_DIR", &self.work)
            .env(read_scope::VAR, self.file())
            .current_dir(&self.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        match out.status.code() {
            Some(0) => true,
            Some(2) => false,
            _ => panic!("{out:?}"),
        }
    }

    /// What is wrong with the content `text` of the settings file, for a worker that reads it.
    fn wrong(&self, text: &str) -> Option<String> {
        let v: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return Some(format!("not whole: {e}")),
        };
        let lists = Lists::of(&v, home());
        let open: Vec<PathBuf> = [
            self.held(),
            self.state.join("secretary/notes"),
            self.state.join("doors/t2.mcp.json"),
        ]
        .into_iter()
        .filter(|p| lists.may_read(p))
        .collect();
        if !open.is_empty() {
            return Some(format!("it opens {open:?}"));
        }
        if !lists.may_read(&self.work.join("own")) {
            return Some("it closes the worker's own folder".into());
        }
        let scope = &v["env"][read_scope::VAR];
        (*scope != json!(self.file())).then(|| format!("its scope is {scope}"))
    }
}

/// The preparation of a relaunch is refused after its settings were begun: a read path refused by
/// its credential name leads to the mount root, which no read deny can close. The path names the
/// link itself, since a folder is left out unread where the home lies in one no read list reaches.
/// The worker still running keeps the file it had: its hook refuses the held file, and reads its
/// own folder.
#[test]
fn a_refused_relaunch_leaves_the_running_workers_settings_as_they_were() {
    let org = Org::new();
    let own = org.work.join("own");
    std::fs::write(&own, "x").unwrap();
    let before = std::fs::read_to_string(org.file()).unwrap();
    assert_eq!(org.wrong(&before), None);
    assert!(!org.hook_reads(&org.held()), "open before any relaunch");
    assert!(org.hook_reads(&own));

    org.w
        .append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({
                "project": "p", "key": "read_paths", "value": "~/.cargo/bin/credentials",
            })),
            ..Default::default()
        })
        .unwrap();
    let link = home().join(".cargo/bin/credentials");
    std::os::unix::fs::symlink(read_scope::MOUNT_ROOT, &link).unwrap();
    let spawn = org.relaunch();
    assert!(org.prepare.pass(&org.w).unwrap().is_empty());
    std::fs::remove_file(&link).unwrap();
    let (stage, why): (String, String) = org
        .w
        .conn()
        .query_row(
            "SELECT stage, failed_reason FROM run_launch WHERE spawn_id = ?1",
            [&spawn],
            |r| r.try_into(),
        )
        .unwrap();
    assert_eq!(stage, "failed");
    assert!(why.contains("no read deny can close"), "{why}");

    assert!(
        !org.hook_reads(&org.held()),
        "the running worker's hook lets it read a file held for the person's answer"
    );
    assert!(org.hook_reads(&own));
    let after = std::fs::read_to_string(org.file()).unwrap();
    assert_eq!(after, before, "the running worker's settings changed");
}

/// While relaunches are prepared, one after another, every content the file ever has is a whole
/// launch's; nothing half-prepared is left beside it as a launch's settings.
#[test]
fn no_reader_sees_a_half_prepared_settings_file() {
    let org = Org::new();
    for _ in 0..RELAUNCHES {
        org.relaunch();
    }
    let file = org.file();
    let done = AtomicBool::new(false);
    let seen = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let mut seen: Vec<String> = Vec::new();
            loop {
                let last = done.load(Ordering::SeqCst);
                let text = std::fs::read_to_string(&file).unwrap();
                if !seen.contains(&text) {
                    seen.push(text);
                }
                if last {
                    return seen;
                }
            }
        });
        let ready = org.prepare.pass(&org.w);
        done.store(true, Ordering::SeqCst);
        assert_eq!(ready.unwrap().len(), RELAUNCHES);
        reader.join().unwrap()
    });
    assert!(seen.len() > 1, "the reader saw no relaunch's settings");
    let wrong: Vec<String> = seen.iter().filter_map(|t| org.wrong(t)).collect();
    assert!(
        wrong.is_empty(),
        "{} of {} contents read were not a whole launch's: {}",
        wrong.len(),
        seen.len(),
        wrong[0]
    );
    let left: Vec<PathBuf> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(left, [file]);
}
