//! A file call that failed, or that was refused before it ran, changes nothing in what the check
//! after a call says of others: what a command wrote beside it is put back as if the call had not
//! been there, and an earlier call keeps its record. A call that succeeded is told of its own file
//! also where the same answer puts another file back. For apply_patch, Write, Edit and MultiEdit
//! alike.
//!
//! The harness is a small copy of tests/patch_own_bytes_review.rs's: the built hook is driven with
//! the payloads an agent's CLI sends, and this test writes the bytes a tool or a command leaves.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{blob_id, certified};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PATCH: &str = "apply_patch";
const START: &str = "one\ntwo\n";
/// What each call of `asking` gives from `START`.
const ASKED: &str = "one\nTWO\n";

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
    /// A run whose base holds `START` at a.txt and at b.txt.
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
        std::fs::create_dir_all(dir.join("refused")).unwrap();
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
        assert_eq!(code, 0, "{event} of {id}: {err}");
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        self.passes("PreToolUse", tool, input, id);
    }

    fn put(&self, rel: &str, text: &str) {
        std::fs::write(self.tree.join(rel), text).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.tree.join(rel)).ok()
    }

    fn holds(&self, text: &str) -> bool {
        let raw = blob_id(text.as_bytes());
        certified(&self.dir).iter().any(|c| c.raw == raw)
    }

    /// The records of the calls in flight, by their names.
    fn inflight(&self) -> BTreeMap<String, Value> {
        let files = std::fs::read_dir(self.dir.join("inflight")).unwrap();
        files
            .map(|f| f.unwrap())
            .filter(|f| f.path().is_file())
            .map(|f| {
                let v = serde_json::from_slice(&std::fs::read(f.path()).unwrap()).unwrap();
                (f.file_name().into_string().unwrap(), v)
            })
            .collect()
    }

    /// The mark an age of more than a minute gives the record `name` in flight.
    fn make_stale(&self, name: &str) {
        let file = self.dir.join("inflight").join(name);
        let mut v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        v["stale"] = json!(true);
        std::fs::write(&file, v.to_string()).unwrap();
    }

    fn write(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "content": content})
    }

    /// The calls that give `ASKED` at `rel`, which holds `START`.
    fn asking(&self, rel: &str) -> [(&'static str, Value); 4] {
        let at = self.tree.join(rel);
        let edit = json!({"old_string": "two", "new_string": "TWO"});
        [
            (
                PATCH,
                patch(&format!("*** Update File: {rel}\n@@\n-two\n+TWO")),
            ),
            ("Write", self.write(rel, ASKED)),
            (
                "Edit",
                json!({"file_path": at, "old_string": "two", "new_string": "TWO"}),
            ),
            ("MultiEdit", json!({"file_path": at, "edits": [edit]})),
        ]
    }

    /// The calls that make `rel`, which is not there, with `ASKED`.
    fn making(&self, rel: &str) -> [(&'static str, Value); 4] {
        let at = self.tree.join(rel);
        let edit = json!({"old_string": "", "new_string": ASKED});
        [
            (PATCH, patch(&format!("*** Add File: {rel}\n+one\n+TWO"))),
            ("Write", self.write(rel, ASKED)),
            (
                "Edit",
                json!({"file_path": at, "old_string": "", "new_string": ASKED}),
            ),
            ("MultiEdit", json!({"file_path": at, "edits": [edit]})),
        ]
    }
}

/// A patch of the lines `body`.
fn patch(body: &str) -> Value {
    json!({"command": format!("*** Begin Patch\n{body}\n*** End Patch")})
}

fn look() -> Value {
    json!({"command": "true"})
}

/// Runs `case` for each of the four tools with each of `cases`, all of them also where one fails.
fn each_tool<C: Copy + Send>(cases: &[C], case: impl Fn(usize, C) + Sync) {
    std::thread::scope(|s| {
        for n in 0..4 {
            for c in cases {
                let (case, c) = (&case, *c);
                s.spawn(move || case(n, c));
            }
        }
    });
}

/// The name of the record of the call `id` of `tool`.
fn record(tool: &str, id: &str) -> String {
    let part = if tool == PATCH { ".0" } else { "" };
    format!("{id}{part}")
}

/// The bytes a failed call would have given keep no command's equal write, whichever of the two
/// ends first; those of one that succeeded are its own.
#[test]
fn a_commands_write_beside_a_failed_call_is_put_back() {
    let cases = [
        ("PostToolUseFailure", "command"),
        ("PostToolUseFailure", "call"),
        ("PostToolUse", "command"),
    ];
    each_tool(&cases, |n, (event, last)| {
        let r = Run::new();
        let (tool, input) = &r.asking("a.txt")[n];
        let case = format!("{event} of {tool}, the {last} last");
        r.pre("Bash", &look(), "toolu_bash");
        r.pre(tool, input, "toolu_file");
        r.put("a.txt", ASKED);
        let (code, err) = if last == "command" {
            r.passes(event, tool, input, "toolu_file");
            r.hook("PostToolUse", "Bash", &look(), "toolu_bash")
        } else {
            r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
            r.hook(event, tool, input, "toolu_file")
        };
        let own = event == "PostToolUse";
        assert_eq!(r.holds(ASKED), own, "{case}: {err}");
        let left = if own { ASKED } else { START };
        assert_eq!(r.read("a.txt").as_deref(), Some(left), "{case}: {err}");
        assert_eq!(code, if own { 0 } else { 2 }, "{case}: {err}");
        assert!(own || err.contains("a.txt"), "{case}: {err}");
    });
}

/// Nor do they keep a new file a command made at the call's path.
#[test]
fn a_commands_new_file_beside_a_failed_call_is_removed() {
    each_tool(&[ASKED, "other\n"], |n, left| {
        let r = Run::new();
        let (tool, input) = &r.making("n.txt")[n];
        r.pre("Bash", &look(), "toolu_bash");
        r.pre(tool, input, "toolu_file");
        r.put("n.txt", left);
        r.passes("PostToolUseFailure", tool, input, "toolu_file");
        let (code, err) = r.hook("PostToolUse", "Bash", &look(), "toolu_bash");
        assert_eq!(code, 2, "{tool} {left:?}: {err}");
        assert!(!r.holds(left), "{tool} {left:?}");
        assert_eq!(r.read("n.txt"), None, "{tool} {left:?}: {err}");
    });
}

/// Nor where the command ended before the failed call began, or began so long ago that it was
/// judged already, or goes on in the background, or has the id of a call that was refused.
#[test]
fn a_command_that_is_not_in_the_failed_calls_span_is_put_back_too() {
    let cases = [
        "ended before",
        "judged before",
        "in the background",
        "marked refused",
    ];
    each_tool(&cases, |n, when| {
        let r = Run::new();
        let (tool, input) = &r.asking("a.txt")[n];
        let case = format!("{tool}, a command {when}");
        let other = r.write("b.txt", "b\n");
        match when {
            "ended before" => {
                // A call on another file keeps the command's end from being judged yet.
                r.pre("Write", &other, "toolu_other");
                r.pre("Bash", &look(), "toolu_bash");
                r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
            }
            "judged before" => {
                r.pre("Bash", &look(), "toolu_bash");
                r.make_stale("toolu_bash.json");
                r.pre("Bash", &look(), "toolu_next");
                r.passes("PostToolUse", "Bash", &look(), "toolu_next");
            }
            "marked refused" => {
                std::fs::write(r.dir.join("refused/toolu_bash"), "").unwrap();
                r.pre("Bash", &look(), "toolu_bash");
                r.make_stale("toolu_bash.json");
            }
            _ => {
                let away = json!({"command": "true", "run_in_background": true});
                r.pre("Bash", &away, "toolu_bash");
                r.passes("PostToolUse", "Bash", &away, "toolu_bash");
            }
        }
        r.pre(tool, input, "toolu_file");
        r.put("a.txt", ASKED);
        let (code, err) = r.hook("PostToolUseFailure", tool, input, "toolu_file");
        if when == "ended before" {
            assert_eq!(code, 0, "{case}: {err}");
            r.put("b.txt", "b\n");
            let (code, err) = r.hook("PostToolUse", "Write", &other, "toolu_other");
            assert_eq!(code, 2, "{case}: {err}");
            assert!(r.holds("b\n"), "{case}: {err}");
            assert_eq!(r.read("b.txt").as_deref(), Some("b\n"), "{case}: {err}");
        } else {
            assert_eq!(code, 2, "{case}: {err}");
        }
        assert!(!r.holds(ASKED), "{case}");
        assert_eq!(r.read("a.txt").as_deref(), Some(START), "{case}: {err}");
    });
}

/// What an earlier call wrote stays what the file is put back to, and a file that holds it is not
/// put back.
#[test]
fn a_failed_call_takes_nothing_from_an_earlier_one() {
    each_tool(&[true, false], |n, write| {
        let r = Run::new();
        let earlier = "zero\none\ntwo\n";
        let first = r.write("a.txt", earlier);
        r.pre("Bash", &look(), "toolu_bash");
        r.pre("Write", &first, "toolu_first");
        r.put("a.txt", earlier);
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        // With no write of the command, a Write that gives what is there already.
        let (tool, input) = if write {
            r.asking("a.txt")[n].clone()
        } else {
            ("Write", first.clone())
        };
        let case = format!("{tool}, a command that writes: {write}");
        r.pre(tool, &input, "toolu_file");
        if write {
            let given = if tool == "Write" {
                ASKED
            } else {
                "zero\none\nTWO\n"
            };
            r.put("a.txt", given);
        }
        r.passes("PostToolUseFailure", tool, &input, "toolu_file");
        let (code, err) = r.hook("PostToolUse", "Bash", &look(), "toolu_bash");
        assert_eq!(code, if write { 2 } else { 0 }, "{case}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some(earlier), "{case}: {err}");
        assert!(r.holds(earlier), "{case}");
    });
}

/// Nor where the failed call's file holds other bytes than it would have given: the answer refuses
/// as ever, and the file holds the earlier call's own bytes, not those from before it.
#[test]
fn a_call_that_failed_on_other_bytes_costs_an_earlier_one_nothing() {
    each_tool(&[None, Some("other\n")], |n, wrote| {
        let r = Run::new();
        let (tool, input) = &r.asking("a.txt")[n];
        let case = format!("{tool}, the command wrote {wrote:?}");
        // What it asks for is not there once the first call wrote.
        let earlier = "zero\n";
        let first = r.write("a.txt", earlier);
        r.pre("Bash", &look(), "toolu_bash");
        r.pre("Write", &first, "toolu_first");
        r.put("a.txt", earlier);
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        r.pre(tool, input, "toolu_file");
        if let Some(text) = wrote {
            r.put("a.txt", text);
        }
        r.passes("PostToolUseFailure", tool, input, "toolu_file");
        let (code, err) = r.hook("PostToolUse", "Bash", &look(), "toolu_bash");
        assert_eq!(code, 2, "{case}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some(earlier), "{case}: {err}");
        assert!(r.holds(earlier) && !r.holds("other\n"), "{case}");
    });
}

/// An earlier call whose file held a command's bytes gives them no more than it does alone.
#[test]
fn an_earlier_call_that_did_not_leave_its_own_bytes_vouches_for_none() {
    each_tool(&[()], |n, ()| {
        let r = Run::new();
        // What the command writes, and what the later call would give from it.
        let (wrote, given) = (START.repeat(2), "one\nTWO\none\ntwo\n");
        let first = r.write("a.txt", "first\n");
        r.pre("Bash", &look(), "toolu_bash");
        r.pre("Write", &first, "toolu_first");
        r.put("a.txt", &wrote);
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        let (tool, mut input) = r.asking("a.txt")[n].clone();
        if tool == "Write" {
            input = r.write("a.txt", given);
        }
        r.pre(tool, &input, "toolu_file");
        r.put("a.txt", given);
        r.passes("PostToolUseFailure", tool, &input, "toolu_file");
        let (code, err) = r.hook("PostToolUse", "Bash", &look(), "toolu_bash");
        assert_eq!(code, 2, "{tool}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some(START), "{tool}: {err}");
        assert!(!r.holds(given) && !r.holds(&wrote), "{tool}");
    });
}

/// Nor does a failed call that found the file as it was before both take the earlier call's refusal
/// away, whether or not the command staged what it wrote.
#[test]
fn an_earlier_calls_refusal_stays_after_a_failed_call() {
    each_tool(&[false, true], |n, staged| {
        let r = Run::new();
        // A call on another file keeps every end from being judged before the last.
        let other = r.write("b.txt", "b\n");
        r.pre("Write", &other, "toolu_other");
        let first = r.write("a.txt", "first\n");
        r.pre("Bash", &look(), "toolu_bash");
        r.pre("Write", &first, "toolu_first");
        r.put("a.txt", "command\n");
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        if staged {
            git(&r.tree, &["add", "a.txt"]);
        }
        r.put("a.txt", START);
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        let (tool, input) = &r.asking("a.txt")[n];
        let case = format!("{tool}, staged: {staged}");
        r.pre(tool, input, "toolu_file");
        r.passes("PostToolUseFailure", tool, input, "toolu_file");
        r.put("b.txt", "b\n");
        let (code, err) = r.hook("PostToolUse", "Write", &other, "toolu_other");
        assert_eq!(code, 2, "{case}: {err}");
        assert!(err.contains("a.txt"), "{case}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some(START), "{case}: {err}");
    });
}

/// A git step that starts from the bytes a failed call found is no step of that call's: what it
/// leaves of a command's write is put back. After an earlier call's own bytes, with a failed call
/// between that changed nothing, the step is accepted as without that call.
#[test]
fn a_reversal_after_a_failed_call_keeps_no_commands_write() {
    each_tool(&[false, true], |n, own| {
        let r = Run::new();
        let (wrote, left) = ("zero\none\nTWO\n", "zero\none\ntwo\n");
        let at = r.tree.join("a.txt");
        let (old, new) = ("one\ntwo\n", wrote);
        let edit = json!({"old_string": old, "new_string": new});
        let whole = "*** Update File: a.txt\n@@\n-one\n-two\n+zero\n+one\n+TWO";
        let (tool, input) = [
            (PATCH, patch(whole)),
            ("Write", r.write("a.txt", wrote)),
            (
                "Edit",
                json!({"file_path": at, "old_string": old, "new_string": new}),
            ),
            ("MultiEdit", json!({"file_path": at, "edits": [edit]})),
        ][n]
            .clone();
        let case = format!("{tool}, after an earlier call's own bytes: {own}");
        std::fs::create_dir_all(r.tree.join(".makiba-keep")).unwrap();
        std::fs::write(r.gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
        let hunk = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n zero\n one\n-two\n+TWO\n";
        r.put(".makiba-keep/change.patch", hunk);
        // A call on another file keeps every end from being judged before the last.
        let other = r.write("b.txt", "b\n");
        r.pre("Write", &other, "toolu_other");
        if own {
            let first = r.write("a.txt", wrote);
            r.pre("Write", &first, "toolu_first");
            r.put("a.txt", wrote);
            r.passes("PostToolUse", "Write", &first, "toolu_first");
        } else {
            r.pre("Bash", &look(), "toolu_bash");
            r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        }
        r.pre(tool, &input, "toolu_file");
        r.put("a.txt", wrote);
        r.passes("PostToolUseFailure", tool, &input, "toolu_file");
        let back = json!({"command": "git apply -R .makiba-keep/change.patch"});
        r.pre("Bash", &back, "toolu_back");
        git(&r.tree, &["apply", "-R", ".makiba-keep/change.patch"]);
        r.passes("PostToolUse", "Bash", &back, "toolu_back");
        r.put("b.txt", "b\n");
        let (code, err) = r.hook("PostToolUse", "Write", &other, "toolu_other");
        assert_eq!(code, if own { 0 } else { 2 }, "{case}: {err}");
        let stands = if own { left } else { START };
        assert_eq!(r.read("a.txt").as_deref(), Some(stands), "{case}: {err}");
    });
}

/// Where a command wrote after an earlier call and a call failed after that, the earlier call's
/// bytes come back: also where a git step then brought the commit's bytes, and where the failed
/// call found no file and a command made one after it.
#[test]
fn what_comes_after_a_failed_call_costs_an_earlier_one_nothing() {
    each_tool(&["a git step", "a file made again"], |n, after| {
        let r = Run::new();
        let (tool, input) = &r.asking("a.txt")[n];
        let case = format!("{tool}, {after}");
        // A call on another file keeps every end from being judged before the last.
        let other = r.write("b.txt", "b\n");
        r.pre("Write", &other, "toolu_other");
        let earlier = "zero\none\ntwo\n";
        let first = r.write("a.txt", earlier);
        r.pre("Write", &first, "toolu_first");
        r.put("a.txt", earlier);
        r.passes("PostToolUse", "Write", &first, "toolu_first");
        r.pre("Bash", &look(), "toolu_bash");
        r.put("a.txt", "two\nother\n");
        r.passes("PostToolUse", "Bash", &look(), "toolu_bash");
        r.pre(tool, input, "toolu_file");
        if after == "a git step" {
            r.passes("PostToolUseFailure", tool, input, "toolu_file");
            let back = json!({"command": "git checkout -- a.txt"});
            r.pre("Bash", &back, "toolu_back");
            git(&r.tree, &["checkout", "--", "a.txt"]);
            r.passes("PostToolUse", "Bash", &back, "toolu_back");
            assert_eq!(r.read("a.txt").as_deref(), Some(START), "{case}");
        } else {
            std::fs::remove_file(r.tree.join("a.txt")).unwrap();
            r.passes("PostToolUseFailure", tool, input, "toolu_file");
            r.pre("Bash", &look(), "toolu_again");
            r.put("a.txt", "made\n");
            r.passes("PostToolUse", "Bash", &look(), "toolu_again");
        }
        r.put("b.txt", "b\n");
        let (code, err) = r.hook("PostToolUse", "Write", &other, "toolu_other");
        assert_eq!(code, 2, "{case}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some(earlier), "{case}: {err}");
    });
}

/// A record that cannot be read may be a command's, so a failed call vouches for nothing beside it.
#[test]
fn a_failed_call_beside_a_record_that_cannot_be_read_vouches_for_nothing() {
    each_tool(&["done", "inflight", "background"], |n, sub| {
        let r = Run::new();
        let (tool, input) = &r.asking("a.txt")[n];
        r.pre(tool, input, "toolu_file");
        std::fs::create_dir_all(r.dir.join(sub)).unwrap();
        std::fs::write(r.dir.join(sub).join("toolu_torn.json"), "{").unwrap();
        r.put("a.txt", ASKED);
        let (code, err) = r.hook("PostToolUseFailure", tool, input, "toolu_file");
        assert_eq!(code, 2, "{tool} {sub}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some(START), "{tool} {sub}");
    });
}

/// With no command near, what a failed call left of its own is not put back, and has no
/// certificate.
#[test]
fn what_a_failed_call_left_with_no_command_near_stays() {
    each_tool(&[()], |n, ()| {
        let r = Run::new();
        let (tool, input) = &r.asking("a.txt")[n];
        r.pre(tool, input, "toolu_file");
        r.put("a.txt", ASKED);
        r.passes("PostToolUseFailure", tool, input, "toolu_file");
        assert_eq!(r.read("a.txt").as_deref(), Some(ASKED), "{tool}");
        assert!(!r.holds(ASKED), "{tool}");
    });
}

/// A patch that is refused because its note cannot be kept changes no record of an earlier call of
/// any of the tools on its file, and the earlier call's own bytes count.
#[test]
fn a_patch_refused_before_it_runs_changes_no_earlier_record() {
    each_tool(&[()], |n, ()| {
        let r = Run::new();
        let (tool, first) = &r.asking("a.txt")[n];
        let [(_, later), ..] = r.asking("a.txt");
        r.pre("Bash", &look(), "toolu_bash");
        r.pre(tool, first, "toolu_first");
        r.make_stale(&format!("{}.json", record(tool, "toolu_first")));
        let before = r.inflight();
        std::fs::create_dir_all(r.dir.join("patched/toolu_later.json")).unwrap();
        let (code, err) = r.hook("PreToolUse", PATCH, &later, "toolu_later");
        assert_eq!(code, 2, "{tool}: {err}");
        assert!(err.contains("nothing of the patch ran"), "{tool}: {err}");
        assert_eq!(r.inflight(), before, "{tool}");
        r.put("a.txt", ASKED);
        let (code, err) = r.hook("PostToolUse", tool, first, "toolu_first");
        assert_eq!(code, 0, "{tool}: {err}");
        assert!(r.holds(ASKED), "{tool}: {err}");
    });
}

/// The agent is told of the call's own file that holds other bytes also where the same answer puts
/// another file back, by its name, and not of the one put back.
#[test]
fn an_unlike_file_is_told_beside_one_put_back() {
    each_tool(&[()], |n, ()| {
        let r = Run::new();
        r.pre("Bash", &look(), "toolu_first");
        r.passes("PostToolUse", "Bash", &look(), "toolu_first");
        let (tool, input) = &r.asking("a.txt")[n];
        r.pre(tool, input, "toolu_file");
        r.put("a.txt", "other\n");
        r.put("b.txt", "changed\n");
        let (code, err) = r.hook("PostToolUse", tool, input, "toolu_file");
        assert_eq!(code, 2, "{tool}: {err}");
        assert!(err.contains("changed or made b.txt"), "{tool}: {err}");
        let told = format!("Nothing is certified as this call's at {tool} of a.txt");
        assert!(err.contains(&told), "{tool}: {err}");
        assert!(!err.contains(&format!("{tool} of b.txt")), "{tool}: {err}");
        assert_eq!(r.read("a.txt").as_deref(), Some("other\n"), "{tool}");
        assert_eq!(r.read("b.txt").as_deref(), Some(START), "{tool}");
    });
}
