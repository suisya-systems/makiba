//! A declared generator's new files are kept only against a complete state (step S-27).
//!
//! The state the check after each call (`makiba hook tracked-files`) compares with says, in its
//! field `beside`, whether it was complete when it was taken: the names of the run's processes that
//! were there, or null where that is not known. Only against an empty list is a generator's new file
//! kept and certified; otherwise it is removed, and the refusal says what to do.
//!
//! The harness drives the built hook as tests/call_record_end.rs does; what a command writes, the
//! test writes. The field is set by hand where the decision is the subject, so that it is judged on
//! every system. The cases with a real process are of macOS.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{blob_id, certified, stops};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[path = "common/look_again.rs"]
mod look_again;

/// The line the person declared as a generator.
const GEN: &str = "./generate";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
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
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "-A"]);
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
        let r = Run {
            gitdir,
            tree,
            dir,
            home,
            _root: temp,
        };
        r.pre("Read", "", "toolu_first");
        r
    }

    /// The built hook on the call `id`: its exit code and its standard error.
    fn event(&self, event: &str, tool: &str, command: &str, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": {"command": command},
            "tool_use_id": id, "cwd": self.tree, "session_id": "s", "prompt_id": "p1",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "tracked-files"])
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", &self.home)
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("MAKIBA_GENERATORS", json!([GEN]).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that reads no input may have closed it.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes());
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn pre(&self, tool: &str, command: &str, id: &str) {
        let (code, err) = self.event("PreToolUse", tool, command, id);
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    /// A whole call of the generator, in whose span the new file `rel` is written, when one is
    /// named. Before that the state's `beside` is set as `beside` says, when it says anything.
    fn generate(&self, rel: Option<&str>, beside: Option<&Beside>) -> (i32, String) {
        self.pre("Bash", GEN, "toolu_generate");
        if let Some(beside) = beside {
            self.say(beside);
        }
        if let Some(rel) = rel {
            std::fs::write(self.tree.join(rel), format!("{rel}\n")).unwrap();
        }
        self.event("PostToolUse", "Bash", GEN, "toolu_generate")
    }

    /// Sets the field `beside` of the state the check last accepted.
    fn say(&self, beside: &Beside) {
        let at = self.dir.join("state.json");
        let mut state: Value = serde_json::from_slice(&std::fs::read(&at).unwrap()).unwrap();
        match beside {
            Beside::Is(value) => state["beside"] = value.clone(),
            Beside::Missing => {
                state.as_object_mut().unwrap().remove("beside");
            }
        }
        std::fs::write(&at, state.to_string()).unwrap();
    }

    /// `generate`, whose new file must be removed, with no certificate, and the call refused.
    fn held_back(&self, rel: &str, beside: Option<&Beside>) -> String {
        let (code, err) = self.generate(Some(rel), beside);
        assert_eq!(code, 2, "{rel} is refused: {err}");
        assert!(err.contains(rel), "{err}");
        assert!(!self.tree.join(rel).exists(), "{rel} is removed");
        assert!(!self.vouched(rel), "{rel} is not certified");
        assert!(stops(&self.dir).is_empty(), "a refusal, not a stop");
        err
    }

    /// `generate`, whose new file must be kept, with a certificate; in a `once_more` alone.
    fn kept(&self, rel: &str) {
        let (code, err) = self.generate(Some(rel), None);
        look_again::answered(code, &err);
        assert_eq!(code, 0, "{rel} is kept: {err}");
        assert!(self.tree.join(rel).exists(), "{rel} stays");
        assert!(self.vouched(rel), "{rel} is certified");
    }

    fn vouched(&self, rel: &str) -> bool {
        let raw = blob_id(format!("{rel}\n").as_bytes());
        certified(&self.dir).iter().any(|c| c.raw == raw)
    }
}

/// What the state's field `beside` is made to say.
enum Beside {
    Is(Value),
    Missing,
}

/// A process that runs until it is ended; ended and waited for when dropped.
struct Running(Child);

impl Running {
    /// Starts `command`, which must run `cat` in the end, and waits until that answers.
    fn start(command: &mut Command) -> Running {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(b"there\n").unwrap();
        let out = child.stdout.take().unwrap();
        let running = Running(child);
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).unwrap();
        assert_eq!(line, "there\n", "the process did not start");
        running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Against a state that names a process, a generator's new file is not kept, and the refusal names
/// it. The next run, against a state that names none, keeps it.
#[test]
fn a_state_with_a_name_beside_it_keeps_no_new_file() {
    look_again::once_more(with_a_name_beside_it);
}

fn with_a_name_beside_it() {
    let r = Run::new();
    let err = r.held_back("new.txt", Some(&Beside::Is(json!(["some-server"]))));
    assert!(err.contains("some-server"), "the process is named: {err}");
    assert!(err.contains("run the generator again"), "{err}");
    r.kept("new.txt");
}

/// The same against a state that does not know, and one an older binary saved.
#[test]
fn a_state_that_does_not_say_keeps_no_new_file() {
    look_again::once_more(with_a_state_that_does_not_say);
}

fn with_a_state_that_does_not_say() {
    let r = Run::new();
    for beside in [Beside::Is(Value::Null), Beside::Missing] {
        let err = r.held_back("new.txt", Some(&beside));
        assert!(err.contains("could not tell"), "{err}");
        assert!(err.contains("run the generator again once"), "{err}");
    }
    r.kept("new.txt");
}

/// A process that is none of the run's does not count.
#[test]
fn a_complete_state_keeps_the_new_file() {
    look_again::once_more(with_a_complete_state);
}

fn with_a_complete_state() {
    let r = Run::new();
    let _other = Running::start(Command::new("/bin/cat").current_dir(&r.tree));
    r.kept("new.txt");
}

/// A generator that ran with success and made nothing new need not run again, whatever the state
/// says: its line leaves the lines to run again.
#[test]
fn a_generator_that_makes_nothing_new_is_not_asked_for_again() {
    let r = Run::new();
    let again = r.dir.join("rerun.json");
    for beside in [json!(["some-server"]), Value::Null] {
        let lines = json!({"lines": [GEN], "told": 0, "looks": 0});
        std::fs::write(&again, lines.to_string()).unwrap();
        let (code, err) = r.generate(None, Some(&Beside::Is(beside)));
        assert_eq!(code, 0, "{err}");
        assert!(!again.exists(), "the line is taken out");
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use makiba::hooks::tracked_files::{calls_ended, open_calls};

    /// A line of the worker's own.
    const LINE: &str = "./work";

    /// A process in the run's boundary: it may write everything but the check's folder.
    fn of_the_run(r: &Run) -> Running {
        let profile = format!(
            "(version 1)(allow default)(deny file-write* (subpath {:?}))",
            r.dir.to_str().unwrap()
        );
        Running::start(
            Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &profile, "/bin/cat"])
                .current_dir(&r.tree),
        )
    }

    /// A process of the run counts until it ends.
    #[test]
    fn a_process_of_the_run_counts_until_it_ends() {
        look_again::once_more(until_it_ends);
    }

    fn until_it_ends() {
        let r = Run::new();
        r.pre("Bash", LINE, "toolu_line");
        let running = of_the_run(&r);
        let (code, err) = r.event("PostToolUse", "Bash", LINE, "toolu_line");
        assert_eq!(code, 0, "{err}");
        let err = r.held_back("new.txt", None);
        look_again::answered(2, &err);
        assert!(err.contains("still there: cat."), "{err}");
        drop(running);
        r.kept("new.txt");
    }

    /// The same where the call that began before it was ended with its terminal.
    #[test]
    fn a_process_of_the_run_counts_after_a_relaunch() {
        look_again::once_more(after_a_relaunch);
    }

    fn after_a_relaunch() {
        let r = Run::new();
        r.pre("Bash", LINE, "toolu_line");
        let running = of_the_run(&r);
        calls_ended(&r.dir, &open_calls(&r.dir)).unwrap();
        let err = r.held_back("new.txt", None);
        look_again::answered(2, &err);
        assert!(err.contains("still there: cat."), "{err}");
        drop(running);
        r.kept("new.txt");
    }
}
