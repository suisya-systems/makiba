//! The list `lost/` of the check after a call (`makiba hook tracked-files`, step S-27): which calls
//! go on it, what each of them counts for, when it leaves the list, and what the agent is told.
//!
//! A call goes on the list when its record goes before its end was judged. It counts as one more
//! command that vouches for nothing, until the check after its terminal was ended. The mark of a
//! refused call takes a record off without a line only where it is that call's own.
//!
//! tests/call_list.rs holds the two basic cases. As there, the built hook is driven with the payloads
//! an agent's CLI sends, and the test writes the bytes a tool or a command leaves. No case depends on
//! what else the machine runs: where a generator's file is judged, the saved state is made to say
//! that no process of the run was there (`Run::generates`).

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{
    blob_id, calls_ended, certified, hold_over, open_calls, stops, write_stop,
};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

/// What a.txt, b.txt and c.txt hold at first.
const START: &str = "one\ntwo\n";
/// What a Write asks for, and what a command writes in its place.
const ASKED: &str = "one\nTWO\n";
/// The line the person declared as a generator.
const GENERATOR: &str = "make-it";
const BEFORE: &str = "PreToolUse";
const GOOD: &str = "PostToolUse";
const BAD: &str = "PostToolUseFailure";
/// Past the age at which a record no longer holds judging back.
const MINUTES: u64 = 120_000;
/// Past the age at which the record of a refused call goes.
const DAYS: u64 = 2 * 86_400_000;

/// Whether git succeeds, and what it prints.
fn git_says(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    let said = String::from_utf8_lossy(&said).into_owned();
    (out.status.success(), said)
}

fn git(dir: &Path, args: &[&str]) {
    let (good, said) = git_says(dir, args);
    assert!(good, "git {args:?}: {said}");
}

fn line(command: &str) -> Value {
    json!({ "command": command })
}

/// A command whose text says nothing of what it writes.
fn look() -> Value {
    line("true")
}

/// The command that runs on in these cases. The hook `worker-boundary` refuses it.
fn runs() -> Value {
    line("echo x > a.txt")
}

/// Sets when `file` was last written, in milliseconds since 1970.
fn set_time(file: &Path, at_ms: u64) {
    let file = std::fs::File::options().write(true).open(file).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_millis(at_ms))
        .unwrap();
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    /// Removed when the run is dropped.
    root: tempfile::TempDir,
}

impl Run {
    /// A run whose base ignores the folder build/, and in which one whole command was seen, so that
    /// every later one is judged against a saved state.
    fn new() -> Run {
        let r = Run::unseen();
        r.command(START, "toolu_look");
        r
    }

    /// The same before any call.
    fn unseen() -> Run {
        let root = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(root.path()).unwrap();
        let (repo, state, tree) = (at.join("repo"), at.join("state"), at.join("tree"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(repo.join(name), START).unwrap();
        }
        std::fs::write(repo.join(".gitignore"), "/build/\n").unwrap();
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

    /// The same, and a command on the list that may still run.
    fn with_a_line() -> Run {
        let r = Run::new();
        r.lose("toolu_own");
        r.age(MINUTES);
        r
    }

    /// `makiba hook <args>` with `payload`: its exit code, and what it says.
    fn ask(&self, args: &[&str], payload: &Value, whole: bool) -> (i32, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.arg("hook")
            .args(args)
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_GENERATORS", json!([GENERATOR]).to_string())
            .env("HOME", self.root.path())
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_RUN_GIT")
            .env_remove("MAKIBA_RUN_TREE")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        if whole {
            c.env("MAKIBA_RUN_GIT", &self.gitdir)
                .env("MAKIBA_RUN_TREE", &self.tree);
        }
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.to_string().as_bytes()).unwrap();
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&said).into_owned(),
        )
    }

    fn payload(&self, event: &str, tool: &str, input: &Value, id: &str) -> Value {
        json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        })
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        let payload = self.payload(event, tool, input, id);
        self.ask(&["tracked-files"], &payload, true)
    }

    fn begins(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook(BEFORE, tool, input, id);
        assert_eq!(code, 0, "{tool} {id}: {err}");
    }

    /// A whole command that leaves `text` at a.txt.
    fn command(&self, text: &str, id: &str) {
        self.begins("Bash", &look(), id);
        self.put("a.txt", text);
        self.hook(GOOD, "Bash", &look(), id);
    }

    /// A command that runs on after another whole call took its id.
    fn lose(&self, id: &str) {
        self.begins("Bash", &runs(), id);
        self.begins("Bash", &look(), id);
        self.hook(GOOD, "Bash", &look(), id);
        assert_eq!(self.lines(), 1);
    }

    /// A Write of a.txt whose end is `event`, with `left` there.
    fn writes(&self, event: &str, id: &str, content: &str, left: &str) -> (i32, String) {
        let input = self.write("a.txt", content);
        self.begins("Write", &input, id);
        self.put("a.txt", left);
        self.hook(event, "Write", &input, id)
    }

    /// A command may have written beside a Write that fails: what stands at its file, the very
    /// bytes it asked for, is put back and not certified.
    fn a_command_counts(&self, case: &str) {
        let answer = self.writes(BAD, "toolu_fails", ASKED, ASKED);
        self.refused(answer, START, case);
        assert!(!self.holds(ASKED), "{case}");
    }

    /// The answer refuses, and a.txt holds `left`.
    fn refused(&self, (code, err): (i32, String), left: &str, case: &str) {
        assert_eq!(code, 2, "{case}: {err}");
        assert_eq!(self.read("a.txt"), left, "{case}: {err}");
    }

    /// Runs `calls` while a Write of c.txt is under way, so that they are judged together at its
    /// end, and gives the answer to that.
    fn together(&self, calls: impl FnOnce()) -> (i32, String) {
        let input = self.write("c.txt", ASKED);
        self.begins("Write", &input, "toolu_holds");
        calls();
        self.put("c.txt", ASKED);
        self.hook(GOOD, "Write", &input, "toolu_holds")
    }

    /// A whole call of the generator that makes the file `rel`, with `during` while it runs. The
    /// saved state is made to say that no process of the run was there when it was taken: the look
    /// at the machine's processes may not settle on a busy one, and is not what these cases are of.
    fn generates(&self, rel: &str, id: &str, during: impl FnOnce()) -> (i32, String) {
        self.begins("Bash", &line(GENERATOR), id);
        during();
        let at = self.dir.join("state.json");
        let mut state: Value = serde_json::from_slice(&std::fs::read(&at).unwrap()).unwrap();
        state["beside"] = json!([]);
        std::fs::write(&at, state.to_string()).unwrap();
        self.put(rel, "made\n");
        self.hook(GOOD, "Bash", &line(GENERATOR), id)
    }

    fn put(&self, rel: &str, text: &str) {
        std::fs::write(self.tree.join(rel), text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.tree.join(rel)).unwrap()
    }

    fn there(&self, rel: &str) -> bool {
        self.tree.join(rel).exists()
    }

    /// Whether a certificate names `text`.
    fn holds(&self, text: &str) -> bool {
        let raw = blob_id(text.as_bytes());
        certified(&self.dir).iter().any(|c| c.raw == raw)
    }

    fn write(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "content": content})
    }

    /// Writes the record `name` of the check's folder `sub`.
    fn record(&self, sub: &str, name: &str, record: &Value) {
        std::fs::create_dir_all(self.dir.join(sub)).unwrap();
        let file = self.dir.join(sub).join(format!("{name}.json"));
        std::fs::write(file, record.to_string()).unwrap();
    }

    fn records(&self, sub: &str) -> Vec<PathBuf> {
        let files = std::fs::read_dir(self.dir.join(sub)).into_iter().flatten();
        files
            .map(|f| f.unwrap().path())
            .filter(|f| f.extension().is_some_and(|e| e == "json"))
            .collect()
    }

    /// How many calls the list holds.
    fn lines(&self) -> usize {
        self.records("lost").len()
    }

    /// The records in flight, changed by `change`.
    fn change(&self, change: impl Fn(&mut Value)) {
        for f in self.records("inflight") {
            let mut v = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            change(&mut v);
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }

    /// Makes the records in flight `ms` older.
    fn age(&self, ms: u64) {
        self.change(|v| v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - ms));
    }

    /// When the call `id` in flight began, by its record.
    fn began(&self, id: &str) -> u64 {
        let file = self.dir.join("inflight").join(format!("{id}.json"));
        let v: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        v["at_ms"].as_u64().unwrap()
    }

    /// Whether the generator's line, and no other, is kept to run again.
    fn keeps_the_generator(&self) -> bool {
        let kept = std::fs::read(self.dir.join("rerun.json")).unwrap_or_default();
        serde_json::from_slice::<Value>(&kept).is_ok_and(|v| v["lines"] == json!([GENERATOR]))
    }

    fn mark(&self, id: &str) -> PathBuf {
        self.dir.join("refused").join(id)
    }

    /// The hook `worker-boundary` refuses the command `text` under `id`, and marks it so.
    fn sibling_refuses(&self, text: &str, id: &str) {
        let p = self.payload(BEFORE, "Bash", &line(text), id);
        assert_eq!(self.ask(&["worker-boundary"], &p, true).0, 2);
        assert!(self.mark(id).exists());
    }

    /// makibad ends the run's terminal: every call open now has ended.
    fn relaunch(&self) {
        calls_ended(&self.dir, &open_calls(&self.dir)).unwrap();
    }

    /// The one call on the list has ended; no other has.
    fn end_the_list(&self) {
        let mut open = open_calls(&self.dir);
        open.retain(|(name, _)| name.starts_with("lost/"));
        assert_eq!(open.len(), 1);
        calls_ended(&self.dir, &open).unwrap();
    }

    /// The person's no to a stop, as makibad carries it out.
    fn no(&self) {
        std::fs::remove_file(self.dir.join("state.json")).unwrap();
        hold_over(&self.dir).unwrap();
        for sub in ["blobs", "done"] {
            let _ = std::fs::remove_dir_all(self.dir.join(sub));
        }
    }

    /// Keeps the generator's line to run again.
    fn keep_the_generator(&self) {
        let again = json!({"lines": [GENERATOR], "told": 0, "looks": 0});
        self.record("", "rerun", &again);
    }

    /// What the end of a turn says.
    fn turn_end_says(&self) -> String {
        let stop = json!({"hook_event_name": "Stop", "background_tasks": [], "prompt_id": "p",
            "cwd": self.tree, "session_id": "s"});
        self.ask(&["tracked-files", "turn-end"], &stop, true).1
    }
}

// ---- Which calls go on the list

/// A command that has ended and waits to be judged, and a call under its id that fails: the record
/// of the second takes the first one's place among the ended ones, and the first still counts.
#[test]
fn an_ended_command_counts_after_a_failed_call_of_its_id() {
    let r = Run::unseen();
    let answer = r.together(|| {
        r.command(ASKED, "toolu_own");
        let input = r.write("a.txt", ASKED);
        r.begins("Write", &input, "toolu_own");
        r.hook(BAD, "Write", &input, "toolu_own");
    });
    r.refused(answer, START, "an ended command");
}

/// A Write and a command under one id: the Write's end takes the command's record, and the command
/// still counts. The Write's own line is over by then, so that only the command's is left.
#[test]
fn a_running_command_counts_after_the_other_call_of_its_id_ended() {
    let r = Run::new();
    let input = r.write("b.txt", START);
    r.begins("Write", &input, "toolu_own");
    r.begins("Bash", &look(), "toolu_own");
    r.end_the_list();
    let of_the_write = r.records("lost");
    r.hook(GOOD, "Write", &input, "toolu_own");
    assert_eq!(r.lines(), 1);
    assert_ne!(r.records("lost"), of_the_write, "it is the command's");
    r.a_command_counts("the Write ended first");
}

/// A patch that moves a file and still runs, its id taken by another call, and a generator: the file
/// at the new path may be the patch's.
#[test]
fn a_generator_does_not_vouch_for_the_file_of_a_patch_whose_id_was_taken() {
    let r = Run::new();
    let patch = "*** Begin Patch\n*** Update File: a.txt\n*** Move to: n.txt\n@@\n-two\n+TWO\n*** End Patch";
    r.begins("apply_patch", &line(patch), "toolu_own");
    let input = r.write("b.txt", "b\n");
    r.begins("Write", &input, "toolu_own");
    r.put("b.txt", "b\n");
    r.hook(GOOD, "Write", &input, "toolu_own");
    let (code, err) = r.generates("n.txt", "toolu_generator", || {});
    assert_eq!(code, 2, "{err}");
    assert!(!r.there("n.txt"), "{err}");
    assert!(!r.holds("made\n"));
}

/// A record that cannot be read when a call of its id is written over it goes on the list.
#[test]
fn an_unreadable_record_written_over_leaves_a_line() {
    let r = Run::new();
    r.begins("Bash", &runs(), "toolu_own");
    std::fs::write(r.dir.join("inflight/toolu_own.json"), "{").unwrap();
    r.begins("Bash", &look(), "toolu_own");
    assert_eq!(r.lines(), 1);
}

/// The mark of a refused call ends no command of another call of its id, however old the command's
/// record is: in each case the mark lacks a sign by which it would be the command's own. The last one
/// lacks two, as such a refusal does not say what was asked and is one more use of the id.
#[test]
fn a_mark_of_another_call_ends_no_command() {
    let text = runs()["command"].as_str().unwrap().to_string();
    for case in [
        "an empty mark",
        "another command was refused",
        "refused long before the command began",
        "the same command was refused while a stop stood",
        "the same command was refused before the check looked at it",
    ] {
        let r = Run::new();
        let mark = r.mark("toolu_own");
        let again = r.payload(BEFORE, "Bash", &runs(), "toolu_own");
        match case {
            "an empty mark" => {
                std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
                std::fs::write(&mark, "").unwrap();
            }
            "another command was refused" => r.sibling_refuses("echo y > b.txt", "toolu_own"),
            "refused long before the command began" => r.sibling_refuses(&text, "toolu_own"),
            "the same command was refused while a stop stood" => {
                let id = write_stop(&r.dir, "t", &[], &[]).unwrap();
                assert_eq!(r.ask(&["tracked-files"], &again, true).0, 2, "{case}");
                std::fs::remove_file(r.dir.join("stops").join(format!("{id}.json"))).unwrap();
            }
            _ => assert_eq!(r.ask(&["tracked-files"], &again, false).0, 2, "{case}"),
        }
        r.begins("Bash", &runs(), "toolu_own");
        r.age(DAYS);
        // But for the one case, the mark's time is the command's.
        let long = u64::from(case.starts_with("refused long before")) * 600_000;
        set_time(&mark, r.began("toolu_own") - long);
        r.a_command_counts(case);
        assert_eq!(r.lines(), 1, "{case}");
    }
}

/// The record of a call a hook refused leaves no line, whether its mark was made half a minute before
/// or after it, when it goes after a day, at a relaunch or at the person's no.
#[test]
fn the_record_of_a_refused_call_leaves_no_line() {
    let text = runs()["command"].as_str().unwrap().to_string();
    for (mark_first, way) in [
        (true, "day"),
        (false, "day"),
        (true, "relaunch"),
        (false, "no"),
    ] {
        let r = Run::new();
        r.begins("Bash", &runs(), "toolu_own");
        r.sibling_refuses(&text, "toolu_own");
        if way == "day" {
            r.age(DAYS);
        }
        let began = r.began("toolu_own");
        let made = if mark_first {
            began - 30_000
        } else {
            began + 30_000
        };
        set_time(&r.mark("toolu_own"), made);
        match way {
            "day" => {}
            "relaunch" => r.relaunch(),
            _ => r.no(),
        }
        r.begins("Bash", &look(), "toolu_next");
        assert_eq!(r.lines(), 0, "{way}, mark first {mark_first}");
        assert_eq!(r.records("inflight").len(), 1, "{way}");
    }
}

/// The record of a command under another call's mark goes at a relaunch, and at the person's no: the
/// command goes on the list, as ended at the relaunch and as one that may still run at the no.
#[test]
fn a_command_with_anothers_mark_goes_on_the_list_with_its_record() {
    for relaunched in [true, false] {
        let r = Run::new();
        r.begins("Bash", &look(), "toolu_own");
        r.sibling_refuses("echo x > a.txt", "toolu_own");
        let open = open_calls(&r.dir);
        if relaunched {
            // Ended while a Write holds judging off, so that the check after it is the first.
            let answer = r.together(|| {
                calls_ended(&r.dir, &open).unwrap();
                assert_eq!(r.lines(), 1);
                r.writes(BAD, "toolu_fails", ASKED, ASKED);
            });
            r.refused(answer, START, "the first check after a relaunch");
            assert_eq!(r.lines(), 0);
            let (code, err) = r.writes(BAD, "toolu_again", ASKED, ASKED);
            assert_eq!(code, 0, "the next check: {err}");
        } else {
            r.no();
            assert_eq!(r.lines(), 1);
            for case in ["the first check after a no", "the next check"] {
                r.a_command_counts(case);
                assert_eq!(r.lines(), 1, "{case}");
            }
        }
    }
}

/// A record that does not say what was asked goes by its mark.
#[test]
fn a_record_that_does_not_say_what_was_asked_goes_by_its_mark() {
    for relaunched in [true, false] {
        let r = Run::new();
        r.begins("Bash", &runs(), "toolu_own");
        r.change(|v| {
            v.as_object_mut().unwrap().remove("asked");
        });
        std::fs::create_dir_all(r.dir.join("refused")).unwrap();
        std::fs::write(r.mark("toolu_own"), "").unwrap();
        if relaunched {
            r.relaunch();
        } else {
            r.no();
        }
        assert_eq!(r.records("inflight").len(), 0, "relaunched {relaunched}");
        assert_eq!(r.lines(), 0, "relaunched {relaunched}");
    }
}

/// A call whose use of its id cannot be noted is refused, and that refusal is no word on an earlier
/// call of the id.
#[test]
fn a_call_whose_use_cannot_be_noted_is_refused_and_ends_no_other() {
    let r = Run::new();
    r.begins("Bash", &look(), "toolu_own");
    // A folder in the file's place cannot be written, whoever runs the test.
    let (uses, away) = (r.dir.join("uses/toolu_own"), r.dir.join("away"));
    std::fs::rename(&uses, &away).unwrap();
    std::fs::create_dir(&uses).unwrap();
    let (code, err) = r.hook(BEFORE, "Bash", &look(), "toolu_own");
    assert_eq!(code, 2, "{err}");
    std::fs::remove_dir(&uses).unwrap();
    std::fs::rename(&away, &uses).unwrap();
    assert!(stops(&r.dir).is_empty(), "the run was stopped");
    r.age(DAYS);
    r.a_command_counts("a use not noted");
}

// ---- What a call on the list counts for

/// A line that cannot be read counts as a command that runs, beside a generator and beside a failed
/// call, until its terminal is ended.
#[test]
fn an_unreadable_line_counts_until_a_relaunch() {
    for folder in [false, true] {
        let r = Run::new();
        let line = r.dir.join("lost/l1.json");
        std::fs::create_dir_all(r.dir.join("lost")).unwrap();
        if folder {
            std::fs::create_dir(&line).unwrap();
        } else {
            std::fs::write(&line, "{").unwrap();
        }
        let (code, err) = r.generates("n.txt", "toolu_generator", || {});
        assert_eq!(code, 2, "folder {folder}: {err}");
        assert!(!r.there("n.txt"), "folder {folder}: {err}");
        r.a_command_counts("an unreadable line");
        r.relaunch();
        r.command(START, "toolu_after");
        assert_eq!(r.lines(), 0, "folder {folder}");
    }
}

/// A command in flight under another call's mark may write beside a Write and a git step after it,
/// all judged in one check: the step does not vouch for what stands at the Write's file.
#[test]
fn a_git_step_vouches_for_nothing_beside_a_command_with_anothers_mark() {
    let r = Run::unseen();
    r.begins("Bash", &look(), "toolu_own");
    r.sibling_refuses("echo x > a.txt", "toolu_own");
    assert_eq!(r.writes(GOOD, "toolu_file", ASKED, ASKED).0, 0);
    let step = line("git reset -q -- a.txt");
    r.begins("Bash", &step, "toolu_step");
    r.put("a.txt", START);
    git(&r.tree, &["reset", "-q", "--", "a.txt"]);
    assert_eq!(r.hook(GOOD, "Bash", &step, "toolu_step").0, 0);
    // The command holds judging off until its record is stale.
    r.age(MINUTES);
    let answer = r.hook(BEFORE, "Bash", &look(), "toolu_next");
    r.refused(answer, ASKED, "a git step");
    assert_eq!(r.lines(), 0, "it counts from its record");
}

/// A command on the list goes on beside a merge that leaves a conflict: what it writes at the
/// conflicted path is not the merge's.
#[test]
fn a_merge_vouches_for_no_conflict_beside_the_list() {
    let r = Run::unseen();
    git(&r.tree, &["checkout", "-q", "-b", "side"]);
    r.put("a.txt", "side\ntwo\n");
    git(&r.tree, &["commit", "-qam", "side"]);
    git(&r.tree, &["checkout", "-q", "-"]);
    r.put("a.txt", "ours\ntwo\n");
    git(&r.tree, &["commit", "-qam", "ours"]);
    r.command("ours\ntwo\n", "toolu_look");
    r.lose("toolu_own");
    r.age(MINUTES);
    let step = line("git merge --no-edit side");
    r.begins("Bash", &step, "toolu_step");
    let (merged, said) = git_says(&r.tree, &["merge", "-q", "side"]);
    assert!(!merged, "{said}");
    let (_, unmerged) = git_says(&r.tree, &["ls-files", "--unmerged"]);
    assert_eq!(
        unmerged.matches("a.txt").count(),
        3,
        "a conflict: {unmerged}"
    );
    r.put("a.txt", "stray\n");
    let answer = r.hook(GOOD, "Bash", &step, "toolu_step");
    r.refused(answer, "ours\ntwo\n", "a merge");
}

/// A command on the list may have written under a folder git ignored until a Write took the rule
/// away: what is new there cannot be told, and the run stops. So where the call on the list was a git
/// step: the list does not say what a call was.
#[test]
fn a_file_an_ignore_rule_hid_stops_the_run_beside_the_list() {
    for command in ["echo x > a.txt", "git reset -q -- a.txt"] {
        let r = Run::unseen();
        std::fs::create_dir_all(r.tree.join("build")).unwrap();
        r.put("build/old.o", "obj\n");
        r.command(START, "toolu_look");
        r.begins("Bash", &line(command), "toolu_own");
        r.begins("Bash", &look(), "toolu_own");
        r.hook(GOOD, "Bash", &look(), "toolu_own");
        assert_eq!(r.lines(), 1, "{command}");
        let none = r.write(".gitignore", "");
        r.begins("Write", &none, "toolu_none");
        r.put(".gitignore", "");
        r.put("build/new.rs", "x\n");
        let (code, err) = r.hook(GOOD, "Write", &none, "toolu_none");
        assert!(!stops(&r.dir).is_empty(), "{command}: {code} {err}");
        assert_eq!(r.read("build/old.o"), "obj\n", "{command}");
    }
}

// ---- What is put back beside the list

/// Two Writes of one file judged in one check, the later one failed: beside a call on the list the
/// earlier one's certified bytes are put back.
#[test]
fn certified_bytes_are_put_back_beside_the_list() {
    let r = Run::with_a_line();
    let answer = r.together(|| {
        r.writes(GOOD, "toolu_good", ASKED, ASKED);
        r.writes(BAD, "toolu_bad", "asked\n", "B\n");
        r.put("a.txt", "C\n");
    });
    r.refused(answer, ASKED, "certified bytes");
}

/// The bytes of an Edit that has no certificate are not put back beside the list: the accepted state
/// is. So with no failed call after the Edit, with one that leaves other bytes, and with one that
/// leaves the Edit's.
#[test]
fn bytes_with_no_certificate_are_not_put_back_beside_the_list() {
    for failed_leaves in [None, Some("B\n"), Some("A\n")] {
        let r = Run::unseen();
        let file = r.tree.join("a.txt");
        std::fs::remove_file(&file).unwrap();
        r.begins("Bash", &look(), "toolu_look");
        r.hook(GOOD, "Bash", &look(), "toolu_look");
        r.lose("toolu_own");
        r.age(MINUTES);
        let (code, err) = r.together(|| {
            let edit = json!({"file_path": file, "old_string": "", "new_string": "A\n"});
            r.begins("Edit", &edit, "toolu_edit");
            r.put("a.txt", "A\n");
            r.hook(GOOD, "Edit", &edit, "toolu_edit");
            assert!(!r.holds("A\n"));
            if let Some(left) = failed_leaves {
                r.writes(BAD, "toolu_bad", "asked\n", left);
            }
            r.put("a.txt", "C\n");
        });
        assert_eq!(code, 2, "{failed_leaves:?}: {err}");
        assert!(!r.there("a.txt"), "{failed_leaves:?}: {err}");
    }
}

/// The index is looked at too where the accepted state stands again: other bytes staged for a path
/// an earlier call wrote, and a failed one found empty, stop the run beside the list.
#[test]
fn staged_bytes_are_refused_beside_the_list() {
    let r = Run::with_a_line();
    let file = r.tree.join("a.txt");
    let (code, err) = r.together(|| {
        std::fs::remove_file(&file).unwrap();
        let edit = json!({"file_path": file, "old_string": "", "new_string": "A\n"});
        r.begins("Edit", &edit, "toolu_edit");
        r.put("a.txt", "A\n");
        r.hook(GOOD, "Edit", &edit, "toolu_edit");
        let bad = r.write("a.txt", "asked\n");
        r.begins("Write", &bad, "toolu_bad");
        std::fs::remove_file(&file).unwrap();
        r.hook(BAD, "Write", &bad, "toolu_bad");
        r.put("a.txt", "stray\n");
        git(&r.tree, &["add", "a.txt"]);
        r.put("a.txt", START);
    });
    assert_eq!(code, 2, "{err}");
    let stops = stops(&r.dir);
    assert_eq!(stops.len(), 1, "{err}");
    let cause = stops[0].1.as_ref().unwrap()["cause"].to_string();
    assert!(
        cause.contains("the index or a commit holds a.txt"),
        "{cause}"
    );
}

// ---- When a call leaves the list

/// A call that goes on the list between the two halves of a relaunch is ended by it; one that began
/// after the first half is not.
#[test]
fn a_call_lost_during_a_relaunch_is_ended_by_it() {
    for began_before in [true, false] {
        let r = Run::new();
        let early = open_calls(&r.dir);
        r.begins("Bash", &runs(), "toolu_own");
        let open = if began_before {
            open_calls(&r.dir)
        } else {
            early
        };
        r.begins("Bash", &look(), "toolu_own");
        r.hook(GOOD, "Bash", &look(), "toolu_own");
        assert_eq!(r.lines(), 1);
        calls_ended(&r.dir, &open).unwrap();
        r.command(START, "toolu_after");
        assert_eq!(r.lines(), usize::from(!began_before));
    }
}

/// The same where the later id differs only in letter case: one line, which the relaunch ends, where
/// the file system takes the two for one name, and none where it does not.
#[test]
fn a_call_lost_to_an_id_of_another_letter_case_is_ended_by_a_relaunch() {
    let r = Run::new();
    r.begins("Bash", &runs(), "toolu_OWN");
    let open = open_calls(&r.dir);
    let one_name = r.dir.join("inflight/toolu_own.json").exists();
    r.begins("Bash", &look(), "toolu_own");
    r.hook(GOOD, "Bash", &look(), "toolu_own");
    assert_eq!(r.lines(), usize::from(one_name));
    calls_ended(&r.dir, &open).unwrap();
    // Where the two are one name, the later call's record may keep the earlier spelling, so that its
    // end does not find it: it then holds judging off until it is stale.
    r.age(MINUTES);
    r.command(START, "toolu_after");
    assert_eq!(r.lines(), 0);
}

/// The record of a call a relaunch ended, whose id is taken before a check judged it: its line
/// counts in one check only.
#[test]
fn an_ended_call_whose_id_is_taken_counts_in_one_check() {
    let r = Run::new();
    r.begins("Bash", &runs(), "toolu_own");
    let open = open_calls(&r.dir);
    // No command but the one on the list is near the failed Write.
    let answer = r.together(|| {
        calls_ended(&r.dir, &open).unwrap();
        let input = r.write("b.txt", START);
        r.begins("Write", &input, "toolu_own");
        assert_eq!(r.lines(), 1);
        r.hook(GOOD, "Write", &input, "toolu_own");
        r.writes(BAD, "toolu_fails", ASKED, ASKED);
    });
    r.refused(answer, START, "the first check");
    assert_eq!(r.lines(), 0);
    let answer = r.writes(BAD, "toolu_again", ASKED, ASKED);
    assert_eq!(answer.0, 0, "the next check: {}", answer.1);
}

/// A call a relaunch ended while a generator ran, and then the mark of another call of its id: it
/// counts in the generator's check, and not in the next one. Its record stays, and leaves no line
/// when it goes.
#[test]
fn an_ended_call_with_anothers_mark_counts_in_one_check() {
    for relaunched in [true, false] {
        let r = Run::new();
        r.begins("Bash", &look(), "toolu_own");
        let open = open_calls(&r.dir);
        let (code, err) = r.generates("n.txt", "toolu_g1", || {
            calls_ended(&r.dir, &open).unwrap();
            r.sibling_refuses("echo x > a.txt", "toolu_own");
        });
        assert_eq!(code, 2, "{err}");
        assert!(!r.there("n.txt"), "{err}");
        let (code, err) = r.generates("n.txt", "toolu_g2", || {});
        assert_eq!(code, 0, "{err}");
        assert_eq!(r.records("inflight").len(), 1);
        if relaunched {
            r.relaunch();
        } else {
            r.begins("Bash", &look(), "toolu_own");
        }
        assert_eq!(r.lines(), 0, "relaunched {relaunched}");
    }
}

// ---- What the agent is told

/// A generator beside a call on the list: its file goes, and the text says what to do. Once the
/// call's terminal was ended and one check passed, its file is kept.
#[test]
fn a_generator_beside_the_list_is_told_what_to_do() {
    for relaunched in [false, true] {
        let r = Run::with_a_line();
        let (code, err) = r.generates("n.txt", "toolu_g1", || {
            if relaunched {
                r.end_the_list();
            }
        });
        assert_eq!(code, 2, "{err}");
        assert!(!r.there("n.txt"));
        let says = if relaunched {
            "is over now: run the generator again, alone"
        } else {
            "may still run: report blocked naming the generator"
        };
        assert!(err.contains(says), "{err}");
        r.relaunch();
        let (code, err) = r.generates("n.txt", "toolu_g2", || {});
        assert_eq!(code, 0, "{err}");
        assert_eq!(r.read("n.txt"), "made\n");
    }
}

/// With every background command over, a call on the list that may still run is what the words name,
/// and the generator's line is kept.
#[test]
fn a_line_is_told_once_the_background_is_over() {
    let r = Run::with_a_line();
    let over = json!({"task": "b1", "line": GENERATOR, "at_ms": 1, "ended": true});
    let (code, err) = r.generates("n.txt", "toolu_generator", || {
        r.record("background", "b1", &over);
    });
    assert_eq!(code, 2, "{err}");
    assert!(!err.contains("Run again now"), "{err}");
    assert!(err.contains("may still run: report blocked"), "{err}");
    assert!(r.keeps_the_generator());
}

/// Beside an open background command its own words come first and the generator's line is kept,
/// whatever the list holds; a call on it that may still run is told of too.
#[test]
fn a_background_command_is_told_before_the_list() {
    for ended in [true, false] {
        let r = Run::new();
        let open = json!({"task": "b1", "line": GENERATOR, "at_ms": 1});
        let (code, err) = r.generates("n.txt", "toolu_generator", || {
            r.record("background", "b1", &open);
            r.record("lost", "l1", &json!({"tool": "Bash", "ended": ended}));
        });
        assert_eq!(code, 2, "{err}");
        assert!(!err.contains("again, alone"), "{err}");
        let background = err.find("still open in the background");
        let list = err.find("may still run: report blocked");
        assert!(background.is_some(), "{err}");
        assert_eq!(list.is_some(), !ended, "{err}");
        assert!(list.is_none() || background < list, "{err}");
        assert!(r.keeps_the_generator());
    }
}

/// The end of a turn reminds of a generator to run again only once no call on the list may still
/// run.
#[test]
fn the_end_of_a_turn_says_nothing_while_a_call_on_the_list_may_run() {
    let r = Run::with_a_line();
    r.keep_the_generator();
    let quiet = r.turn_end_says();
    assert!(!quiet.contains(GENERATOR), "{quiet}");
    r.relaunch();
    let told = r.turn_end_says();
    assert!(told.contains(GENERATOR), "{told}");
}

/// Nor does it while a call in flight may run whose refusal came too late to be taken for its own.
/// One refused at once holds nothing back.
#[test]
fn the_end_of_a_turn_says_nothing_beside_a_mark_that_came_late() {
    for (age, told) in [(0, true), (11 * 60_000, false)] {
        let r = Run::new();
        r.begins("Bash", &runs(), "toolu_own");
        r.age(age);
        r.sibling_refuses("echo x > a.txt", "toolu_own");
        assert_eq!(r.lines(), 0);
        r.keep_the_generator();
        let said = r.turn_end_says();
        assert_eq!(said.contains(GENERATOR), told, "{age}: {said}");
    }
}
