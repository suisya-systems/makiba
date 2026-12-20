//! Issue 2461 (step S-27): a file the person handed over with transfer reaches a tracked path of
//! the worker's worktree through makibad's `place`, with no hand copy and no Bash write.
//!
//! The worker's `place` names the transferred file and a tracked path; makibad, holding the
//! tracked-files check's lock, writes the exact bytes the person approved there and leaves a
//! Write call's record of them, so the check after the worker's next call keeps them and the push
//! sends them. A copy of other bytes, or from another source, is still refused: a plain `cp` by
//! the text check, a name with no transfer recorded for the task, a changed kept copy, a transfer
//! recorded without its blob id, and every path that is not a regular tracked file the check holds.
//!
//! Each test has its own run (`run_repo::create`) of a shared project repository, its own state
//! folder and tracked-files folder, as in tests/push_transferred_files_2187.rs; the built hooks are
//! driven with the payloads Claude Code sends, as in tests/tracked_files_after_2006.rs.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::tracked_files::{Check, Ledger, push_check};
use makiba::db::writer::{RunUpsert, StateWriter, write_event};
use makiba::hooks::tracked_files::{Placing, blob_id, lock, placed};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The tracked file a transfer replaces, as the project has it.
const OLD: &[u8] = b"solid old\n";

/// Bytes of a size the Write tool cannot carry: about 480 KB, binary, with a NUL.
fn big() -> Vec<u8> {
    let mut b = Vec::with_capacity(480_000);
    for i in 0..480_000u32 {
        b.push((i.wrapping_mul(2_654_435_761) >> 13) as u8);
    }
    b[7] = 0;
    b
}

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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The root of the organization's folders and the project `p`, made once per process: a tracked
/// model, an executable script, a tracked link, and an agent settings file that is a link to a
/// tracked file.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join("models")).unwrap();
        std::fs::create_dir_all(repo.join("conf")).unwrap();
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join("models/case.stl"), OLD).unwrap();
        std::fs::write(repo.join("run.sh"), "#!/bin/sh\necho old\n").unwrap();
        // not an executable: only the file's mode in git's tree matters, nothing runs it.
        std::fs::set_permissions(repo.join("run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
        std::fs::write(repo.join("conf/agent.json"), "{}\n").unwrap();
        std::os::unix::fs::symlink("../conf/agent.json", repo.join(".claude/settings.json"))
            .unwrap();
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
        }
        root
    })
}

/// What a hook said: its exit code and standard error.
#[derive(Debug)]
struct Out {
    code: i32,
    err: String,
}

struct Run {
    task: String,
    branch: String,
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    door: Door,
    worker: String,
    secretary: String,
    person: String,
    ids: AtomicU64,
}

/// An `in_use` code run of `task` on `makiba/<task>` made from `main`, with its launch's worktree
/// and kept folder and its tracked-files folder as prepare makes them.
fn run(task: &str) -> Run {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(state.join("secretary")).unwrap();
    let branch = format!("makiba/{task}");
    let tree = root.join("workers/p").join(task);
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), task);
    let hooks = state.join("git-hooks");
    makiba::daemon::run_repo::create(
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
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, tree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let base = git(&root.join("repos/p"), &["rev-parse", "main"]);
    let r = Run {
        task: task.into(),
        branch,
        state: state.clone(),
        gitdir,
        tree,
        dir,
        home,
        base,
        door: Door::new(
            StateWriter::open(&state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        ),
        worker,
        secretary,
        person,
        ids: AtomicU64::new(0),
    };
    // The check takes its first saved state at the worker's first call.
    let out = r.bash("git status --short");
    assert_eq!(out.code, 0, "the first call: {out:?}");
    r
}

impl Run {
    fn path(&self, rel: &str) -> PathBuf {
        self.tree.join(rel)
    }

    fn bytes(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.path(rel)).unwrap()
    }

    fn ask(&self, key: &str, verb: &str, args: Value, tool: bool) -> Response {
        self.door.handle(Some(key), verb, args, None, tool)
    }

    /// The worker's `place` of `name` at `to`.
    fn place(&self, name: &str, to: &str) -> Response {
        self.ask(
            &self.worker,
            "place",
            json!({"task": self.task, "name": name, "to": to}),
            true,
        )
    }

    /// The refusal's message of the worker's `place` of `name` at `to`, which must be refused.
    fn no(&self, name: &str, to: &str, what: &str) -> String {
        refused(&self.place(name, to), what)
    }

    /// The secretary's transfer of `bytes`, put in its folder as `name`, and the person's yes.
    fn transfer(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.state.join("secretary").join(name), bytes).unwrap();
        let r = self.ask(
            &self.secretary,
            "transfer",
            json!({"task": self.task, "file": name, "reason": "released models for the case"}),
            true,
        );
        let v = r.unwrap_or_else(|e| panic!("transfer: {e:?}"));
        let id = v["pending_id"].as_i64().unwrap_or_else(|| panic!("{v}"));
        let r = self.ask(
            &self.person,
            "answer",
            json!({"id": id, "answer": "yes"}),
            false,
        );
        assert!(r.is_ok(), "the person's yes: {r:?}");
        assert!(self.copy(name).exists(), "the kept copy of {name}");
    }

    /// The path of a file the transfer copied.
    fn copy(&self, name: &str) -> PathBuf {
        self.tree.join(".makiba-keep/transferred").join(name)
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    /// The payloads of the task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = ?1
                   AND json_extract(payload_json, '$.task_id') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, self.task.as_str()], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    fn id(&self) -> String {
        format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst))
    }

    /// The tracked-files hook run with `payload`, its variables given to its child alone.
    fn hook(&self, payload: &Value) -> Out {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_GENERATORS")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        hook_out(c, payload)
    }

    fn payload(&self, event: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": "Bash", "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    /// A Bash call's pre-hook alone: its id and answer.
    fn pre(&self, command: &str) -> (String, Out) {
        let id = self.id();
        let out = self.hook(&self.payload("PreToolUse", &json!({"command": command}), &id));
        (id, out)
    }

    fn post(&self, id: &str, command: &str) -> Out {
        self.hook(&self.payload("PostToolUse", &json!({"command": command}), id))
    }

    /// A line run in the worktree as the worker's Bash runs it.
    fn sh(&self, command: &str) {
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

    /// A whole Bash call: its pre-hook (which must pass), the line, its post-hook's answer.
    fn bash(&self, command: &str) -> Out {
        let (id, pre) = self.pre(command);
        assert_eq!(pre.code, 0, "the pre-hook of {command:?}: {pre:?}");
        self.sh(command);
        self.post(&id, command)
    }

    /// `hook worker-boundary`'s answer to the Bash line `command` run from the worktree.
    fn boundary(&self, command: &str) -> Out {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "worker-boundary"])
            .env("CLAUDE_PROJECT_DIR", &self.tree)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("CLAUDE_CODE_TMPDIR")
            .env_remove("CDPATH")
            .current_dir(&self.tree);
        hook_out(
            c,
            &json!({
                "tool_name": "Bash", "cwd": self.tree.to_str().unwrap(),
                "tool_input": {"command": command},
            }),
        )
    }

    fn head(&self) -> String {
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    /// The push check of the worktree's head, with the ledger as it is.
    fn check(&self) -> Check {
        push_check(
            &self.state.join("git-hooks"),
            &self.gitdir,
            &self.task,
            &self.branch,
            &self.base,
            &self.head(),
            &Ledger::read(&self.conn(), &self.task).unwrap(),
        )
        .unwrap()
    }

    fn done_records(&self) -> usize {
        std::fs::read_dir(self.dir.join("done"))
            .map(|d| {
                d.flatten()
                    .filter(|f| f.file_name().to_string_lossy().ends_with(".json"))
                    .count()
            })
            .unwrap_or(0)
    }
}

fn hook_out(mut c: Command, payload: &Value) -> Out {
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The hook may refuse before it has read everything.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    let out = child.wait_with_output().unwrap();
    Out {
        code: out.status.code().unwrap_or(-1),
        err: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// The refusal's message of a door answer.
fn refused(r: &Response, what: &str) -> String {
    match r {
        Ok(v) => panic!("{what} was placed: {v}"),
        Err(e) => e.message.clone(),
    }
}

/// The whole route: a transferred file too large for the Write tool is placed by `place` at the
/// tracked path it replaces; `file_placed` is recorded; the check after the worker's next calls
/// keeps the bytes (a commit included), and the push lets them through. An executable entry
/// keeps its bit. A plain `cp` of the same file is still refused by the text check.
#[test]
fn a_transferred_file_is_placed_at_its_tracked_path_and_kept_and_pushed() {
    let r = run("p1");
    let big = big();
    r.transfer("case.stl", &big);
    // A plain copy is still refused before it runs.
    let out = r.boundary("cp .makiba-keep/transferred/case.stl models/case.stl");
    assert_eq!(out.code, 2, "cp passed the text check: {out:?}");
    assert!(out.err.contains("S-27"), "{}", out.err);
    assert_eq!(r.bytes("models/case.stl"), OLD);

    let v = r
        .place("case.stl", "models/case.stl")
        .unwrap_or_else(|e| panic!("place: {e:?}"));
    assert_eq!(v["to"], json!("models/case.stl"), "{v}");
    assert_eq!(v["blob"], json!(blob_id(&big)), "{v}");
    assert_eq!(v["size"], json!(big.len()), "{v}");
    assert_eq!(r.bytes("models/case.stl"), big);
    let placed = r.events("file_placed");
    assert_eq!(placed.len(), 1, "{placed:?}");
    assert_eq!(placed[0]["blob"], json!(blob_id(&big)), "{placed:?}");
    assert_eq!(placed[0]["to"], json!("models/case.stl"), "{placed:?}");

    // The check after the next call keeps the bytes, and a commit of them stands.
    let out = r.bash("git status --short");
    assert_eq!(out.code, 0, "the next call: {out:?}");
    assert_eq!(r.bytes("models/case.stl"), big);
    let out = r.bash("git add models/case.stl && git commit -qm 'the released model'");
    assert_eq!(out.code, 0, "the commit: {out:?}");
    assert_eq!(r.bytes("models/case.stl"), big);
    assert_eq!(
        git(&r.tree, &["rev-parse", "HEAD:models/case.stl"]),
        blob_id(&big)
    );
    assert!(
        matches!(r.check(), Check::Pass),
        "the push refused the placed bytes"
    );

    // An executable entry keeps its bit.
    let script = b"#!/bin/sh\necho new\n";
    r.transfer("run.sh", script);
    r.place("run.sh", "run.sh")
        .unwrap_or_else(|e| panic!("place run.sh: {e:?}"));
    assert_eq!(r.bytes("run.sh"), script);
    let mode = std::fs::metadata(r.path("run.sh")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o755);
    let out = r.bash("git status --short");
    assert_eq!(out.code, 0, "the next call: {out:?}");
    assert_eq!(r.bytes("run.sh"), script);
}

/// After `place`, a Bash write of the placed path is restored to the placed bytes, as after a
/// Write; and an interruption after the record and before the bytes is completed by the check:
/// it puts the approved bytes in place. A write that fails leaves no record and the file as it was.
#[test]
fn the_check_holds_the_placed_bytes_and_completes_an_interrupted_place() {
    let r = run("p2");
    let big = big();
    r.transfer("case.stl", &big);
    r.place("case.stl", "models/case.stl")
        .unwrap_or_else(|e| panic!("place: {e:?}"));
    let out = r.bash("printf 'by bash\\n' > models/case.stl");
    assert_eq!(out.code, 2, "a Bash write of the placed file: {out:?}");
    assert_eq!(r.bytes("models/case.stl"), big);

    // A write that fails: no record stays, the file is as it was.
    let other = b"other approved bytes\n";
    let before = r.done_records();
    {
        let _l = lock(&r.dir, Duration::from_secs(10)).unwrap();
        let p = Placing {
            rel: "a.txt",
            bytes: other,
            exec: false,
            from: json!({}),
        };
        let got = placed(&r.dir, &p, || Err("the disk is full".into()));
        assert_eq!(got, Err("the disk is full".to_string()));
    }
    assert_eq!(r.done_records(), before);
    assert_eq!(r.bytes("a.txt"), b"alpha\n");

    // Interrupted after the record, before the bytes: the next call puts them in place.
    {
        let _l = lock(&r.dir, Duration::from_secs(10)).unwrap();
        let p = Placing {
            rel: "a.txt",
            bytes: other,
            exec: false,
            from: json!({}),
        };
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = placed(&r.dir, &p, || panic!("makibad stopped"));
        }));
        assert!(stopped.is_err());
    }
    assert_eq!(r.bytes("a.txt"), b"alpha\n");
    // The next call's pre-hook judges the record and restores its bytes (refusing that call).
    let (_, out) = r.pre("git status --short");
    assert_eq!(r.bytes("a.txt"), other, "{out:?}");
    let out = r.bash("git status --short");
    assert_eq!(out.code, 0, "the call after: {out:?}");
    assert_eq!(r.bytes("a.txt"), other);
}

/// A copy of other bytes, or from another source, is refused with nothing written: a name with
/// no transfer recorded for the task (another task's, or a file the worker put in the kept
/// folder), a changed kept copy, a transfer recorded without its blob id, the other task's key
/// and the secretary's.
#[test]
fn other_bytes_or_another_source_are_refused() {
    let r = run("p3");
    let big = big();
    // A file the worker put in the kept folder itself: no transfer recorded.
    std::fs::create_dir_all(r.copy("x").parent().unwrap()).unwrap();
    std::fs::write(r.copy("own.stl"), &big).unwrap();
    let why = r.no("own.stl", "models/case.stl", "a file with no transfer");
    assert!(why.contains("transferred no file named own.stl"), "{why}");
    // Another task's transfer of the name.
    let w = r.writer();
    write_event(
        &w,
        "file_transferred",
        "makibad",
        Some("other"),
        &json!({"task_id": "other", "pending_id": 9, "name": "own.stl", "size": big.len(),
                "blob": blob_id(&big), "to": ".makiba-keep/transferred/own.stl"}),
    )
    .unwrap();
    let why = r.no("own.stl", "models/case.stl", "another task's file");
    assert!(why.contains("transferred no file named own.stl"), "{why}");
    // A transfer recorded before its blob id was kept.
    write_event(
        &w,
        "file_transferred",
        "makibad",
        Some(&r.task),
        &json!({"task_id": r.task, "pending_id": 10, "name": "own.stl", "size": big.len(),
                "blob": null, "to": ".makiba-keep/transferred/own.stl"}),
    )
    .unwrap();
    drop(w);
    let why = r.no("own.stl", "models/case.stl", "a transfer with no blob");
    assert!(why.contains("transfers it again"), "{why}");
    // A changed kept copy.
    r.transfer("case.stl", &big);
    let mut changed = big.clone();
    changed[100] ^= 1;
    std::fs::write(r.copy("case.stl"), &changed).unwrap();
    let why = r.no("case.stl", "models/case.stl", "a changed copy");
    assert!(why.contains("changed since transfer copied it"), "{why}");
    std::fs::write(r.copy("case.stl"), &big).unwrap();
    // The secretary's key, and the key of another task's worker.
    let r2 = r.ask(
        &r.secretary,
        "place",
        json!({"task": r.task, "name": "case.stl", "to": "models/case.stl"}),
        true,
    );
    assert!(r2.is_err(), "the secretary placed: {r2:?}");
    let other = r.ask(
        &r.worker,
        "place",
        json!({"task": "other", "name": "case.stl", "to": "models/case.stl"}),
        true,
    );
    let why = refused(&other, "another task");
    assert!(why.contains("of its own task only"), "{why}");
    assert_eq!(r.bytes("models/case.stl"), OLD);
    assert!(r.events("file_placed").is_empty());
}

/// Every path that is not a regular tracked file the check holds is refused with nothing
/// written: untracked, in the kept folder, a tracked link, the tracked file an agent's settings
/// link to, a folder reached through a planted link, and a file tracked since the check's state.
#[test]
fn a_path_that_is_not_a_regular_tracked_file_the_check_holds_is_refused() {
    let r = run("p4");
    let big = big();
    r.transfer("case.stl", &big);
    let why = r.no("case.stl", "models/new.stl", "an untracked path");
    assert!(why.contains("not a tracked file"), "{why}");
    assert!(!r.path("models/new.stl").exists());
    let why = r.no("case.stl", ".makiba-keep/case.stl", "the kept folder");
    assert!(why.contains("kept folder"), "{why}");
    let why = r.no("case.stl", "link", "a tracked link");
    assert!(why.contains("link"), "{why}");
    assert_eq!(
        std::fs::read_link(r.path("link")).unwrap(),
        Path::new("a.txt")
    );
    let why = r.no("case.stl", "conf/agent.json", "a locked file's target");
    assert!(why.contains("configures the agent"), "{why}");
    assert_eq!(r.bytes("conf/agent.json"), b"{}\n");
    let why = r.no("case.stl", ".claude/settings.json", "a locked file");
    assert!(why.contains("configures the agent"), "{why}");
    // A file tracked since the check's saved state.
    r.sh("printf 'n\\n' > n.txt && git add n.txt");
    let why = r.no("case.stl", "n.txt", "a path the check does not hold");
    assert!(why.contains("does not hold n.txt"), "{why}");
    assert_eq!(r.bytes("n.txt"), b"n\n");
    // A folder replaced by a link to another folder.
    r.sh("mv models models.real && ln -s models.real models");
    let why = r.no("case.stl", "models/case.stl", "a path through a link");
    assert!(why.contains("without following a link"), "{why}");
    assert_eq!(std::fs::read(r.path("models.real/case.stl")).unwrap(), OLD);
    assert!(r.events("file_placed").is_empty());
}

/// While another call runs (its record in flight, fresh or stale) or the run is closed, place
/// writes nothing.
#[test]
fn place_runs_alone_and_only_in_an_open_run() {
    let r = run("p5");
    let big = big();
    r.transfer("case.stl", &big);
    let (id, pre) = r.pre("sleep 0");
    assert_eq!(pre.code, 0, "{pre:?}");
    let why = r.no("case.stl", "models/case.stl", "beside a running call");
    assert!(why.contains("place runs alone"), "{why}");
    // The same record gone stale: the call may still run.
    let f = r.dir.join("inflight").join(format!("{id}.json"));
    let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    v["stale"] = json!(true);
    std::fs::write(&f, v.to_string()).unwrap();
    let why = r.no("case.stl", "models/case.stl", "beside a stale call");
    assert!(why.contains("may still be running"), "{why}");
    assert_eq!(r.bytes("models/case.stl"), OLD);
    let out = r.post(&id, "sleep 0");
    assert_eq!(out.code, 0, "{out:?}");
    // The run closed.
    r.writer()
        .conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
            [&r.task],
        )
        .unwrap();
    let why = refused(&r.place("case.stl", "models/case.stl"), "a closed run");
    assert!(why.contains("completed"), "{why}");
    assert_eq!(r.bytes("models/case.stl"), OLD);
    assert!(r.events("file_placed").is_empty());
}

/// S-27 is held by this test too, and its statement names place.
#[test]
fn s27_names_place_and_is_held_by_this_test() {
    let e = makiba::lines::entry(makiba::lines::S_27);
    assert!(e.statement.contains("place"), "{}", e.statement);
    assert!(
        e.holders.iter().any(|h| matches!(
            h,
            makiba::lines::Holder::Test { file, .. } if *file == "tests/place_transferred_2461.rs"
        )),
        "S-27's holders"
    );
}
