//! Issue 2956, diff review round 1: what an earlier call leaves, or is refused for, stays also where
//! a command makes the file again with the bytes from before both, and where two calls in a row
//! failed; and a command's staged write beside them stops the run.
//!
//! The harness is a small copy of tests/failed_call_effects_2956.rs's.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PATCH: &str = "apply_patch";
const START: &str = "one\ntwo\n";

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
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    /// Removed when the run is dropped.
    root: tempfile::TempDir,
}

impl Run {
    /// A run whose base holds `START` at a.txt and at b.txt, with a Write of b.txt open, which keeps
    /// every other end from being judged before `last`.
    fn new() -> Run {
        let root = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(root.path()).unwrap();
        let (repo, state, tree) = (at.join("repo"), at.join("state"), at.join("tree"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for name in ["a.txt", "b.txt"] {
            std::fs::write(repo.join(name), START).unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        let r = Run {
            gitdir,
            tree,
            dir,
            root,
        };
        r.pre("Write", &r.write("b.txt", "b\n"), "toolu_other");
        r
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
            .env("HOME", self.root.path())
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn passes(&self, event: &str, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook(event, tool, input, id);
        assert_eq!(code, 0, "{event} of {id}: {err}");
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        self.passes("PreToolUse", tool, input, id);
    }

    /// A whole call of `tool` at a.txt that fails, with `left` there at its end.
    fn fails(&self, tool: &str, input: &Value, id: &str, left: Option<&str>) {
        self.pre(tool, input, id);
        self.put(left);
        self.passes("PostToolUseFailure", tool, input, id);
    }

    /// A whole Bash call that puts `text` at a.txt.
    fn command(&self, text: &str, id: &str) {
        self.pre("Bash", &look(), id);
        self.put(Some(text));
        self.passes("PostToolUse", "Bash", &look(), id);
    }

    fn put(&self, text: Option<&str>) {
        let at = self.tree.join("a.txt");
        match text {
            Some(text) => std::fs::write(at, text).unwrap(),
            None => std::fs::remove_file(at).unwrap(),
        }
    }

    fn read(&self) -> Option<String> {
        std::fs::read_to_string(self.tree.join("a.txt")).ok()
    }

    /// The answer at the end of the Write of b.txt, which judges all the calls.
    fn last(&self) -> (i32, String) {
        std::fs::write(self.tree.join("b.txt"), "b\n").unwrap();
        let input = self.write("b.txt", "b\n");
        self.hook("PostToolUse", "Write", &input, "toolu_other")
    }

    fn write(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "content": content})
    }

    /// A call of each tool that changes a.txt.
    fn asking(&self) -> [(&'static str, Value); 4] {
        let at = self.tree.join("a.txt");
        let body = "*** Begin Patch\n*** Update File: a.txt\n@@\n-two\n+TWO\n*** End Patch";
        let edit = json!({"old_string": "two", "new_string": "TWO"});
        [
            (PATCH, json!({"command": body})),
            ("Write", self.write("a.txt", "one\nTWO\n")),
            (
                "Edit",
                json!({"file_path": at, "old_string": "two", "new_string": "TWO"}),
            ),
            ("MultiEdit", json!({"file_path": at, "edits": [edit]})),
        ]
    }
}

fn look() -> Value {
    json!({"command": "true"})
}

/// Runs `case` for each of the four tools with false and with true, all of them also where one
/// fails.
fn each_tool(case: impl Fn(usize, bool) + Sync) {
    std::thread::scope(|s| {
        for n in 0..4 {
            for c in [false, true] {
                let case = &case;
                s.spawn(move || case(n, c));
            }
        }
    });
}

/// A failed call that found no file, and a command that then made it with the bytes from before the
/// calls, cost an earlier call nothing; with no earlier call those bytes are accepted.
#[test]
fn a_file_made_again_as_it_was_costs_an_earlier_call_nothing() {
    each_tool(|n, earlier| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, an earlier call: {earlier}");
        let own = "zero\none\ntwo\n";
        if earlier {
            let first = r.write("a.txt", own);
            r.pre("Write", &first, "toolu_first");
            r.put(Some(own));
            r.passes("PostToolUse", "Write", &first, "toolu_first");
        }
        r.fails(tool, input, "toolu_file", None);
        r.command(START, "toolu_bash");
        let (code, err) = r.last();
        assert_eq!(code, if earlier { 2 } else { 0 }, "{case}: {err}");
        let stands = if earlier { own } else { START };
        assert_eq!(r.read().as_deref(), Some(stands), "{case}: {err}");
    });
}

/// A failed call that is refused for the bytes a command left in its span is refused also where
/// another failed call after it found the file as it was before both; a staged write of the command
/// stops the run.
#[test]
fn a_failed_calls_refusal_stays_after_another_failed_call() {
    each_tool(|n, staged| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, staged: {staged}");
        r.pre("Bash", &look(), "toolu_bash");
        r.fails(tool, input, "toolu_first", Some("command\n"));
        if staged {
            git(&r.tree, &["add", "a.txt"]);
        }
        r.put(Some(START));
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        r.fails(tool, input, "toolu_file", Some(START));
        let (code, err) = r.last();
        assert_eq!(code, 2, "{case}: {err}");
        assert!(err.contains("a.txt"), "{case}: {err}");
        assert_eq!(!stops(&r.dir).is_empty(), staged, "{case}: {err}");
    });
}

/// So is an earlier call that succeeded and is refused for the bytes a command left in its span, and
/// the command's staged write stops the run there too.
#[test]
fn a_staged_write_beside_an_earlier_call_stops_the_run_after_a_failed_call() {
    each_tool(|n, staged| {
        let r = Run::new();
        let (tool, input) = &r.asking()[n];
        let case = format!("{tool}, staged: {staged}");
        let first = r.write("a.txt", "first\n");
        r.pre("Bash", &look(), "toolu_bash");
        r.pre("Write", &first, "toolu_first");
        r.put(Some("command\n"));
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        if staged {
            git(&r.tree, &["add", "a.txt"]);
        }
        r.put(Some(START));
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        r.fails(tool, input, "toolu_file", Some(START));
        let (code, err) = r.last();
        assert_eq!(code, 2, "{case}: {err}");
        assert_eq!(!stops(&r.dir).is_empty(), staged, "{case}: {err}");
    });
}
