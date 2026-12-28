//! Issues 2794 and 2536, diff review round 1: an `apply_patch` never certifies the bytes of an Edit
//! still in flight on its file, one gone stale or whose id carries an old refusal mark included;
//! such an Edit is named when it is undone; and the forms of an Edit end where they were measured.
//!
//! The harness is a small copy of tests/edit_batch_2794.rs's.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::{blob_id, certified};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const START: &str = "one\ntwo\nthree\n";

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
    fn new(start: &str) -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), start).unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(dir.join("refused")).unwrap();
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

    fn post(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook("PostToolUse", tool, input, id);
        assert_eq!(code, 0, "{id}: {err}");
    }

    fn edit(&self, old: &str, new: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "old_string": old, "new_string": new})
    }

    fn put(&self, text: &str) {
        std::fs::write(self.tree.join("a.txt"), text).unwrap();
    }

    fn read(&self) -> String {
        std::fs::read_to_string(self.tree.join("a.txt")).unwrap()
    }

    /// The mark a hook's refusal of the call `id` leaves.
    fn mark(&self, id: &str) {
        std::fs::write(self.dir.join("refused").join(id), "").unwrap();
    }

    /// The record of the call `id` in flight made older than the stale limit.
    fn age(&self, id: &str) {
        let f = self.dir.join("inflight").join(format!("{id}.json"));
        let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
        v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// One Edit with a refused Bash call near, and what the next call's check then says.
    fn beside_a_refused_bash(&self, input: &Value, left: &str) -> (i32, String) {
        let bash = json!({"command": "true"});
        self.mark("toolu_no");
        self.pre("Bash", &bash, "toolu_no");
        self.pre("Edit", input, "toolu_edit");
        self.put(left);
        self.post("Edit", input, "toolu_edit");
        self.age("toolu_no");
        self.hook("PreToolUse", "Bash", &bash, "toolu_next")
    }
}

fn id_of(text: &str) -> String {
    blob_id(text.as_bytes())
}

/// An Add that finds an Edit in flight on its file, though the Edit is stale or its id carries the
/// mark of an earlier refusal, does not certify the bytes there, which may be the Edit's.
#[test]
fn a_patch_never_certifies_what_an_edit_beside_it_wrote() {
    for stale in [true, false] {
        let r = Run::new(START);
        let patch = "*** Begin Patch\n*** Add File: a.txt\n+added\n*** End Patch";
        let patch = json!({ "command": patch });
        if !stale {
            r.mark("toolu_edit");
        }
        r.pre("Edit", &r.edit("two", "TWO"), "toolu_edit");
        if stale {
            r.age("toolu_edit");
        }
        r.pre("apply_patch", &patch, "toolu_patch");
        r.put("one\nTWO\nthree\n");
        let (code, err) = r.hook("PostToolUse", "apply_patch", &patch, "toolu_patch");
        // The bytes stay, with no certificate for the push, and the agent is told.
        let left = "one\nTWO\nthree\n";
        assert_eq!((code, r.read().as_str()), (2, left), "stale {stale}: {err}");
        assert!(err.contains("a.txt"), "stale {stale}: {err}");
        assert!(certified(&r.dir).is_empty(), "stale {stale}");
    }
}

/// A call that takes the id of one still in flight on its file certifies only its own input's
/// bytes: those there may be the earlier call's, whose record it replaces.
#[test]
fn a_call_with_the_id_of_one_in_flight_never_certifies_that_ones_bytes() {
    let patch = "*** Begin Patch\n*** Add File: a.txt\n+added\n*** End Patch";
    let patch = json!({ "command": patch });
    for patch_first in [true, false] {
        for stale in [true, false] {
            let r = Run::new(START);
            let edit = r.edit("two", "TWO");
            let mut calls = [
                ("apply_patch", &patch, "added\n", "toolu_same.0"),
                ("Edit", &edit, "one\nTWO\nthree\n", "toolu_same"),
            ];
            if !patch_first {
                calls.reverse();
            }
            let [(tool, input, left, record), (then, its, _, _)] = calls;
            r.pre(tool, input, "toolu_same");
            if stale {
                r.age(record);
            }
            r.pre(then, its, "toolu_same");
            r.put(left);
            let (code, err) = r.hook("PostToolUse", then, its, "toolu_same");
            let case = format!("{tool} first, stale {stale}: {err}");
            // Of a patch's file the agent is told.
            let told = if patch_first { 0 } else { 2 };
            assert_eq!((code, r.read().as_str()), (told, left), "{case}");
            assert!(certified(&r.dir).is_empty(), "{case}");
        }
    }
}

/// Straight quotes stand for curly ones at the start and at the end of a file, and beside other
/// characters of more than one byte.
#[test]
fn curly_quotes_are_found_at_each_end_and_beside_long_characters() {
    for (start, left) in [
        ("“é”ü two\n", "“n”ü two\n"),
        ("two\n→“é”", "two\n→“n”"),
        ("→“é”ü\n", "→“n”ü\n"),
    ] {
        let r = Run::new(start);
        let (code, err) = r.beside_a_refused_bash(&r.edit("\"é\"", "\"n\""), left);
        assert_eq!((code, r.read().as_str()), (0, left), "{start:?}: {err}");
        let certs = certified(&r.dir);
        assert_eq!(certs.len(), 1, "{start:?}");
        assert_eq!(certs[0].raw, id_of(left), "{start:?}");
    }
}

/// Two places that share a quote are more than one, so the forms do not tell which was meant.
#[test]
fn a_text_that_overlaps_itself_is_no_form() {
    let start = "“x”x”\n";
    for all in [false, true] {
        let r = Run::new(start);
        let mut input = r.edit("\"x\"", "\"n\"");
        input["replace_all"] = json!(all);
        let (code, err) = r.beside_a_refused_bash(&input, "“n”x”\n");
        assert_eq!((code, r.read().as_str()), (2, start), "all {all}: {err}");
        assert!(certified(&r.dir).is_empty(), "all {all}");
    }
}

/// An Edit whose id an earlier, refused call had is named when its bytes are undone.
#[test]
fn an_undone_edit_with_an_old_refusal_mark_is_named() {
    let r = Run::new(START);
    r.mark("toolu_edit");
    r.pre("Edit", &r.edit("two", "TWO"), "toolu_edit");
    r.age("toolu_edit");
    r.put("one\nTWO\nthree\n");
    let (code, err) = r.hook(
        "PreToolUse",
        "Bash",
        &json!({"command": "true"}),
        "toolu_next",
    );
    assert_eq!((code, r.read().as_str()), (2, START), "{err}");
    assert!(err.contains("Edit of a.txt: \"two\""), "{err}");
}

/// Curly quotes in the input for the file's straight ones are not one of the forms.
#[test]
fn curly_quotes_given_for_straight_ones_are_no_form() {
    let start = "one\na \"beta\" z\n";
    let r = Run::new(start);
    let input = r.edit("“beta”", "new");
    let (code, err) = r.beside_a_refused_bash(&input, "one\na new z\n");
    assert_eq!((code, r.read().as_str()), (2, start), "{err}");
    assert!(certified(&r.dir).is_empty());
}

/// A line taken out with its own newline leaves the empty line after it, as measured: only a text
/// given with no newline takes one more.
#[test]
fn a_line_taken_out_with_its_newline_takes_no_other() {
    let start = "one\ntwo\n\nthree\n";
    let r = Run::new(start);
    let left = "one\n\nthree\n";
    let (code, err) = r.beside_a_refused_bash(&r.edit("two\n", ""), left);
    assert_eq!((code, r.read().as_str()), (0, left), "{err}");
    let certs = certified(&r.dir);
    assert_eq!(certs.len(), 1);
    assert_eq!(certs[0].raw, id_of(left));
}

/// A long text that almost repeats is looked for in time that grows with its length alone: the
/// hook answers within its own budget, past which it refuses, that the bytes are not the Edit's.
#[test]
fn a_long_repeating_text_is_answered_within_the_budget() {
    let r = Run::new(&format!("{}\n", "a".repeat(400_000)));
    let input = r.edit(&format!("{}b", "a".repeat(200_000)), "new");
    r.pre("Edit", &input, "toolu_edit");
    r.put("new\n");
    let (code, err) = r.hook("PostToolUse", "Edit", &input, "toolu_edit");
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("write the whole file"), "{err}");
}
