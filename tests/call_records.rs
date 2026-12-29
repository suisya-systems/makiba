//! Each call keeps its own record in the check after a call: what a file call wrote stays its own
//! whatever call comes after it. For apply_patch, Write, Edit and MultiEdit alike.
//!
//! The harness is a small copy of tests/failed_call_effects_2956.rs's: the built hook is driven
//! with the payloads an agent's CLI sends, and this test writes the bytes a tool or a command
//! leaves.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{blob_id, certified};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PATCH: &str = "apply_patch";
const START: &str = "one\ntwo\n";
/// What each call of `asking` gives from `START`.
const ASKED: &str = "one\nTWO\n";
const GOOD: &str = "PostToolUse";
const BAD: &str = "PostToolUseFailure";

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
    /// A run whose base holds `START` at a.txt, b.txt and c.txt.
    fn new() -> Run {
        let root = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(root.path()).unwrap();
        let (repo, state, tree) = (at.join("repo"), at.join("state"), at.join("tree"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(repo.join(name), START).unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        Run {
            gitdir,
            tree,
            dir,
            root,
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
        assert_eq!(code, 0, "{event} of {tool} {id}: {err}");
    }

    /// A whole call: `text` is what `rel` holds when it ends, if the call or a command wrote it.
    fn call(
        &self,
        end: &str,
        (tool, input): &(&str, Value),
        id: &str,
        wrote: Option<(&str, &str)>,
    ) {
        self.passes("PreToolUse", tool, input, id);
        if let Some((rel, text)) = wrote {
            std::fs::write(self.tree.join(rel), text).unwrap();
        }
        self.passes(end, tool, input, id);
    }

    /// Runs `calls` while a Write of c.txt is under way, so that they are judged together at its
    /// end, whatever the answer to it is.
    fn together(&self, calls: impl FnOnce()) {
        let input = self.write("c.txt", ASKED);
        self.passes("PreToolUse", "Write", &input, "toolu_first");
        calls();
        std::fs::write(self.tree.join("c.txt"), ASKED).unwrap();
        self.hook(GOOD, "Write", &input, "toolu_first");
        assert_eq!(self.read("c.txt"), ASKED);
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.tree.join(rel)).unwrap()
    }

    fn holds(&self, text: &str) -> bool {
        let raw = blob_id(text.as_bytes());
        certified(&self.dir).iter().any(|c| c.raw == raw)
    }

    fn write(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "content": content})
    }

    /// The calls that give `ASKED` at `rel`, which holds `START`.
    fn asking(&self, rel: &str) -> [(&'static str, Value); 4] {
        let at = self.tree.join(rel);
        let edit = json!({"old_string": "two", "new_string": "TWO"});
        let body =
            format!("*** Begin Patch\n*** Update File: {rel}\n@@\n-two\n+TWO\n*** End Patch");
        [
            (PATCH, json!({"command": body})),
            ("Write", self.write(rel, ASKED)),
            (
                "Edit",
                json!({"file_path": at, "old_string": "two", "new_string": "TWO"}),
            ),
            ("MultiEdit", json!({"file_path": at, "edits": [edit]})),
        ]
    }
}

/// Two calls that succeed one after the other, each on its own file: both files keep their bytes.
#[test]
fn each_of_two_calls_keeps_its_own_file() {
    for k in 0..4 {
        let r = Run::new();
        r.together(|| {
            for rel in ["a.txt", "b.txt"] {
                r.call(GOOD, &r.asking(rel)[k], "toolu_own", Some((rel, ASKED)));
            }
        });
        let tool = r.asking("a.txt")[k].0;
        assert_eq!(r.read("a.txt"), ASKED, "{tool}");
        assert_eq!(r.read("b.txt"), ASKED, "{tool}");
        assert!(r.holds(ASKED), "{tool}");
    }
}

/// A call that succeeded, a command's write on its file, and a call that failed: the file has the
/// bytes of the one that succeeded.
#[test]
fn a_file_goes_back_to_the_bytes_of_the_call_that_wrote_it() {
    const OWN: &str = "zero\ntwo\n";
    for k in 0..4 {
        let r = Run::new();
        // A patch's record has a name of its own, so the call before a patch is a patch.
        let first = match k {
            0 => (
                PATCH,
                json!({"command": "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+zero\n*** End Patch"}),
            ),
            _ => ("Write", r.write("a.txt", OWN)),
        };
        r.together(|| {
            r.call(GOOD, &first, "toolu_own", Some(("a.txt", OWN)));
            let command = ("Bash", json!({"command": "true"}));
            let theirs = Some(("a.txt", "command\ntwo\n"));
            r.call(GOOD, &command, "toolu_command", theirs);
            r.call(BAD, &r.asking("a.txt")[k], "toolu_own", None);
        });
        assert_eq!(r.read("a.txt"), OWN, "{}", r.asking("a.txt")[k].0);
    }
}
