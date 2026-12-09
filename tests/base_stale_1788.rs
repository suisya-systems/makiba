//! Issue 1788: `makibad` answers a worker's "base is stale" itself: it fetches the project's
//! repository as `project` does and tells the worker, so the secretary no longer relays it.
//!
//! `makiba daemon` runs as a child process on the stand-in base; the repository is a bare one
//! under a scratch folder that `MAKIBA_GIT_URL` points at. The worker's key and the secretary's
//! are written before `makibad` starts; while it runs, this test calls the agents' port and reads
//! `state.db` read-only.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The port makibad's standard error (in `log`) says its agents' door listens on (Issue 1174: the
/// test passes `MAKIBA_PORT=0`, so no other process can take a port the test chose); panics with
/// that text if makibad ends first. The cap only stops a hang.
fn door_port(log: &std::path::Path, child: &mut std::process::Child) -> u16 {
    const SAID: &str = "makibad: the agents' door listens on 127.0.0.1:";
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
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
            std::time::Instant::now() < until,
            "watchdog: makibad never named its port: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

struct Org {
    root: PathBuf,
    port: u16,
    secretary: String,
    worker: String,
    daemon: Child,
    _tmp: tempfile::TempDir,
}

impl Drop for Org {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Org {
    /// An organization whose person allowed the owner `acme`, with the repositories
    /// `acme/widget` and `other/widget` (one commit on `main`) under the scratch remote, and a
    /// running `makibad` on the stand-in base.
    fn start() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in [
            "state",
            "bin",
            "home",
            "remote/acme",
            "remote/other",
            "work",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let claude = root.join("bin/claude");
        common::exe::write(&claude, "#!/bin/sh\nexit 1\n");
        let path = std::env::join_paths(std::iter::once(root.join("bin")).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .unwrap();
        for owner in ["acme", "other"] {
            let bare = root.join(format!("remote/{owner}/widget.git"));
            git(
                &root,
                &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
            );
        }
        let work = root.join("work");
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("README"), "one\n").unwrap();
        git(&work, &["add", "README"]);
        git(&work, &["commit", "-q", "-m", "one"]);
        for owner in ["acme", "other"] {
            let bare = root.join(format!("remote/{owner}/widget.git"));
            git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
        }

        // Before makibad starts: the person's setting, and the keys of a secretary and a worker.
        let db = root.join("state/state.db");
        let w = StateWriter::open(&db).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t0", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let set = json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"});
        let r = door.handle(Some(&person), "config", set, None, false);
        assert!(r.is_ok(), "config set allowed_repo_owners: {r:?}");
        drop(door);

        let mut c = makibad::daemon(&root);
        c.env("PATH", &path)
            .env("HOME", root.join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("MAKIBA_STATE_DIR", root.join("state"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_SHARE_DIR", root.join("share"))
            .env("MAKIBA_PERSON_KEY", root.join("elsewhere/person.key"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"))
            .env(
                "MAKIBA_GIT_URL",
                format!("file://{}", root.join("remote").display()),
            )
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_MAX_CONCURRENT_WORKERS", "4");
        for v in [
            "MAKIBA_FAKE_AGENT",
            "MAKIBA_LAUNCH_AGENT",
            "MAKIBA_SECRETARY",
            "MAKIBA_SECRETARY_REMOTE_CONTROL",
            "MAKIBA_GH",
        ] {
            c.env_remove(v);
        }
        let log = root.join("makibad.stderr");
        let daemon = c
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        // The org owns makibad before the wait, so a failed start still stops it.
        let mut org = Org {
            root,
            port: 0,
            secretary,
            worker,
            daemon,
            _tmp: tmp,
        };
        org.port = door_port(&log, &mut org.daemon);
        org
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.root.join("state/state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn repos(&self) -> PathBuf {
        self.root.join("repos")
    }

    /// A tool call on the agents' port: whether it is an error, and the JSON it carries.
    fn tool(&self, key: &str, verb: &str, args: Value) -> (bool, Value) {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": verb, "arguments": args}})
        .to_string();
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let reply: Value = serde_json::from_str(all.split_once("\r\n\r\n").unwrap().1).unwrap();
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or("null");
        (
            result["isError"] == json!(true),
            serde_json::from_str(text).unwrap_or(Value::Null),
        )
    }

    /// The secretary's `project`, accepted; then wait until `makibad` finished that command and
    /// return its row's status and result.
    fn project(&self, slug: &str, repo: &str) -> (String, Value) {
        let before: i64 = self
            .db()
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM commands WHERE verb = 'project'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let (err, answer) = self.tool(
            &self.secretary,
            "project",
            json!({"slug": slug, "repo": repo}),
        );
        assert!(!err, "project {slug} {repo}: {answer}");
        let until = Instant::now() + Duration::from_secs(120);
        loop {
            let row: Option<(String, Option<String>)> = self
                .db()
                .query_row(
                    "SELECT status, result_json FROM commands
                     WHERE verb = 'project' AND actor = 'secretary' AND id > ?1
                       AND status IN ('done', 'failed')
                     ORDER BY id LIMIT 1",
                    [before],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .unwrap();
            if let Some((status, result)) = row {
                // The stored answer line: `{"ok": true, "result": {...}}` or `{"ok": false, "error": {...}}`.
                let line: Value = result
                    .and_then(|j| serde_json::from_str(&j).ok())
                    .unwrap_or(Value::Null);
                let result = match line.get("result") {
                    Some(r) => r.clone(),
                    None => line,
                };
                return (status, result);
            }
            assert!(
                Instant::now() < until,
                "project {slug} {repo} did not finish"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The secretary's `dispatch` of a code task; then wait until `makibad` launched its worker
    /// (the launch's stage), and return that launch's working folder.
    fn dispatch(&self, task: &str, project: &str) -> PathBuf {
        let (err, answer) = self.tool(
            &self.secretary,
            "dispatch",
            json!({"kind": "code", "task_id": task, "title": "Fix", "brief": "Fix it.",
                   "project": project}),
        );
        assert!(!err, "dispatch {task}: {answer}");
        let until = Instant::now() + Duration::from_secs(60);
        loop {
            let row: Option<(String, String, Option<String>)> = self
                .db()
                .query_row(
                    "SELECT l.stage, l.worktree, l.failed_reason
                     FROM run_launch l JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1",
                    [task],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .unwrap();
            if let Some((stage, worktree, failed)) = row {
                assert_ne!(stage, "failed", "the launch of {task} failed: {failed:?}");
                if ["launched", "dialog_passed", "verified"].contains(&stage.as_str()) {
                    return PathBuf::from(worktree);
                }
            }
            assert!(Instant::now() < until, "{task} was not launched");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A new commit on `main` of the remote `acme/widget`; its id.
    fn advance_remote(&self) -> String {
        let work = self.root.join("work");
        std::fs::write(work.join("README"), "two\n").unwrap();
        git(&work, &["commit", "-q", "-am", "two"]);
        let bare = self.root.join("remote/acme/widget.git");
        git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
        git(&work, &["rev-parse", "HEAD"])
    }
}

impl Org {
    /// Rows of `messages` to `recipient`: (sender, kind, body), oldest first.
    fn messages_to(&self, recipient: &str) -> Vec<(String, String, String)> {
        let db = self.db();
        let mut st = db
            .prepare("SELECT sender, kind, body FROM messages WHERE recipient = ?1 ORDER BY id")
            .unwrap();
        st.query_map([recipient], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Wait for a message to `recipient` whose body holds `part`; its body.
    fn wait_message(&self, recipient: &str, part: &str) -> String {
        let until = Instant::now() + Duration::from_secs(120);
        loop {
            if let Some((_, _, body)) = self
                .messages_to(recipient)
                .into_iter()
                .find(|m| m.2.contains(part))
            {
                return body;
            }
            assert!(
                Instant::now() < until,
                "no message to {recipient} with {part:?}: {:?}",
                self.messages_to(recipient)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Wait until no `project` command is `accepted`.
    fn settled(&self) {
        let until = Instant::now() + Duration::from_secs(120);
        loop {
            let open: i64 = self
                .db()
                .query_row(
                    "SELECT COUNT(*) FROM commands WHERE verb = 'project' AND status = 'accepted'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            if open == 0 {
                return;
            }
            assert!(Instant::now() < until, "a project command did not finish");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The secretary registers `widget` and the worker `w-t0` is dispatched into it.
    fn with_worker() -> Org {
        let org = Org::start();
        let (status, result) = org.project("widget", "acme/widget");
        assert_eq!(status, "done", "{result}");
        org.dispatch("t0", "widget");
        org
    }

    fn worker_says(&self, text: &str) -> Value {
        let (err, answer) = self.tool(
            &self.worker,
            "send",
            json!({"to": "secretary", "text": text}),
        );
        assert!(!err, "send {text:?}: {answer}");
        answer
    }
}

/// Both sides of the Issue, the answer: the worker asks for a commit origin has only after the
/// fetch, and makibad tells it with the sha; the secretary hears nothing of it.
#[test]
fn a_worker_asking_for_a_base_that_origin_gains_is_told_by_makibad() {
    let org = Org::with_worker();
    let second = org.advance_remote();
    org.worker_says(&format!(
        "base is stale: need origin/main at or after {second}"
    ));
    let told = org.wait_message(
        "w-t0",
        &format!("origin/main is updated to {second}: run git fetch origin"),
    );
    assert!(
        told.contains("makibad tells you this in the secretary's place"),
        "{told}"
    );
    assert_eq!(
        git(&org.repos().join("widget"), &["rev-parse", "main"]),
        second
    );
    org.settled();
    let secretary = org.messages_to("secretary");
    assert!(
        secretary
            .iter()
            .all(|m| !m.2.contains("base is stale") && !m.2.contains(&second)),
        "the secretary was bothered: {secretary:?}"
    );
}

/// "the latest" is told with the head the clone has.
#[test]
fn the_latest_is_told_with_the_head_of_the_clone() {
    let org = Org::with_worker();
    let second = org.advance_remote();
    org.worker_says("base is stale: need origin/main at or after the latest");
    org.wait_message(
        "w-t0",
        &format!("origin/main is updated to {second}: run git fetch origin"),
    );
}

/// The other side: origin does not hold the sha asked, so the worker is not told it is updated
/// and the secretary is told.
#[test]
fn a_sha_origin_does_not_have_leaves_the_worker_untold_and_tells_the_secretary() {
    let org = Org::with_worker();
    let wanted = "0123456789abcdef0123456789abcdef01234567";
    org.worker_says(&format!(
        "base is stale: need origin/main at or after {wanted}"
    ));
    let told = org.wait_message("secretary", wanted);
    assert!(told.contains("w-t0"), "{told}");
    org.settled();
    assert!(
        org.messages_to("w-t0")
            .iter()
            .all(|m| !m.2.contains("is updated to")),
        "the worker was told: {:?}",
        org.messages_to("w-t0")
    );
}

/// The other side: a fetch that fails tells the secretary, and the worker is not told.
#[test]
fn a_failed_fetch_tells_the_secretary() {
    let org = Org::with_worker();
    std::fs::remove_dir_all(org.root.join("remote/acme/widget.git")).unwrap();
    org.worker_says("base is stale: need origin/main at or after the latest");
    let told = org.wait_message("secretary", "could not be fetched");
    assert!(told.contains("w-t0"), "{told}");
    assert!(
        org.messages_to("w-t0")
            .iter()
            .all(|m| !m.2.contains("is updated to")),
        "the worker was told"
    );
}

/// Today's path stays for everything else: another text, or the same text from the secretary,
/// is a message as before, and no fetch runs.
#[test]
fn another_text_still_reaches_the_secretary_and_runs_no_fetch() {
    let org = Org::with_worker();
    let before: i64 = org
        .db()
        .query_row(
            "SELECT COUNT(*) FROM commands WHERE verb = 'project'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    org.worker_says("the base looks stale to me");
    org.worker_says("base is stale: need origin/main at or after a-b-c");
    let got = org.messages_to("secretary");
    assert!(
        got.iter()
            .any(|m| m.0 == "w-t0" && m.2 == "the base looks stale to me"),
        "{got:?}"
    );
    assert!(
        got.iter()
            .any(|m| m.2 == "base is stale: need origin/main at or after a-b-c"),
        "{got:?}"
    );
    let after: i64 = org
        .db()
        .query_row(
            "SELECT COUNT(*) FROM commands WHERE verb = 'project'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(before, after, "a fetch was started");
}

/// The step is taken out of the secretary's rules and skills: no text the secretary reads names
/// a worker's "base is stale"; the worker's rules still say what to send.
#[test]
fn the_secretarys_text_no_longer_names_the_step_and_the_workers_does() {
    use makiba::agents::{Role as Agent, SKILLS, rules_path, write_rules};
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the other tests of this file read no environment variable of the process.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    let read = |role| {
        write_rules(role).unwrap();
        std::fs::read_to_string(rules_path(role))
            .unwrap()
            .to_lowercase()
    };
    assert!(!read(Agent::Secretary).contains("base is stale"));
    for (path, body) in SKILLS {
        let text = String::from_utf8_lossy(body).to_lowercase();
        assert!(!text.contains("base is stale"), "{path} names the step");
    }
    let worker = read(Agent::Worker);
    assert!(worker.contains("base is stale: need origin/<branch> at or after"));
    assert!(worker.contains("makibad fetches the project's repository and tells you"));
}
