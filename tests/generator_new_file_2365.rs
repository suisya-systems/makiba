//! Issue 2365: a project whose tools write new files from the shell can proceed under the run-time
//! refusal of Issue 2364. The person declares, per project, the exact Bash command lines that are
//! its generators (`config set generators`); a code worker's launch settings carry them as
//! `MAKIBA_GENERATORS`; and the check after a call (`makiba hook tracked-files`) keeps a new file
//! such a call wrote, certified so that the push lets it through, when no other Bash call may have
//! written it. The same file made by an undeclared heredoc is still removed and the call refused,
//! naming the file; so is one made beside an undeclared call, or by a line that is not the
//! declared one byte for byte. A file git ignored under a whole ignored folder before the batch,
//! that a declared generator exposes by changing the ignore rules, still stops the run and is not
//! certified.
//!
//! The hook harness is a copy of tests/bash_new_file_apply_2364.rs's: the built hook driven with
//! the payloads Claude Code sends, around a Bash line this test runs by `bash -c` in the worktree.
//! The declaration and its delivery run in this process: the door with the person's or the
//! secretary's key, and a code run's launch prepared by `Prepare` (as tests/run_keep_dir.rs).

use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::{Places, Prepare};
use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[path = "common/look_again.rs"]
mod look_again;

/// The generator the project declares: it makes `gen/out.txt`.
const GEN: &str = "sh gen.sh";
/// A generator that drops the ignore line for `ignored/` and writes nothing under it.
const UNIGNORE: &str = "sh unignore.sh";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The project: one tracked file, an ignore line for `ignored/`, and the two generator scripts.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "/ignored/\n").unwrap();
        std::fs::write(
            repo.join("gen.sh"),
            "mkdir -p gen\nprintf 'made\\n' > gen/out.txt\n",
        )
        .unwrap();
        std::fs::write(repo.join("unignore.sh"), "printf '' > .gitignore\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// What the hook said: its exit code and standard error.
#[derive(Debug)]
struct Out {
    code: i32,
    err: String,
}

struct Run {
    task: String,
    branch: String,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    generators: String,
    ids: AtomicU64,
}

/// A run of `task` whose launch declares `generators` (a JSON array, as the settings carry it).
fn run(task: &str, generators: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    run_repo::create(
        &root.join("repos/p"),
        &gitdir,
        &tree,
        &branch,
        "main",
        &hooks,
    )
    .unwrap();
    let dir = makiba::daemon::tracked_files::dir(&hooks, task);
    std::fs::create_dir_all(&dir).unwrap();
    let home = root.join(format!("home-{task}"));
    std::fs::create_dir_all(&home).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"])
        .trim()
        .to_string();
    Run {
        task: task.into(),
        branch,
        hooks,
        gitdir,
        tree,
        dir,
        home,
        base,
        generators: generators.into(),
        ids: AtomicU64::new(0),
    }
}

impl Run {
    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    fn hook(&self, payload: &Value) -> Out {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("MAKIBA_GENERATORS", &self.generators)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        Out {
            code: out.status.code().unwrap_or(-1),
            err: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn payload(&self, event: &str, command: &str, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": "Bash", "tool_input": {"command": command},
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    /// The pre-hook of a Bash call of `command`, which must pass; the call's id.
    fn pre(&self, command: &str) -> String {
        let id = self.id();
        let out = self.hook(&self.payload("PreToolUse", command, &id));
        assert_eq!(out.code, 0, "the pre-hook of {command:?}: {out:?}");
        id
    }

    /// The post-hook of the Bash call `id` of `command`.
    fn post(&self, command: &str, id: &str) -> Out {
        self.hook(&self.payload("PostToolUse", command, id))
    }

    /// `command` run in the worktree, as the Bash tool runs it.
    fn line(&self, command: &str) {
        let status = Command::new("bash")
            .args(["-c", command])
            .current_dir(&self.tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{command} failed");
    }

    /// A whole Bash call: its pre-hook, the line run in the worktree, its post-hook's answer.
    fn bash(&self, command: &str) -> Out {
        let id = self.pre(command);
        self.line(command);
        self.post(command, &id)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    /// What the push says of the branch's head: `None` when it lets it through.
    fn push_check(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            git(&self.tree, &["rev-parse", "HEAD"]).trim(),
            &Ledger::default(),
        )
        .unwrap()
    }

    /// The causes of the run's standing stops.
    fn stops(&self) -> Vec<String> {
        makiba::hooks::tracked_files::stops(&self.dir)
            .into_iter()
            .map(|(id, v)| {
                v.and_then(|v| v["cause"].as_str().map(str::to_string))
                    .unwrap_or(id)
            })
            .collect()
    }
}

fn declared(commands: &[&str]) -> String {
    json!(commands).to_string()
}

#[test]
fn a_declared_generators_new_file_stays_and_the_push_lets_it_through() {
    look_again::once_more(stays_and_is_let_through);
}

fn stays_and_is_let_through() {
    // Each start has a branch, a state and a worktree of its own.
    static STARTS: AtomicU64 = AtomicU64::new(0);
    let task = format!("declared-{}", STARTS.fetch_add(1, Ordering::SeqCst));
    let r = run(&task, &declared(&[GEN]));
    let out = r.bash(GEN);
    look_again::answered(out.code, &out.err);
    assert_eq!(out.code, 0, "the declared generator's call passes: {out:?}");
    assert_eq!(
        std::fs::read_to_string(r.path("gen/out.txt")).unwrap(),
        "made\n",
        "the generated file stays"
    );
    assert!(r.stops().is_empty(), "{:?}", r.stops());
    let out = r.bash("git add gen/out.txt && git commit -qm generated");
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        r.push_check(),
        None,
        "the push lets the generated file through"
    );
}

#[test]
fn the_same_file_made_by_an_undeclared_heredoc_is_refused_naming_it() {
    let r = run("heredoc", &declared(&[GEN]));
    let out = r.bash("mkdir -p gen && cat > gen/out.txt <<'EOF'\nmade\nEOF");
    assert_eq!(out.code, 2, "the heredoc is refused: {out:?}");
    assert!(out.err.contains("gen/out.txt"), "{out:?}");
    assert!(out.err.contains("report blocked"), "{out:?}");
    assert!(!r.path("gen/out.txt").exists(), "the new file is removed");
    assert!(r.stops().is_empty(), "a refusal, not a stop");
}

#[test]
fn a_generator_beside_an_undeclared_call_is_refused_once_both_are_posted() {
    let r = run("beside", &declared(&[GEN]));
    let other = r.pre("true");
    let id = r.pre(GEN);
    r.line(GEN);
    let out = r.post(GEN, &id);
    assert_eq!(
        out.code, 0,
        "nothing is judged while the other call is in flight: {out:?}"
    );
    assert!(r.path("gen/out.txt").exists());
    r.line("true");
    let out = r.post("true", &other);
    assert_eq!(out.code, 2, "judged with the other call: refused: {out:?}");
    assert!(out.err.contains("gen/out.txt"), "{out:?}");
    assert!(!r.path("gen/out.txt").exists(), "the new file is removed");
}

#[test]
fn a_generator_beside_a_stale_undeclared_call_is_refused() {
    let r = run("stale", &declared(&[GEN]));
    let other = r.pre("true");
    // The other call is still running past its stale mark.
    let rec = r.dir.join("inflight").join(format!("{other}.json"));
    let mut v: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
    std::fs::write(&rec, v.to_string()).unwrap();
    let id = r.pre(GEN);
    r.line(GEN);
    let out = r.post(GEN, &id);
    assert_eq!(out.code, 2, "the stale call may have written it: {out:?}");
    assert!(out.err.contains("gen/out.txt"), "{out:?}");
    assert!(!r.path("gen/out.txt").exists(), "the new file is removed");
}

#[test]
fn a_line_that_is_not_the_declared_one_byte_for_byte_is_refused() {
    let r = run("nearly", &declared(&[GEN]));
    let out = r.bash(&format!("{GEN}; true"));
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out.err.contains("gen/out.txt"), "{out:?}");
    assert!(!r.path("gen/out.txt").exists(), "the new file is removed");
}

#[test]
fn a_file_under_an_ignored_folder_a_generator_exposes_stops_the_run_uncertified() {
    let r = run("exposed", &declared(&[UNIGNORE]));
    let out = r.bash("mkdir -p ignored && printf 'old\\n' > ignored/old.txt");
    assert_eq!(out.code, 0, "a file git ignores is not new: {out:?}");
    let out = r.bash(UNIGNORE);
    assert_eq!(out.code, 2, "{out:?}");
    let stops = r.stops();
    assert!(
        stops.iter().any(|c| c.contains("ignored/old.txt")),
        "the run stops naming the exposed file: {stops:?}"
    );
    assert!(r.path("ignored/old.txt").exists(), "nothing is removed");
    let id = makiba::hooks::tracked_files::blob_id(b"old\n");
    assert!(
        !makiba::hooks::tracked_files::certified(&r.dir)
            .iter()
            .any(|c| c.raw == id || c.clean == id),
        "the exposed file's bytes are not certified"
    );
}

/// The door of a state folder with project `p`, and the person's and the secretary's keys.
struct Org {
    state: PathBuf,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let state = root().join("state-org");
        std::fs::create_dir_all(&state).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            state,
            door,
            person,
            secretary,
        }
    }

    fn config(&self, key: &str, args: Value) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(Some(key), "config", args, None, false)
            .map_err(|e| (e.kind, format!("{} {}", e.message, e.hint)))
    }

    fn set(&self, key: &str, value: &str) -> Result<Value, (ErrorKind, String)> {
        self.config(
            key,
            json!({"action": "set", "key": "generators", "project": "p", "value": value}),
        )
    }

    /// A code run `task` of project `p`, prepared: the env of its launch settings.
    fn prepared_env(&self, task: &str) -> Value {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        let tree = root().join("workers/p").join(task);
        let spawn = format!("spawn-{task}");
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'code', 'fake',
                         'the brief', ?3)",
                [task, &spawn, &tree.to_string_lossy()],
            )
            .unwrap();
        w.append_event(&NewEvent {
            kind: "run_taken",
            actor: Some("makibad"),
            payload: Some(&json!({"task_id": task, "spawn_id": spawn})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
        let places = Places::from_env(&self.state);
        let settings = places.settings.clone();
        Prepare::new(places, Stub::new().worker_denies())
            .pass(&w)
            .unwrap();
        let file = settings.join(format!("{task}.json"));
        let v: Value = serde_json::from_slice(
            &std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display())),
        )
        .unwrap();
        v["env"].clone()
    }
}

#[test]
fn the_person_declares_the_generators_and_a_code_workers_launch_carries_them() {
    let org = Org::new();
    let env = org.prepared_env("before");
    assert!(
        env["MAKIBA_TRACKED_DIR"].is_string(),
        "a code worker's launch: {env}"
    );
    assert!(
        env.get("MAKIBA_GENERATORS").is_none(),
        "none declared, none carried: {env}"
    );

    for bad in ["sh gen.sh", "[\"a\\nb\"]", "[\"\"]", "[1]"] {
        let e = org.set(&org.person, bad).unwrap_err();
        assert_eq!(e.0, ErrorKind::Usage, "{bad:?}: {e:?}");
    }
    assert!(
        org.set(&org.secretary, &declared(&[GEN])).is_err(),
        "the secretary cannot declare a generator"
    );
    let set = org
        .set(&org.person, "[\" sh gen.sh \", \"make gen\"]")
        .unwrap();
    let stored = declared(&[GEN, "make gen"]);
    assert_eq!(set["value"], json!(stored), "{set}");
    let got = org
        .config(
            &org.person,
            json!({"action": "get", "key": "generators", "project": "p"}),
        )
        .unwrap();
    assert_eq!(got["value"], json!(stored), "{got}");

    let env = org.prepared_env("after");
    assert_eq!(env["MAKIBA_GENERATORS"], json!(stored), "{env}");
}
