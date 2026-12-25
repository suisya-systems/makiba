//! Issue 2806, diff review round 1: what a late post-hook says stays beside a refusal or a stop of
//! the batch it judges itself, out of the stop's record; and a stale Write or Edit whose file a
//! later patch took is told of too.
//!
//! The harness is a small copy of tests/late_posthook_2806.rs's.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{certified, stops};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const START: &str = "one\ntwo\nthree\n";
const AGAIN: &str = "make it again";

fn git(dir: &Path, args: &[&str]) {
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
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    /// Removed when the run is dropped.
    _root: tempfile::TempDir,
}

impl Run {
    fn new() -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), START).unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Run {
            gitdir,
            tree,
            dir,
            home,
            _root: temp,
        }
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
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
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook("PreToolUse", tool, input, id);
        assert_eq!(code, 0, "{id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook("PostToolUse", tool, input, id)
    }

    fn write(&self, content: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "content": content})
    }

    fn put(&self, text: &str) {
        std::fs::write(self.tree.join("a.txt"), text).unwrap();
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.tree.join("a.txt")).unwrap()
    }

    /// Every record in flight made older than the stale limit.
    fn age(&self) {
        for f in std::fs::read_dir(self.dir.join("inflight")).unwrap() {
            let f = f.unwrap().path();
            let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }

    /// A Write gone stale with a whole Bash call in its span; what it leaves is then judged by its
    /// own late post-hook, against the last accepted state.
    fn late_write_beside_bash(&self) -> Value {
        let (write, bash) = (self.write("mine\n"), json!({"command": "true"}));
        self.pre("Write", &write, "toolu_write");
        self.age();
        self.pre("Bash", &bash, "toolu_bash");
        assert_eq!(self.post("Bash", &bash, "toolu_bash").0, 0);
        self.put("not mine\n");
        write
    }
}

/// The late post-hook puts the file back itself: its refusal keeps its words, and says the rest.
#[test]
fn a_refusal_of_the_late_judging_keeps_its_words() {
    let r = Run::new();
    let write = r.late_write_beside_bash();
    let (code, err) = r.post("Write", &write, "toolu_write");
    assert_eq!((code, r.read().as_str()), (2, START), "{err}");
    assert!(err.contains("the change is undone"), "{err}");
    assert!(err.contains(AGAIN), "{err}");
    assert!(certified(&r.dir).is_empty());
    assert!(stops(&r.dir).is_empty());
}

/// The late post-hook stops the run itself, since the bytes were staged: the agent is told both,
/// and the stop's record, which the person's entry is made from, holds none of the words to it.
#[test]
fn a_stop_of_the_late_judging_tells_the_agent_alone() {
    let r = Run::new();
    let write = r.late_write_beside_bash();
    git(&r.tree, &["add", "a.txt"]);
    let (code, err) = r.post("Write", &write, "toolu_write");
    assert_eq!(code, 2);
    assert!(err.contains("the run is stopped"), "{err}");
    assert!(err.contains(AGAIN), "{err}");
    assert!(certified(&r.dir).is_empty());
    let stops = stops(&r.dir);
    assert_eq!(stops.len(), 1);
    let record = stops[0].1.as_ref().unwrap().to_string();
    assert!(!record.contains(AGAIN), "{record}");
    assert!(!record.contains("Write of"), "{record}");
}

/// A stale Write or Edit whose file a later patch took: what the patch left there is not its own,
/// so nothing is certified by it and it is told.
#[test]
fn a_stale_call_whose_file_a_patch_took_is_told() {
    for tool in ["Write", "Edit"] {
        let r = Run::new();
        let mut input = r.write("mine\n");
        if tool == "Edit" {
            let path = r.tree.join("a.txt");
            input = json!({"file_path": path, "old_string": "two", "new_string": "2"});
        }
        r.pre(tool, &input, "toolu_late");
        r.age();
        let add = json!({"command": "*** Begin Patch\n*** Add File: a.txt\n+added\n*** End Patch"});
        r.pre("apply_patch", &add, "toolu_patch");
        r.put("added\n");
        let (code, err) = r.post(tool, &input, "toolu_late");
        assert!(code == 2 && err.contains(AGAIN), "{tool}: {code} {err}");
        assert!(err.contains(&format!("{tool} of a.txt")), "{err}");
        assert!(certified(&r.dir).is_empty(), "{tool}");
        assert_eq!(r.read(), "added\n", "{tool}");
    }
}

/// A patch that took a file from a stale Update, which writes after it: the bytes there start from
/// a source the later patch does not know, so it certifies nothing and is told, whichever ends
/// first.
#[test]
fn a_patch_never_certifies_what_a_stale_update_wrote_after_it() {
    let patch =
        |lines: &str| json!({"command": format!("*** Begin Patch\n{lines}\n*** End Patch")});
    let update = patch("*** Update File: a.txt\n@@\n+more");
    let add = patch("*** Add File: a.txt\n+added");
    for ended_first in [false, true] {
        let r = Run::new();
        // Bytes no file tool wrote, there before the run's first call.
        r.put("stray\n");
        r.pre("apply_patch", &update, "toolu_stale");
        r.age();
        r.pre("apply_patch", &add, "toolu_later");
        r.put("added\n");
        r.put("stray\nmore\n");
        if ended_first {
            r.post("apply_patch", &update, "toolu_stale");
        }
        let (code, err) = r.post("apply_patch", &add, "toolu_later");
        assert!(certified(&r.dir).is_empty(), "ended first {ended_first}");
        assert!(code == 2 && err.contains(AGAIN), "{code} {err}");
        assert_eq!(r.read(), "stray\nmore\n", "ended first {ended_first}");
    }
}

/// The same of a stale Move, whose destination the later patch takes; and of another file the later
/// patch writes in the same call: the whole patch certifies nothing, and both files are named.
#[test]
fn a_patch_that_took_a_file_certifies_none_of_its_files() {
    let patch =
        |lines: &str| json!({"command": format!("*** Begin Patch\n{lines}\n*** End Patch")});
    for (stale, taken) in [
        ("*** Update File: a.txt\n@@\n+more", "a.txt"),
        (
            "*** Update File: a.txt\n*** Move to: moved.txt\n@@\n+more",
            "moved.txt",
        ),
    ] {
        let r = Run::new();
        r.put("stray\n");
        r.pre("apply_patch", &patch(stale), "toolu_stale");
        r.age();
        let later = patch(&format!(
            "*** Add File: {taken}\n+added\n*** Add File: other.txt\n+other"
        ));
        r.pre("apply_patch", &later, "toolu_later");
        std::fs::write(r.tree.join("other.txt"), "other\n").unwrap();
        std::fs::write(r.tree.join(taken), "added\n").unwrap();
        // The stale patch writes last.
        std::fs::write(r.tree.join(taken), "stray\nmore\n").unwrap();
        if taken != "a.txt" {
            std::fs::remove_file(r.tree.join("a.txt")).unwrap();
        }
        let (code, err) = r.post("apply_patch", &later, "toolu_later");
        let certs = certified(&r.dir);
        assert!(certs.is_empty(), "{taken}: {certs:?}");
        assert!(code == 2 && err.contains(AGAIN), "{taken}: {code} {err}");
        for name in [taken, "other.txt"] {
            assert!(err.contains(&format!("apply_patch of {name}")), "{err}");
        }
    }
}
