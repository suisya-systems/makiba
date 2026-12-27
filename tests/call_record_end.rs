//! A call's record stays open until its end is seen (step S-27).
//!
//! A Bash call that goes on in the background posts at its launch, and one whose time ran out posts
//! when it is moved there. The check after each call (`makiba hook tracked-files`) keeps a record of
//! such a command until its end is seen: at the end of a turn whose list of background tasks no
//! longer holds it (`makiba hook tracked-files turn-end`, the worker's `Stop` hook), or when makibad
//! ends its terminal. While one is open, a declared generator's new files are not kept, and a file
//! tool's call certifies only its own bytes; the end of a turn says when to run the generator again.
//!
//! The harness drives the built hook with the payloads Claude Code sends, as
//! tests/generator_new_file_2365.rs does; what a command writes, the test writes.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::{
    Placing, blob_id, calls_ended, certified, hold_over, open_calls, placed, stops, write_stop,
};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

#[path = "common/look_again.rs"]
mod look_again;

/// The two lines the person declared as generators.
const GEN: &str = "./generate";
const GEN_TWO: &str = "./generate two";
/// A command of the worker's own.
const LONG: &str = "cargo test";
const TWO_DAYS: u64 = 2 * 86_400_000;
const PATCH: &str = "apply_patch";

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

struct Run {
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    /// Removed when the run is dropped.
    _root: tempfile::TempDir,
}

/// One background call as its post-hook tells it.
struct Call<'a> {
    id: &'a str,
    task: &'a str,
    session: &'a str,
    prompt: &'a str,
    agent: Option<&'a str>,
}

/// The main session's call `id`, whose task is `task`, of the prompt `p1`.
fn call<'a>(id: &'a str, task: &'a str) -> Call<'a> {
    Call {
        id,
        task,
        session: "s",
        prompt: "p1",
        agent: None,
    }
}

impl Run {
    fn new() -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let base = git(&repo, &["rev-parse", "main"]);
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
            hooks,
            gitdir,
            tree,
            dir,
            home,
            base,
            _root: temp,
        };
        r.next();
        r
    }

    /// The built hook with `args` on `input`: its exit code, standard output and standard error.
    fn hook_with(&self, args: &[&str], input: &str, vars: bool) -> (i32, String, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "tracked-files"])
            .args(args)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_TRACKED_DIR")
            .env_remove("MAKIBA_RUN_GIT")
            .env_remove("MAKIBA_RUN_TREE")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .env("HOME", &self.home);
        if vars {
            c.env("MAKIBA_TRACKED_DIR", &self.dir)
                .env("MAKIBA_RUN_GIT", &self.gitdir)
                .env("MAKIBA_RUN_TREE", &self.tree)
                .env("MAKIBA_GENERATORS", json!([GEN, GEN_TWO]).to_string());
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that reads no input may have closed it.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn event(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s", "prompt_id": "p1",
        });
        let (code, _, err) = self.hook_with(&[], &payload.to_string(), true);
        (code, err)
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.event("PreToolUse", tool, input, id);
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.event("PostToolUse", tool, input, id)
    }

    /// The pre-hook of a harmless next call, where what waits is judged.
    fn next(&self) {
        self.pre("Read", &json!({}), "toolu_next");
    }

    /// The post-hook `event` of the background call `c` of `command`, with `input` and `response`.
    fn background_post(
        &self,
        event: &str,
        c: &Call,
        input: &Value,
        response: &Value,
    ) -> (i32, String) {
        let mut payload = json!({
            "hook_event_name": event, "tool_name": "Bash", "tool_input": input,
            "tool_response": response, "tool_use_id": c.id, "cwd": self.tree,
            "session_id": c.session, "prompt_id": c.prompt,
        });
        if let Some(agent) = c.agent {
            payload["agent_id"] = json!(agent);
        }
        let (code, _, err) = self.hook_with(&[], &payload.to_string(), true);
        (code, err)
    }

    /// The launch of the background call `c` of `command`: its pre-hook and its post-hook's answer.
    fn launch(&self, c: &Call, command: &str) -> (i32, String) {
        let input = json!({"command": command, "run_in_background": true});
        self.pre("Bash", &input, c.id);
        let response = json!({"backgroundTaskId": c.task});
        self.background_post("PostToolUse", c, &input, &response)
    }

    /// `launch` of the command `LONG`, which must pass.
    fn long(&self, c: &Call) {
        let (code, err) = self.launch(c, LONG);
        assert_eq!(code, 0, "the launch of {}: {err}", c.id);
    }

    /// The end of a turn of `prompt` whose list holds `tasks`: what the hook answers the agent.
    fn stop(&self, prompt: &str, tasks: &[&str]) -> Option<String> {
        self.stop_of("s", prompt, tasks)
    }

    fn stop_of(&self, session: &str, prompt: &str, tasks: &[&str]) -> Option<String> {
        let tasks: Vec<Value> = tasks
            .iter()
            .map(|t| json!({"id": t, "type": "shell", "status": "running"}))
            .collect();
        self.stop_payload(&json!({
            "hook_event_name": "Stop", "session_id": session, "prompt_id": prompt,
            "stop_hook_active": false, "background_tasks": tasks,
        }))
    }

    fn stop_payload(&self, payload: &Value) -> Option<String> {
        let (code, out, err) = self.hook_with(&["turn-end"], &payload.to_string(), true);
        assert_eq!(code, 0, "the end of a turn: {err}");
        if out.trim().is_empty() {
            return None;
        }
        let answer: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(answer["decision"], "block", "{answer}");
        Some(answer["reason"].as_str().unwrap().to_string())
    }

    fn put(&self, rel: &str, text: &str) {
        std::fs::write(self.tree.join(rel), text).unwrap();
    }

    fn there(&self, rel: &str) -> bool {
        self.tree.join(rel).exists()
    }

    /// A whole call of the generator `line`, in whose span the new file `rel` is written.
    fn generate(&self, line: &str, rel: &str) -> (i32, String) {
        let input = json!({"command": line});
        self.pre("Bash", &input, "toolu_generate");
        self.put(rel, &format!("{rel}\n"));
        self.post("Bash", &input, "toolu_generate")
    }

    /// `generate`, whose new file must be removed, with no certificate, and the call refused.
    fn held_back(&self, line: &str, rel: &str) -> String {
        let (code, err) = self.generate(line, rel);
        assert_eq!(code, 2, "{rel} is refused: {err}");
        assert!(err.contains(rel), "{err}");
        assert!(!self.there(rel), "{rel} is removed");
        assert!(!self.vouched(&format!("{rel}\n")), "{rel} is not certified");
        assert!(stops(&self.dir).is_empty(), "a refusal, not a stop");
        err
    }

    /// `generate`, whose new file must be kept, with a certificate; in a `once_more` alone.
    fn kept(&self, line: &str, rel: &str) {
        let (code, err) = self.generate(line, rel);
        look_again::answered(code, &err);
        assert_eq!(code, 0, "{rel} is kept: {err}");
        assert!(self.there(rel), "{rel} stays");
        assert!(self.vouched(&format!("{rel}\n")), "{rel} is certified");
    }

    fn vouched(&self, text: &str) -> bool {
        let raw = blob_id(text.as_bytes());
        certified(&self.dir).iter().any(|c| c.raw == raw)
    }

    /// The Write of `rel` with the content `text`, at whose post-hook the file holds `found`.
    fn write(&self, rel: &str, text: &str, found: &str) -> (i32, String) {
        let input = json!({"file_path": self.tree.join(rel), "content": text});
        self.pre("Write", &input, "toolu_write");
        self.put(rel, found);
        self.post("Write", &input, "toolu_write")
    }

    /// The files of the records of the background commands.
    fn records(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(self.dir.join("background"))
            .into_iter()
            .flatten()
            .map(|f| f.unwrap().path())
            .filter(|f| f.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        files
    }

    /// The file of the record of the task `task`.
    fn record_of(&self, task: &str) -> PathBuf {
        let of = |f: &PathBuf| {
            let v: Value = serde_json::from_slice(&std::fs::read(f).unwrap()).unwrap();
            v["task"] == json!(task)
        };
        self.records().into_iter().find(of).expect("a record")
    }

    /// makibad ends the run's terminals, as a launch does.
    fn relaunch(&self) {
        calls_ended(&self.dir, &open_calls(&self.dir)).unwrap();
    }

    fn push(&self) -> Option<String> {
        push_refusal(
            &self.hooks,
            &self.gitdir,
            "t",
            "makiba/t",
            &self.base,
            &git(&self.tree, &["rev-parse", "HEAD"]),
            &Ledger::default(),
        )
        .unwrap()
    }
}

/// While a command is open in the background, a generator's new file is not kept. The refusal names
/// the command and what to do.
#[test]
fn a_generator_waits_for_a_background_call() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    let err = r.held_back(GEN, "new.txt");
    assert!(err.contains(LONG), "the command is named: {err}");
    assert!(err.contains("open in the background"), "{err}");
    assert!(err.contains("end the turn"), "{err}");
    assert!(!err.contains("report blocked"), "{err}");
}

/// The same for a call whose input asks for nothing, moved to the background when its time ran out.
#[test]
fn a_generator_waits_for_a_call_moved_to_the_background() {
    let r = Run::new();
    let input = json!({"command": LONG});
    r.pre("Bash", &input, "toolu_long");
    let response = json!({"backgroundTaskId": "b1", "timedOutAfterMs": 120_000});
    let c = call("toolu_long", "b1");
    let (code, err) = r.background_post("PostToolUse", &c, &input, &response);
    assert_eq!(code, 0, "{err}");
    r.held_back(GEN, "new.txt");
}

/// The push judges by the same certificates.
#[test]
fn a_file_made_beside_an_open_call_is_judged_as_any_other() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    let _ = r.generate(GEN, "new.txt");
    r.put("new.txt", "new.txt\n");
    git(&r.tree, &["add", "new.txt"]);
    git(&r.tree, &["commit", "-q", "-m", "new"]);
    let refused = r.push();
    assert!(
        refused.as_ref().is_some_and(|why| why.contains("new.txt")),
        "{refused:?}"
    );
}

/// Beside an open background command a Write certifies its own bytes and no others, and says so.
#[test]
fn a_write_beside_a_background_call_certifies_its_own_bytes_only() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    let (code, err) = r.write("a.txt", "mine\n", "another's\n");
    assert!(!r.vouched("another's\n"), "not the Write's: {err}");
    assert_eq!(code, 2, "{err}");
    assert!(err.contains(LONG), "the command is named: {err}");
    let (code, err) = r.write("a.txt", "mine\n", "mine\n");
    assert_eq!(code, 0, "{err}");
    assert!(r.vouched("mine\n"), "the Write's own");
}

/// A turn's end whose list no longer holds the task ends the call; one that holds it, or that has no
/// list that can be read, does not.
#[test]
fn a_generators_file_is_kept_once_a_turns_end_shows_the_calls_end() {
    look_again::once_more(kept_once_a_turns_end_shows_it);
}

fn kept_once_a_turns_end_shows_it() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    assert_eq!(r.stop("p1", &["b1"]), None);
    r.held_back(GEN, "listed.txt");
    let stop = |tasks: Value| {
        let mut v = json!({"hook_event_name": "Stop", "session_id": "s", "prompt_id": "p1"});
        if !tasks.is_null() {
            v["background_tasks"] = tasks;
        }
        r.stop_payload(&v)
    };
    for odd in [
        Value::Null,
        json!("none"),
        json!({}),
        json!([{"type": "shell"}]),
        json!([7]),
    ] {
        assert_eq!(stop(odd.clone()), None, "{odd}");
        r.held_back(GEN, "odd.txt");
    }
    stop(json!([]));
    r.kept(GEN, "new.txt");
    git(&r.tree, &["add", "new.txt"]);
    git(&r.tree, &["commit", "-q", "-m", "new"]);
    assert_eq!(r.push(), None, "the push goes");
}

/// A turn of another prompt ends the call at its second end, and asks for that one itself; another
/// session's turns say nothing of it.
#[test]
fn a_call_of_another_prompt_ends_at_the_second_turns_end() {
    look_again::once_more(of_another_prompt);
}

fn of_another_prompt() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    r.held_back(GEN, "new.txt");
    for _ in 0..3 {
        assert_eq!(r.stop_of("other", "p1", &[]), None);
    }
    r.held_back(GEN, "new.txt");
    let first = r.stop("p2", &[]).expect("asks for one more end");
    assert!(first.contains("end the turn again"), "{first}");
    let second = r.stop("p2", &[]).expect("names the generator");
    assert!(second.contains(GEN), "{second}");
    r.kept(GEN, "new.txt");
}

/// Two background calls of one id have a record each.
#[test]
fn two_background_calls_of_one_id_end_apart() {
    look_again::once_more(two_of_one_id);
}

fn two_of_one_id() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    r.long(&call("toolu_long", "b2"));
    r.stop("p1", &["b2"]);
    r.held_back(GEN, "new.txt");
    r.stop("p1", &[]);
    r.kept(GEN, "new.txt");
}

/// A record that cannot be read is an open one, however old, until makibad ends the terminal.
#[test]
fn a_background_record_that_cannot_be_read_is_open_until_a_relaunch() {
    look_again::once_more(with_a_record_that_cannot_be_read);
}

fn with_a_record_that_cannot_be_read() {
    for instead in [None, Some(""), Some("{\"task\":"), Some("[]")] {
        let r = Run::new();
        r.long(&call("toolu_long", "b1"));
        let record = r.record_of("b1");
        std::fs::remove_file(&record).unwrap();
        match instead {
            Some(text) => std::fs::write(&record, text).unwrap(),
            None => std::fs::create_dir(&record).unwrap(),
        }
        let then = SystemTime::now() - Duration::from_millis(TWO_DAYS);
        let file = std::fs::File::open(&record).unwrap();
        file.set_modified(then).unwrap();
        r.stop("p1", &[]);
        r.stop("p1", &[]);
        r.held_back(GEN, "new.txt");
        let (code, err) = r.write("a.txt", "mine\n", "another's\n");
        assert_eq!(code, 2, "{instead:?}: {err}");
        assert!(!r.vouched("another's\n"), "{instead:?}");
        r.relaunch();
        r.next();
        r.kept(GEN, "new.txt");
    }
}

/// A command that ended since the last check is judged with the batch it may have written in.
#[test]
fn a_command_that_ended_during_a_batch_counts_in_it() {
    look_again::once_more(ended_during_a_batch);
}

fn ended_during_a_batch() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    let input = json!({"command": GEN});
    r.pre("Bash", &input, "toolu_generate");
    r.put("new.txt", "new.txt\n");
    assert_eq!(r.stop("p1", &[]), None);
    let (code, err) = r.post("Bash", &input, "toolu_generate");
    assert_eq!(code, 2, "{err}");
    assert!(!r.there("new.txt") && !r.vouched("new.txt\n"), "{err}");
    assert!(err.contains("Run again now"), "{err}");
    r.kept(GEN, "new.txt");
}

/// A subagent's call ends only once a list held it: another agent's turn may not know of it.
#[test]
fn a_subagents_call_ends_only_after_a_list_held_it() {
    look_again::once_more(of_a_subagent);
}

fn of_a_subagent() {
    let r = Run::new();
    let c = Call {
        agent: Some("agent1"),
        ..call("toolu_long", "b1")
    };
    r.long(&c);
    for _ in 0..3 {
        r.stop("p1", &[]);
    }
    r.held_back(GEN, "new.txt");
    r.stop("p1", &["b1"]);
    r.stop("p1", &[]);
    r.kept(GEN, "new.txt");
}

/// The end of the run's terminal ends the call; the person's no to a stop does not.
#[test]
fn a_relaunch_ends_a_background_call_and_a_no_does_not() {
    look_again::once_more(after_a_no_and_a_relaunch);
}

fn after_a_no_and_a_relaunch() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    let _ = write_stop(&r.dir, "a test's stop", &[], &[]).unwrap();
    // The answer, as makibad carries it out: the state goes, and what is in flight is held over.
    std::fs::remove_file(r.dir.join("state.json")).unwrap();
    hold_over(&r.dir).unwrap();
    std::fs::remove_dir_all(r.dir.join("stops")).unwrap();
    r.next();
    r.held_back(GEN, "new.txt");
    r.relaunch();
    r.next();
    r.kept(GEN, "new.txt");
}

/// Every generator held back is named, twice at most, until it ran with success.
#[test]
fn a_turns_end_names_the_generators_to_run_again() {
    look_again::once_more(names_the_generators);
}

fn names_the_generators() {
    let r = Run::new();
    r.long(&call("toolu_one", "b1"));
    r.long(&call("toolu_two", "b2"));
    r.held_back(GEN, "one.txt");
    assert_eq!(r.stop("p1", &["b2"]), None, "one is still open");
    r.held_back(GEN_TWO, "two.txt");
    let said = r.stop("p1", &[]).expect("both have ended");
    assert!(said.contains(&format!("{GEN}; {GEN_TWO}")), "{said}");
    assert!(r.stop("p1", &[]).is_some(), "once more");
    assert_eq!(r.stop("p1", &[]), None, "and no more");

    let r = Run::new();
    r.long(&call("toolu_one", "b1"));
    r.held_back(GEN, "one.txt");
    r.held_back(GEN_TWO, "two.txt");
    r.stop("p1", &[]).expect("both are named");
    r.kept(GEN_TWO, "two.txt");
    // A run that failed leaves its line.
    let input = json!({"command": GEN});
    r.pre("Bash", &input, "toolu_failed");
    let (code, err) = r.event("PostToolUseFailure", "Bash", &input, "toolu_failed");
    assert_eq!(code, 0, "{err}");
    let said = r.stop("p1", &[]).expect("the failed one is named");
    assert!(said.contains(GEN) && !said.contains(GEN_TWO), "{said}");
}

/// A record the end of a turn cannot rewrite stays open, for the next one.
#[test]
fn a_record_that_cannot_be_marked_stays_open_for_the_next_turns_end() {
    look_again::once_more(with_a_record_that_cannot_be_marked);
}

fn with_a_record_that_cannot_be_marked() {
    let r = Run::new();
    r.long(&call("toolu_one", "b1"));
    r.long(&Call {
        prompt: "p0",
        ..call("toolu_two", "b2")
    });
    r.held_back(GEN, "new.txt");
    let record = r.record_of("b2");
    let name = record.file_stem().unwrap().to_string_lossy().into_owned();
    let part = record.with_file_name(format!(".{name}.part"));
    std::fs::create_dir(&part).unwrap();
    let ended = |task: &str| {
        let v: Value = serde_json::from_slice(&std::fs::read(r.record_of(task)).unwrap()).unwrap();
        v["ended"] == json!(true)
    };
    let said = r.stop("p1", &[]).expect("one more end is asked for");
    assert!(said.contains("end the turn again"), "{said}");
    assert!(ended("b1") && !ended("b2"));
    std::fs::remove_dir(&part).unwrap();
    let said = r.stop("p1", &[]).expect("one more end is asked for");
    assert!(said.contains("end the turn again"), "{said}");
    let said = r.stop("p1", &[]).expect("both have ended");
    assert!(said.contains(GEN), "{said}");
    r.kept(GEN, "new.txt");
}

/// A background call with no task id ends once no background task runs at all.
#[test]
fn a_call_with_no_task_id_ends_at_an_empty_list() {
    look_again::once_more(with_no_task_id);
}

fn with_no_task_id() {
    let r = Run::new();
    let input = json!({"command": LONG, "run_in_background": true});
    r.pre("Bash", &input, "toolu_long");
    let c = call("toolu_long", "");
    let (code, err) = r.background_post("PostToolUseFailure", &c, &input, &json!("failed"));
    assert_eq!(code, 0, "{err}");
    r.held_back(GEN, "new.txt");
    for _ in 0..3 {
        assert_eq!(r.stop("p2", &["other"]), None, "another task runs");
    }
    r.held_back(GEN, "new.txt");
    let said = r.stop("p3", &[]).expect("it has ended");
    assert!(said.contains(GEN), "{said}");
    r.kept(GEN, "new.txt");
}

/// A generator is run in the foreground: one in the background is not taken for the maker of a new
/// file, and is named to be run again, also when its first file comes after its launch.
#[test]
fn a_generator_in_the_background_is_run_again_in_the_foreground() {
    look_again::once_more(again_in_the_foreground);
}

fn again_in_the_foreground() {
    let r = Run::new();
    let input = json!({"command": GEN, "run_in_background": true});
    r.pre("Bash", &input, "toolu_generate");
    r.put("new.txt", "new.txt\n");
    let c = call("toolu_generate", "b1");
    let response = json!({"backgroundTaskId": "b1"});
    let (code, err) = r.background_post("PostToolUse", &c, &input, &response);
    assert_eq!(code, 2, "{err}");
    assert!(!r.there("new.txt") && !r.vouched("new.txt\n"), "{err}");

    let r = Run::new();
    let (code, err) = r.launch(&c, GEN);
    assert_eq!(code, 0, "{err}");
    r.put("new.txt", "new.txt\n");
    let (code, err) = r.event("PreToolUse", "Read", &json!({}), "toolu_next");
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("in the foreground"), "{err}");
    assert!(!r.there("new.txt") && !r.vouched("new.txt\n"), "{err}");
    let said = r.stop("p1", &[]).expect("it has ended");
    assert!(said.contains(GEN), "{said}");
    r.kept(GEN, "new.txt");
}

/// The hook of a turn's end refuses nothing and says nothing it need not.
#[test]
fn a_turns_end_with_nothing_to_say_is_silent() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    r.held_back(GEN, "new.txt");
    let stop = json!({
        "hook_event_name": "Stop", "session_id": "s", "prompt_id": "p1", "background_tasks": [],
    });
    let silent = |input: &str, vars: bool| {
        let (code, out, _) = r.hook_with(&["turn-end"], input, vars);
        assert_eq!((code, out.as_str()), (0, ""), "{input:?} {vars}");
    };
    let other = json!({"hook_event_name": "SubagentStop", "background_tasks": []}).to_string();
    for input in ["", "{", "[]", "{}", &other] {
        silent(input, true);
    }
    silent(&stop.to_string(), false);
    write_stop(&r.dir, "a test's stop", &[], &[]).unwrap();
    silent(&stop.to_string(), true);
    std::fs::remove_dir_all(r.dir.join("stops")).unwrap();
    assert!(r.stop("p1", &[]).is_some());
}

/// A patch beside an open background command is certified for its own bytes alone, however long the
/// command has been open; of a file that holds others the agent is told in a patch's own words.
#[test]
fn a_patch_beside_a_background_call_certifies_its_own_bytes_alone() {
    let add = |r: &Run, rel: &str, left: &str| {
        let lines = format!("*** Begin Patch\n*** Add File: {rel}\n+{rel}\n*** End Patch");
        let input = json!({ "command": lines });
        r.pre(PATCH, &input, "toolu_patch");
        r.put(rel, left);
        r.post(PATCH, &input, "toolu_patch")
    };
    for unreadable in [false, true] {
        let r = Run::new();
        r.long(&call("toolu_long", "b1"));
        let record = r.record_of("b1");
        if unreadable {
            std::fs::write(&record, "").unwrap();
        }
        let (code, err) = add(&r, "own.txt", "own.txt\n");
        assert_eq!(code, 0, "{unreadable}: {err}");
        assert!(r.vouched("own.txt\n"), "{unreadable}");
        let (code, err) = add(&r, "new.txt", "other\n");
        assert_eq!(code, 2, "{unreadable}: {err}");
        assert!(!r.vouched("other\n"), "{unreadable}: {err}");
        assert!(err.contains("Delete File"), "{unreadable}: {err}");
        let to_write = "write the whole file with the Write tool";
        assert!(!err.contains(to_write), "{unreadable}: {err}");
        if unreadable {
            let then = SystemTime::now() - Duration::from_millis(TWO_DAYS);
            let file = std::fs::File::open(&record).unwrap();
            file.set_modified(then).unwrap();
        } else {
            let mut v: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - TWO_DAYS);
            std::fs::write(&record, v.to_string()).unwrap();
        }
        let (code, err) = add(&r, "later.txt", "later.txt\n");
        assert_eq!(code, 0, "{unreadable}: {err}");
        assert!(r.vouched("later.txt\n"), "{unreadable}");
    }
}

/// What an open background command does not hold back: a Write's own bytes, a change of the ignore
/// rules that shows a folder's files, and makibad's place.
#[test]
fn other_work_goes_on_beside_a_background_call() {
    let r = Run::new();
    r.long(&call("toolu_long", "b1"));
    let (code, err) = r.write("a.txt", "mine\n", "mine\n");
    assert_eq!(code, 0, "{err}");
    assert!(r.vouched("mine\n"));
    let place = Placing {
        rel: "a.txt",
        bytes: b"placed\n",
        exec: false,
        from: json!({}),
    };
    placed(&r.dir, &place, || {
        r.put("a.txt", "placed\n");
        Ok(())
    })
    .unwrap();
    r.next();
    std::fs::create_dir(r.tree.join("target")).unwrap();
    r.put("target/old.txt", "old\n");
    r.next();
    let _ = r.write(".gitignore", "/other/\n", "/other/\n");
    r.next();
    assert!(stops(&r.dir).is_empty(), "{:?}", stops(&r.dir));
}
