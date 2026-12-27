//! From the review of `tests/patch_own_bytes.rs`'s change: a call id registered twice with one patch,
//! and what working out a patch's bytes may cost.

use makiba::daemon::run_repo;
use makiba::hooks::apply_patch::{WORK, targets};
use makiba::hooks::tracked_files::{blob_id, certified};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PATCH: &str = "apply_patch";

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
    /// A run whose base holds `start` at a.txt.
    fn new(start: &str) -> Run {
        let root = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(root.path()).unwrap();
        let (repo, state, tree) = (at.join("repo"), at.join("state"), at.join("tree"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), start).unwrap();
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

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook("PreToolUse", tool, input, id);
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn put(&self, text: &str) {
        self.put_at("a.txt", text);
    }

    fn put_at(&self, rel: &str, text: &str) {
        std::fs::write(self.tree.join(rel), text).unwrap();
    }

    fn holds(&self, text: &str) -> bool {
        let raw = blob_id(text.as_bytes());
        certified(&self.dir).iter().any(|c| c.raw == raw)
    }
}

/// A patch of the lines `body`.
fn patch(body: &str) -> Value {
    json!({"command": format!("*** Begin Patch\n{body}\n*** End Patch")})
}

/// An Update of a.txt by the lines `body`.
fn update(body: &str) -> Value {
    patch(&format!("*** Update File: a.txt\n{body}"))
}

/// Two registrations of one call id with one patch are told apart by nothing at the post-hook: where
/// they give different bytes, neither's are certified. Registered twice from the same file, the call
/// counts as registered once.
#[test]
fn one_patch_registered_twice_from_different_bytes_is_not_certified() {
    let first = "one\ntwo\n";
    for (second, left, counts) in [
        (first, "one\nTWO\n", true),
        ("one\ntwo\nmore\n", "one\nTWO\nmore\n", false),
    ] {
        let r = Run::new(first);
        let input = update("@@\n-two\n+TWO");
        r.pre("Bash", &json!({"command": "true"}), "toolu_bash");
        r.pre(PATCH, &input, "toolu_same");
        r.put(second);
        r.pre(PATCH, &input, "toolu_same");
        r.put(left);
        let (code, err) = r.hook("PostToolUse", PATCH, &input, "toolu_same");
        assert_eq!(code, if counts { 0 } else { 2 }, "{second:?}: {err}");
        assert_eq!(r.holds(left), counts, "{second:?}");
    }
}

/// Nor does another call registered under the id in between, of a patch or of another tool, make the
/// first one forgotten.
#[test]
fn a_call_between_two_registrations_of_one_patch_does_not_hide_the_first() {
    for between in [
        (PATCH, patch("*** Add File: n.txt\n+n")),
        ("Bash", json!({"command": "true"})),
    ] {
        let r = Run::new("one\ntwo\n");
        let input = update("@@\n-two\n+TWO");
        r.pre("Bash", &json!({"command": "true"}), "toolu_bash");
        r.pre(PATCH, &input, "toolu_same");
        r.pre(between.0, &between.1, "toolu_same");
        r.put("one\ntwo\nmore\n");
        r.pre(PATCH, &input, "toolu_same");
        let left = "one\nTWO\nmore\n";
        r.put(left);
        let (code, err) = r.hook("PostToolUse", PATCH, &input, "toolu_same");
        assert_eq!(code, 2, "{}: {err}", between.0);
        assert!(!r.holds(left), "{}", between.0);
    }
}

/// The bytes that stood where the patch writes count as well: a patch that leaves a file as it was
/// vouches for nothing, and only one of the two registrations may have.
#[test]
fn one_patch_registered_twice_over_different_bytes_is_not_certified() {
    let add = patch("*** Add File: n.txt\n+one\n+TWO");
    let moved = patch("*** Update File: a.txt\n*** Move to: n.txt\n@@\n-two\n+TWO");
    for (case, input) in [("add", add), ("move", moved)] {
        let r = Run::new("one\ntwo\n");
        let left = "one\nTWO\n";
        r.pre("Bash", &json!({"command": "true"}), "toolu_bash");
        r.put_at("n.txt", left);
        r.pre(PATCH, &input, "toolu_same");
        r.put_at("n.txt", "between\n");
        r.pre(PATCH, &input, "toolu_same");
        r.put_at("n.txt", left);
        let (code, err) = r.hook("PostToolUse", PATCH, &input, "toolu_same");
        assert_eq!(code, 2, "{case}: {err}");
        assert!(!r.holds(left), "{case}");
    }
}

/// A blank line a patch only names, with an added line after it, is added with it where the file has
/// none: what codex-cli 0.179.0 was measured to do.
#[test]
fn a_blank_line_named_but_not_there_is_added_with_the_line_after_it() {
    let r = Run::new("one\ntwo\n");
    let input = update("@@\n two\n \n+x");
    r.pre(PATCH, &input, "toolu_patch");
    let left = "one\ntwo\n\nx\n";
    r.put(left);
    let (code, err) = r.hook("PostToolUse", PATCH, &input, "toolu_patch");
    assert_eq!(code, 0, "{err}");
    assert!(r.holds(left));
}

/// The file's length is counted before it is read, and its lines before each is held: a file of
/// blank lines, far more than any source has, is past the work.
#[test]
fn what_a_patch_starts_from_is_counted_before_it_is_read() {
    let mut payload = update("@@\n+x");
    payload = json!({"cwd": "/nowhere", "tool_input": payload});
    let named = targets(&payload).unwrap();
    let target = named.last().unwrap();
    let mut not_text = vec![b'a'; 1_000_000];
    not_text.push(0xff);
    let mut work = WORK;
    assert_eq!(target.leaves(Some(&not_text), &mut work), None);
    assert!(work <= WORK - not_text.len(), "{work}");
    let blank = "\n".repeat(10_000_000);
    let mut work = WORK;
    assert!(target.leaves(Some(blank.as_bytes()), &mut work).is_none());
    // An ordinary file is well within it.
    let plain = "a line of a file\n".repeat(20_000);
    let mut work = WORK;
    assert!(target.leaves(Some(plain.as_bytes()), &mut work).is_some());
    assert!(work > WORK / 2, "{work}");
}
