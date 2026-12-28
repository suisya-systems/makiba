//! From the review of `tests/patch_own_bytes.rs`'s change: a call id registered twice with one patch,
//! and what working out a patch's bytes may cost.

use makiba::daemon::run_repo;
use makiba::hooks::apply_patch::{WORK, targets};
use makiba::hooks::tracked_files::{blob_id, calls_ended, certified, open_calls, reset_state};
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

/// Nor does anything that happens between the two make the first one forgotten.
#[test]
fn nothing_between_two_registrations_of_one_patch_hides_the_first() {
    let input = &update("@@\n-two\n+TWO");
    let other = &patch("*** Add File: n.txt\n+n");
    let look = &json!({"command": "true"});
    let (posted, failed) = ("PostToolUse", "PostToolUseFailure");
    let passes = |r: &Run, event: &str, tool: &str, input: &Value| {
        let (code, err) = r.hook(event, tool, input, "toolu_same");
        assert_eq!(code, 0, "{event} of {tool}: {err}");
    };
    let started = |r: &Run, tool: &str, input: &Value| passes(r, "PreToolUse", tool, input);
    let relaunched = |r: &Run| {
        calls_ended(&r.dir, &open_calls(&r.dir)).unwrap();
        r.pre("Bash", look, "toolu_next");
    };
    type Between<'a> = (&'a str, &'a (dyn Fn(&Run) + Sync));
    let orders: [Between; 12] = [
        ("nothing", &|_| {}),
        ("a patch", &|r| started(r, PATCH, other)),
        ("a patch that ended", &|r| {
            started(r, PATCH, other);
            r.put_at("n.txt", "n\n");
            passes(r, posted, PATCH, other);
        }),
        ("a patch that failed", &|r| {
            started(r, PATCH, other);
            passes(r, failed, PATCH, other);
        }),
        ("a command", &|r| started(r, "Bash", look)),
        ("a command that ended", &|r| {
            started(r, "Bash", look);
            passes(r, posted, "Bash", look);
        }),
        ("the patch failed", &|r| passes(r, failed, PATCH, input)),
        ("the patch ended", &|r| {
            r.put("one\nTWO\n");
            passes(r, posted, PATCH, input);
        }),
        ("a relaunch", &relaunched),
        ("a patch that ended and a relaunch", &|r| {
            started(r, PATCH, other);
            r.put_at("n.txt", "n\n");
            passes(r, posted, PATCH, other);
            relaunched(r);
        }),
        ("a rebuild", &|r| {
            reset_state(&r.dir).unwrap();
            r.pre("Bash", look, "toolu_next");
        }),
        ("the patch on other bytes and back", &|r| {
            r.put("one\ntwo\nmore\n");
            started(r, PATCH, input);
            r.put("one\ntwo\n");
            started(r, PATCH, input);
        }),
    ];
    let holds = |(case, between): Between| {
        let r = Run::new("one\ntwo\n");
        r.pre("Bash", look, "toolu_bash");
        started(&r, PATCH, input);
        between(&r);
        r.put("one\ntwo\nmore\n");
        started(&r, PATCH, input);
        let left = "one\nTWO\nmore\n";
        r.put(left);
        let (code, err) = r.hook(posted, PATCH, input, "toolu_same");
        assert_eq!(code, 2, "{case}: {err}");
        assert!(!r.holds(left), "{case}");
        // Nor is it known again once it starts from the first bytes.
        r.put("one\ntwo\n");
        started(&r, PATCH, input);
        r.put("one\nTWO\n");
        let had = r.holds("one\nTWO\n");
        r.hook(posted, PATCH, input, "toolu_same");
        assert_eq!(r.holds("one\nTWO\n"), had, "{case}");
    };
    // Each order in a run of its own, a few at a time.
    for some in orders.chunks(4) {
        std::thread::scope(|s| {
            for order in some {
                s.spawn(|| holds(*order));
            }
        });
    }
}

/// What the pre-hook saw is kept whole or the patch does not start: neither where a file there
/// cannot be read, nor where none can be written. It counts under the next id.
#[test]
fn a_patch_whose_start_cannot_be_kept_or_read_does_not_start() {
    let input = update("@@\n-two\n+TWO");
    let left = "one\nTWO\n";
    // The last stands where the file is written before it gets its name.
    for (at, held) in [
        ("toolu_patch.json", Some("")),
        ("toolu_patch.json", Some("{\"a\": [")),
        ("toolu_patch.json", Some("[]")),
        ("toolu_patch.json", None),
        (".toolu_patch.part", None),
    ] {
        let r = Run::new("one\ntwo\n");
        let file = r.dir.join("patched").join(at);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        match held {
            Some(text) => std::fs::write(&file, text).unwrap(),
            None => std::fs::create_dir(&file).unwrap(),
        }
        let (code, err) = r.hook("PreToolUse", PATCH, &input, "toolu_patch");
        let told = code == 2 && err.contains("nothing of the patch ran");
        assert!(told, "{at} {held:?}: {code} {err}");
        assert!(!err.contains("the run is stopped"), "{err}");
        let inflight = std::fs::read_dir(r.dir.join("inflight"));
        assert_eq!(inflight.map_or(0, Iterator::count), 0, "{at} {held:?}");
        r.pre(PATCH, &input, "toolu_next");
        r.put(left);
        let (code, err) = r.hook("PostToolUse", PATCH, &input, "toolu_next");
        assert_eq!(code, 0, "{at} {held:?}: {err}");
        assert!(r.holds(left), "{at} {held:?}");
    }
}

/// Nor is a patch forgotten that was sent while the file could not be read, once it can be again.
#[test]
fn a_patch_registered_while_the_file_could_not_be_read_is_not_forgotten() {
    let r = Run::new("one\ntwo\n");
    let input = update("@@\n-two\n+TWO");
    let other = patch("*** Add File: n.txt\n+n");
    r.pre("Bash", &json!({"command": "true"}), "toolu_bash");
    r.pre(PATCH, &other, "toolu_same");
    let (file, aside) = (r.dir.join("patched/toolu_same.json"), r.dir.join("aside"));
    std::fs::rename(&file, &aside).unwrap();
    std::fs::create_dir(&file).unwrap();
    let (first, err) = r.hook("PreToolUse", PATCH, &input, "toolu_same");
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&aside, &file).unwrap();
    r.put("one\ntwo\nmore\n");
    r.pre(PATCH, &input, "toolu_same");
    let left = "one\nTWO\nmore\n";
    r.put(left);
    r.hook("PostToolUse", PATCH, &input, "toolu_same");
    // Either the first never ran, or the two are not told apart and neither counts.
    assert!(first == 2 || !r.holds(left), "{first}: {err}");
}

/// A hook that ended between that file and the call's record leaves a call with no record, which
/// certifies nothing; its pre-hook run again on the same bytes makes it whole.
#[test]
fn a_patch_whose_record_was_not_written_certifies_nothing() {
    let input = update("@@\n-two\n+TWO");
    let left = "one\nTWO\n";
    for again in [false, true] {
        let r = Run::new("one\ntwo\n");
        r.pre("Bash", &json!({"command": "true"}), "toolu_bash");
        r.pre(PATCH, &input, "toolu_patch");
        std::fs::remove_file(r.dir.join("inflight/toolu_patch.0.json")).unwrap();
        if again {
            r.pre(PATCH, &input, "toolu_patch");
        }
        r.put(left);
        let (_, err) = r.hook("PostToolUse", PATCH, &input, "toolu_patch");
        assert_eq!(r.holds(left), again, "{err}");
    }
}

/// Two pre-hooks at once run one after the other, and neither's patch is lost from the file.
#[test]
fn two_patches_registered_at_once_under_one_id_are_both_kept() {
    let r = Run::new("one\ntwo\n");
    r.pre("Bash", &json!({"command": "true"}), "toolu_bash");
    let (one, two) = (update("@@\n-two\n+TWO"), update("@@\n-one\n+ONE"));
    std::thread::scope(|s| {
        for input in [&one, &two] {
            s.spawn(|| r.pre(PATCH, input, "toolu_same"));
        }
    });
    r.put("one\ntwo\nmore\n");
    for (input, left) in [(&one, "one\nTWO\nmore\n"), (&two, "ONE\ntwo\nmore\n")] {
        r.put("one\ntwo\nmore\n");
        r.pre(PATCH, input, "toolu_same");
        r.put(left);
        let (code, err) = r.hook("PostToolUse", PATCH, input, "toolu_same");
        assert_eq!(code, 2, "{err}");
        assert!(!r.holds(left), "{left:?}");
    }
}

/// The agent is told of a patch's file that holds other bytes also where the same answer puts
/// another file back, and not of the one put back.
#[test]
fn other_bytes_are_told_beside_a_file_put_back() {
    let r = Run::new("one\ntwo\n");
    let look = json!({"command": "true"});
    r.pre("Bash", &look, "toolu_first");
    assert_eq!(r.hook("PostToolUse", "Bash", &look, "toolu_first").0, 0);
    let input = patch("*** Add File: n.txt\n+n");
    r.pre(PATCH, &input, "toolu_patch");
    r.put_at("n.txt", "other\n");
    r.put("changed\n");
    let (code, err) = r.hook("PostToolUse", PATCH, &input, "toolu_patch");
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("changed or made a.txt"), "{err}");
    let told = "Nothing is certified as this call's at apply_patch of n.txt. ";
    assert!(err.contains(told), "{err}");
    assert!(err.contains("Add File"), "{err}");
    assert!(!err.contains("apply_patch of a.txt"), "{err}");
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
