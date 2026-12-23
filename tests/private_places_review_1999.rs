//! Issue 1999: the second reader is denied `/mnt` and the home's `.ssh`, `.aws` and `.docker`
//! too. The same-model reader's settings deny them as every launched agent's do; the other
//! reader has no settings of the kind, and its boundary treats them as denied places: a program
//! installed inside one is given as its own file, never by the folder around it.
//!
//! The door runs in this process on the stand-in base and is called as a worker's tool call, with
//! stand-in readers and a stand-in boundary that records its arguments and runs what follows
//! `--`, as in `tests/review_read_boundary.rs`, whose reading of the mounts this copies.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key's content.
const PERSON_KEY: &str = "7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";

const FINDINGS: &str = "FINDINGS: blocker=0 major=0 minor=0";

/// Where this system mounts other disks, and its two deny rules (macOS: Issue 2617). Spelled here,
/// not taken from the code.
const MOUNT: [&str; 3] = if cfg!(target_os = "macos") {
    ["/Volumes", "Read(//Volumes/**)", "Edit(//Volumes/**)"]
} else {
    ["/mnt", "Read(//mnt/**)", "Edit(//mnt/**)"]
};

/// The places every agent is denied, as its settings name them.
const PLACES: [&str; 4] = [MOUNT[0], "~/.ssh", "~/.aws", "~/.docker"];

/// The deny rules for those places.
const RULES: [&str; 8] = [
    MOUNT[1],
    MOUNT[2],
    "Read(~/.ssh/**)",
    "Edit(~/.ssh/**)",
    "Read(~/.aws/**)",
    "Edit(~/.aws/**)",
    "Read(~/.docker/**)",
    "Edit(~/.docker/**)",
];

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process, with `HOME` moved to
/// `<root>/home`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        let home = root.join("home");
        for (file, text) in [
            (".docker/config.json", "{\"decoy\": \"docker login\"}\n"),
            (".codex/auth.json", "{\"decoy\": \"codex login\"}\n"),
            (".codex/config.toml", "model = \"decoy\"\n"),
        ] {
            let p = home.join(file);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
        }
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_GATE_KEY", root.join("config/makiba/gate.key"));
            std::env::set_var("HOME", &home);
            for v in [
                "CODEX_HOME",
                "CLAUDE_CONFIG_DIR",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_STATE_HOME",
                "XDG_CACHE_HOME",
            ] {
                std::env::remove_var(v);
            }
        }
        root
    })
}

fn home() -> PathBuf {
    root().join("home")
}

/// A stand-in program at `path`: it appends its arguments (one per line, then a line `--`) to
/// `<path>.args`, answers `login status` with `login` and `mcp list` with no server (Issue 2656),
/// and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" -- >> \"$0.args\"\nif [ \"$1\" = login ]; then exit {login}; fi\nif [ \"$1\" = mcp ]; then echo '[]'; exit 0; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// A stand-in boundary at `path`: each call writes its arguments, NUL-separated, to a file
/// `<path>.argv.<pid>` and then runs what follows the first `--`.
fn recording_boundary(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    common::exe::write(
        path,
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$0.argv.$$\"\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
}

/// The argument lists of the calls that started a reader (not the boundary's own `-- true`).
fn reader_calls(path: &Path) -> Vec<Vec<String>> {
    let dir = path.parent().unwrap();
    let prefix = format!("{}.argv.", path.file_name().unwrap().to_string_lossy());
    let mut out: Vec<Vec<String>> = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let bytes = std::fs::read(e.path()).unwrap();
            out.push(
                bytes
                    .split(|b| *b == 0)
                    .filter(|a| !a.is_empty())
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect(),
            );
        }
    }
    out.retain(|a| {
        let i = a.iter().position(|x| x == "--").expect("no -- in a call");
        a.get(i + 1).map(String::as_str) != Some("true")
    });
    out
}

/// Every bind of a bubblewrap argument list whose source lies under `dir`. An option this
/// reading does not know fails the test, so that no option can hide a bind.
fn binds_under(argv: &[String], dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        match a {
            "--" => break,
            "--unshare-pid" | "--unshare-ipc" | "--unshare-uts" | "--unshare-user"
            | "--unshare-cgroup" | "--die-with-parent" | "--new-session" => i += 1,
            "--chdir" | "--proc" | "--dev" | "--tmpfs" | "--dir" => i += 2,
            "--setenv" | "--symlink" => i += 3,
            "--ro-bind" | "--ro-bind-try" | "--bind" | "--bind-try" => {
                let src = PathBuf::from(&argv[i + 1]);
                if src.starts_with(dir) {
                    out.insert(src);
                }
                i += 3;
            }
            other => panic!("an option this test does not read: {other} in {argv:?}"),
        }
    }
    out
}

fn with(p: &Path, ext: &str) -> PathBuf {
    PathBuf::from(format!("{}.{ext}", p.display()))
}

struct Org {
    state: PathBuf,
    worker: String,
    w: Option<StateWriter>,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>` and a worker key.
fn org(task: &str) -> Org {
    let root = root().to_path_buf();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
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
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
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
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);
    Org {
        state,
        worker,
        w: Some(w),
    }
}

impl Org {
    fn review(&mut self, other: &Path, same: &Path, boundary: &Path) -> Value {
        drop(self.w.take());
        let door = Door::new(
            StateWriter::open(&self.state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        )
        .with_review_programs(other.to_path_buf(), same.to_path_buf())
        .with_review_boundary(boundary.to_path_buf());
        door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "diff"}),
            None,
            true,
        )
        .unwrap()
    }
}

/// The fresh session's settings deny every place, in both sandbox lists and by every rule.
#[test]
fn the_fresh_readers_settings_deny_them_too() {
    let mut o = org("pp1");
    let other = o.state.join("bin/nowhere/codex");
    let same = o.state.join("bin/same/claude");
    let boundary = o.state.join("bin/boundary/bwrap");
    let a = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1", "name": "Read", "input": {"file_path": "MAKIBA_REVIEW.diff"}}]}});
    let u = json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "u1", "is_error": false, "content": "x"}]}});
    let r = json!({"type": "result", "subtype": "success", "is_error": false, "result": FINDINGS});
    std::fs::create_dir_all(same.parent().unwrap()).unwrap();
    std::fs::write(with(&same, "out"), format!("{a}\n{u}\n{r}\n")).unwrap();
    stand_in(
        &same,
        0,
        "prev=; for a in \"$@\"; do [ \"$prev\" = --settings ] && cp \"$a\" \"$0.settings\"; prev=$a; done\ncat > /dev/null; cat \"$0.out\"",
    );
    recording_boundary(&boundary);
    let v = o.review(&other, &same, &boundary);
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let settings: Value =
        serde_json::from_str(&std::fs::read_to_string(with(&same, "settings")).unwrap()).unwrap();
    let list = |pointer: &str| -> Vec<String> {
        settings
            .pointer(pointer)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(String::from))
            .collect()
    };
    for name in ["denyRead", "denyWrite"] {
        let named = list(&format!("/sandbox/filesystem/{name}"));
        for p in PLACES {
            assert!(named.iter().any(|n| n == p), "{name} lacks {p}: {settings}");
        }
    }
    let deny = list("/permissions/deny");
    for rule in RULES {
        assert!(deny.iter().any(|d| d == rule), "no {rule}: {settings}");
    }
}

/// The other reader installed under the home's `.docker` is given its own file, not the folder
/// it lies in, nor the login beside it.
#[test]
fn a_reader_installed_inside_a_private_place_is_given_only_its_file() {
    let mut o = org("pp2");
    let other = home().join(".docker/bin/codex");
    let same = o.state.join("bin/same/claude");
    let boundary = o.state.join("bin/boundary/bwrap");
    let c = json!({"type": "item.completed", "item": {"type": "command_execution", "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}});
    let m = json!({"type": "item.completed", "item": {"type": "agent_message", "text": FINDINGS}});
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(with(&other, "out"), format!("{c}\n{m}\n")).unwrap();
    stand_in(&other, 0, "cat \"$0.out\"");
    stand_in(&same, 0, "cat > /dev/null; exit 1");
    recording_boundary(&boundary);
    let v = o.review(&other, &same, &boundary);
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    // It is started to name its tool servers (Issue 2656), then once to read.
    let started = reader_calls(&boundary);
    let to = |act: &str| {
        let is = |a: &&Vec<String>| {
            let i = a.iter().position(|x| x == "--").unwrap();
            a.get(i + 2).is_some_and(|x| x == act)
        };
        started.iter().filter(is).count()
    };
    assert_eq!((to("mcp"), to("exec")), (1, 1), "{started:?}");
    assert_eq!(started.len(), 2, "{started:?}");
    let docker = home().join(".docker");
    for argv in &started {
        assert_eq!(
            binds_under(argv, &docker),
            BTreeSet::from([other.clone()]),
            "{argv:?}"
        );
    }
}
