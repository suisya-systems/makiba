//! Issue 2806: the post-hook of a file-tool call that comes after the call went stale.
//!
//! A call whose post-hook has not run a minute after it began no longer holds judging back, so the
//! check may put its file back while it is in flight. Its late post-hook certifies only the bytes
//! its own input gives, never what the check or another call left there, and says so when it finds
//! other bytes, so that the call can be made again.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::{blob_id, certified, let_through};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const START: &str = "one\ntwo\nthree\n";
/// Bytes no file tool wrote, which a git step brought in: the push refuses them.
const STRAY: &str = "stray two\n";
const AGAIN: &str = "make it again";
const MINUTES: u64 = 120_000;
const TWO_DAYS: u64 = 2 * 86_400_000;

fn git(dir: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn id_of(text: &str) -> String {
    blob_id(text.as_bytes())
}

/// The input of an `apply_patch` call with these lines.
fn patch(lines: &[&str]) -> Value {
    json!({"command": format!("*** Begin Patch\n{}\n*** End Patch", lines.join("\n"))})
}

struct Run {
    gitdir: PathBuf,
    tree: PathBuf,
    hooks: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    base: String,
    /// Removed when the run is dropped.
    _root: tempfile::TempDir,
}

impl Run {
    /// A run whose last accepted state holds `STRAY` at a.txt: a git step alone in its call
    /// checked it out of a commit that no file tool's bytes went into.
    fn new() -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], "");
        std::fs::write(repo.join("a.txt"), START).unwrap();
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "a.txt", "b.txt"], "");
        git(&repo, &["commit", "-q", "-m", "first"], "");
        let base = git(&repo, &["rev-parse", "HEAD"], "");
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(dir.join("refused")).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let r = Run {
            gitdir,
            tree,
            hooks,
            dir,
            home,
            base,
            _root: temp,
        };
        let blob = git(&r.tree, &["hash-object", "-w", "--stdin"], STRAY);
        let made = git(
            &r.tree,
            &["mktree"],
            &format!("100644 blob {blob}\ta.txt\n"),
        );
        let commit = git(&r.tree, &["commit-tree", "-m", "stray", &made], "");
        r.bash(&["checkout", &commit, "--", "a.txt"], "toolu_checkout");
        assert_eq!(r.read(), STRAY);
        assert!(!r.pushable(STRAY));
        r
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook_in(&self.tree, event, tool, input, id)
    }

    /// The hook on one event of the call `id`, made in the folder `cwd`.
    fn hook_in(
        &self,
        cwd: &Path,
        event: &str,
        tool: &str,
        input: &Value,
        id: &str,
    ) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": cwd, "session_id": "s",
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
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook("PostToolUse", tool, input, id)
    }

    /// A whole Bash call that runs git with `args`.
    fn bash(&self, args: &[&str], id: &str) {
        let input = json!({"command": format!("git {}", args.join(" "))});
        self.pre("Bash", &input, id);
        git(&self.tree, args, "");
        let (code, err) = self.post("Bash", &input, id);
        assert_eq!(code, 0, "post of {id}: {err}");
    }

    /// The pre-hook of a harmless next call, where the calls gone stale are judged.
    fn next(&self) -> (i32, String) {
        self.hook("PreToolUse", "Read", &json!({}), "toolu_next")
    }

    fn write(&self, content: &str) -> Value {
        json!({"file_path": self.tree.join("a.txt"), "content": content})
    }

    /// A Write of the other file, b.txt.
    fn other(&self, content: &str) -> Value {
        json!({"file_path": self.tree.join("b.txt"), "content": content})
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

    /// Every record in flight made older by `ms`.
    fn age(&self, ms: u64) {
        self.age_of("", ms);
    }

    /// The records in flight whose names start with `id` made older by `ms`.
    fn age_of(&self, id: &str, ms: u64) {
        for f in std::fs::read_dir(self.dir.join("inflight")).unwrap() {
            let f = f.unwrap();
            if !f.file_name().to_string_lossy().starts_with(id) {
                continue;
            }
            let f = f.path();
            let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - ms);
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }

    /// The certified raw ids, each with its source's.
    fn certs(&self) -> Vec<(String, Option<String>)> {
        certified(&self.dir)
            .into_iter()
            .map(|c| (c.raw, c.source.map(|(raw, _)| raw)))
            .collect()
    }

    /// Whether the push would let `text` through, with the base's content trusted.
    fn pushable(&self, text: &str) -> bool {
        let trusted: BTreeSet<String> = [id_of(START), id_of("b\n")].into();
        let_through(&certified(&self.dir), &trusted).contains(&id_of(text))
    }

    /// Why the push of a commit of a.txt as it is now is refused, if it is.
    fn push(&self) -> Option<String> {
        self.bash(&["add", "a.txt"], "toolu_add");
        self.bash(&["commit", "-q", "-m", "work"], "toolu_commit");
        let head = git(&self.tree, &["rev-parse", "HEAD"], "");
        push_refusal(
            &self.hooks,
            &self.gitdir,
            "t",
            "makiba/t",
            &self.base,
            &head,
            &Ledger::default(),
        )
        .unwrap()
    }

    /// The next call's check puts a.txt, which holds `now`, back to `to`, and names `call`.
    fn undone(&self, now: &str, to: &str, call: &str) {
        self.age(MINUTES);
        assert_eq!(self.read(), now);
        let (code, err) = self.next();
        assert_eq!((code, self.read().as_str()), (2, to), "{err}");
        assert!(err.contains(call), "{err}");
    }
}

/// The case the Issue reads in the code: a Write goes stale and is undone, and its post-hook then
/// finds the bytes the check put back. They are not certified and the push refuses them; the agent
/// is told by the Write's own post-hook, and the Write made again stays.
#[test]
fn an_undone_write_certifies_nothing_late_and_can_be_made_again() {
    let r = Run::new();
    let write = r.write("mine\n");
    r.pre("Write", &write, "toolu_write");
    r.put("mine\n");
    r.undone("mine\n", STRAY, "Write of a.txt: \"mine\"");
    let (code, err) = r.post("Write", &write, "toolu_write");
    assert_eq!(r.read(), STRAY);
    assert_eq!(r.certs(), [], "the late post-hook certified bytes");
    assert!(code == 2 && err.contains("(line S-27: "), "{code} {err}");
    assert!(err.contains("Write of a.txt: \"mine\""), "{err}");
    assert!(err.contains(AGAIN), "{err}");
    // A second post-hook of the call has no record to certify by.
    r.post("Write", &write, "toolu_write");
    assert_eq!(r.certs(), []);
    // Made again, it stays and is certified as its own.
    r.pre("Write", &write, "toolu_again");
    r.put("mine\n");
    let (code, err) = r.post("Write", &write, "toolu_again");
    assert_eq!((code, r.read().as_str()), (0, "mine\n"), "{err}");
    assert_eq!(r.certs(), [(id_of("mine\n"), None)]);
    assert_eq!(r.push(), None);
}

/// The push itself refuses what the late post-hook found.
#[test]
fn the_push_refuses_what_a_late_write_found() {
    let r = Run::new();
    let write = r.write("mine\n");
    r.pre("Write", &write, "toolu_write");
    r.put("mine\n");
    r.undone("mine\n", STRAY, "Write of a.txt: \"mine\"");
    r.post("Write", &write, "toolu_write");
    let why = r.push().expect("bytes no file tool wrote are refused");
    assert!(why.contains("a.txt"), "{why}");
}

/// A call judged before it wrote keeps what it had: its own content is certified late as in time,
/// a Write's with no source and an Edit's from what it read, and nothing is said.
#[test]
fn a_late_call_certifies_its_own_content_as_before() {
    let r = Run::new();
    let write = r.write("mine\ntwo\n");
    r.pre("Write", &write, "toolu_write");
    r.age(MINUTES);
    assert_eq!(r.next().0, 0);
    r.put("mine\ntwo\n");
    let (code, err) = r.post("Write", &write, "toolu_write");
    assert_eq!(code, 0, "{err}");
    let edit = r.edit("two", "TWO");
    r.pre("Edit", &edit, "toolu_edit");
    r.age(MINUTES);
    assert_eq!(r.next().0, 0);
    r.put("mine\nTWO\n");
    let (code, err) = r.post("Edit", &edit, "toolu_edit");
    assert_eq!((code, r.read().as_str()), (0, "mine\nTWO\n"), "{err}");
    let own = id_of("mine\ntwo\n");
    assert_eq!(
        r.certs(),
        [(own.clone(), None), (id_of("mine\nTWO\n"), Some(own))]
    );
}

/// The check puts the file back to what an Edit of the held batch left, whose own source the push
/// does not let through: the late Write does not vouch for the Edit's bytes.
#[test]
fn a_late_write_does_not_vouch_for_an_edit_judged_with_it() {
    let r = Run::new();
    // A call on another file holds the batch, so the Edit is not judged before the Write begins.
    r.pre("Write", &r.other("b\n"), "toolu_hold");
    let (edit, write) = (r.edit("two", "TWO"), r.write("mine\n"));
    r.pre("Edit", &edit, "toolu_edit");
    r.put("stray TWO\n");
    let (code, err) = r.post("Edit", &edit, "toolu_edit");
    assert_eq!(code, 0, "{err}");
    r.pre("Write", &write, "toolu_write");
    r.put("mine\n");
    r.undone("mine\n", "stray TWO\n", "Write of a.txt: \"mine\"");
    let (_, err) = r.post("Write", &write, "toolu_write");
    assert_eq!(r.read(), "stray TWO\n");
    assert!(!r.pushable("stray TWO\n"), "{:?}", r.certs());
    assert!(err.contains(AGAIN), "{err}");
}

/// Neither an old refusal mark of the call's id, for which no batch marks the call as judged, nor
/// a call still in flight, which holds the late post-hook's own judging back, changes the answer.
#[test]
fn an_old_refusal_mark_or_a_busy_batch_changes_nothing() {
    for marked in [true, false] {
        let r = Run::new();
        if marked {
            std::fs::write(r.dir.join("refused/toolu_write"), "").unwrap();
        }
        let write = r.write("mine\n");
        r.pre("Write", &write, "toolu_write");
        r.put("mine\n");
        r.undone("mine\n", STRAY, "Write of a.txt: \"mine\"");
        if !marked {
            r.pre("Write", &r.other("b\n"), "toolu_busy");
        }
        let (code, err) = r.post("Write", &write, "toolu_write");
        assert_eq!(r.certs(), [], "marked {marked}");
        assert!(code == 2 && err.contains(AGAIN), "marked {marked}: {err}");
    }
}

/// Two Writes of one file, both stale and undone, then both late, in each order: neither certifies
/// what is there, and each is named by its own post-hook.
#[test]
fn two_late_writes_of_one_file_certify_nothing() {
    for order in [[0, 1], [1, 0]] {
        let r = Run::new();
        let calls = [("first\n", "toolu_a"), ("second\n", "toolu_b")];
        for (text, id) in calls {
            r.pre("Write", &r.write(text), id);
            r.put(text);
        }
        r.undone("second\n", STRAY, "Write of a.txt: \"first\"");
        for i in order {
            let (text, id) = calls[i];
            let (code, err) = r.post("Write", &r.write(text), id);
            assert_eq!(r.certs(), [], "{order:?}");
            let named = format!("Write of a.txt: {:?}", text.trim());
            assert!(code == 2 && err.contains(&named), "{order:?}: {err}");
        }
        assert_eq!(r.read(), STRAY);
    }
}

/// A late post-hook that finds the record of a later call with the same id, on another file, does
/// not certify that file: with its own record replaced, posted once already, or lapsed after a day.
#[test]
fn a_late_post_hook_does_not_certify_by_another_calls_record() {
    for gone in ["replaced", "posted", "lapsed"] {
        let r = Run::new();
        let late = r.other("late\n");
        r.pre("Write", &late, "toolu_same");
        r.age(if gone == "lapsed" { TWO_DAYS } else { MINUTES });
        assert_eq!(r.next().0, 0, "{gone}");
        if gone == "posted" {
            r.post("Write", &late, "toolu_same");
        }
        let before = r.certs();
        r.pre("Write", &r.write("mine\n"), "toolu_same");
        r.post("Write", &late, "toolu_same");
        assert!(!r.pushable(STRAY), "{gone}");
        // What the first post-hook certified in time, b.txt's own bytes, is all there may be.
        assert_eq!(r.certs(), before, "{gone}");
    }
}

/// The same between two patches of one file: an Add that took the id of a stale Update does not
/// certify what the Update made of a source the push refuses.
#[test]
fn a_late_patch_does_not_certify_by_a_later_patchs_record() {
    let r = Run::new();
    let update = patch(&["*** Update File: a.txt", "@@", "+more"]);
    r.pre("apply_patch", &update, "toolu_same");
    r.age(MINUTES);
    assert_eq!(r.next().0, 0);
    let add = patch(&["*** Add File: a.txt", "+added"]);
    r.pre("apply_patch", &add, "toolu_same");
    let left = format!("{STRAY}more\n");
    r.put(&left);
    r.post("apply_patch", &update, "toolu_same");
    assert!(!r.pushable(&left), "{:?}", r.certs());
}

/// The same patch text in two folders is of two files: the late post-hook of the one made in `sub`
/// does not certify what is at the root's file, nor in a folder whose name only adds a newline.
#[test]
fn a_late_patch_does_not_certify_the_same_name_in_another_folder() {
    let add = patch(&["*** Add File: a.txt", "+mine"]);
    for name in ["sub\n", ""] {
        let r = Run::new();
        let (sub, later) = (r.tree.join("sub"), r.tree.join(name));
        std::fs::create_dir(&sub).unwrap();
        std::fs::create_dir_all(&later).unwrap();
        let (code, err) = r.hook_in(&sub, "PreToolUse", "apply_patch", &add, "toolu_same");
        assert_eq!(code, 0, "{name:?}: {err}");
        r.age(MINUTES);
        assert_eq!(r.next().0, 0, "{name:?}");
        let (code, err) = r.hook_in(&later, "PreToolUse", "apply_patch", &add, "toolu_same");
        assert_eq!(code, 0, "{name:?}: {err}");
        std::fs::write(later.join("a.txt"), "program\n").unwrap();
        r.hook_in(&sub, "PostToolUse", "apply_patch", &add, "toolu_same");
        assert_eq!(r.certs(), [], "{name:?}");
    }
}

/// A late patch's removal, put back because a Bash call ran in its span, is named; one that stands
/// is not spoken of.
#[test]
fn a_late_removal_is_named_only_when_it_is_put_back() {
    for beside in [true, false] {
        let r = Run::new();
        // A call on another file holds the batch until the removal's post-hook has run.
        r.pre("Write", &r.other("b\n"), "toolu_hold");
        let remove = patch(&["*** Delete File: a.txt"]);
        r.pre("apply_patch", &remove, "toolu_remove");
        if beside {
            r.bash(&["status"], "toolu_beside");
        }
        std::fs::remove_file(r.tree.join("a.txt")).unwrap();
        r.age_of("toolu_remove", MINUTES);
        assert_eq!(r.next().0, 0);
        let (code, err) = r.post("apply_patch", &remove, "toolu_remove");
        assert_eq!(code, 0, "{err}");
        r.age(MINUTES);
        let (code, err) = r.next();
        assert_eq!(r.tree.join("a.txt").exists(), beside, "{err}");
        assert_eq!(code, if beside { 2 } else { 0 }, "{err}");
        assert_eq!(err.contains("apply_patch of a.txt"), beside, "{err}");
        assert_eq!(r.certs(), []);
    }
}

/// A late Edit whose bytes the check cannot compute (mixed line ends) stays on the disk with no
/// certificate. The agent is told, and the whole file written again leaves the run.
#[test]
fn a_late_edit_that_cannot_be_told_is_said_and_not_undone() {
    let r = Run::new();
    let mixed = "one\r\ntwo\nthree\n";
    r.pre("Write", &r.write(mixed), "toolu_mixed");
    r.put(mixed);
    assert_eq!(r.post("Write", &r.write(mixed), "toolu_mixed").0, 0);
    let (edit, left) = (r.edit("two", ""), "one\r\nthree\n");
    r.pre("Edit", &edit, "toolu_edit");
    r.age(MINUTES);
    assert_eq!(r.next().0, 0);
    r.put(left);
    let (code, err) = r.post("Edit", &edit, "toolu_edit");
    assert_eq!(r.read(), left);
    assert!(!r.pushable(left));
    assert!(code == 2 && err.contains("Edit of a.txt: \"two\""), "{err}");
    assert!(err.contains("write the whole file"), "{err}");
    r.pre("Write", &r.write(left), "toolu_whole");
    r.put(left);
    assert_eq!(r.post("Write", &r.write(left), "toolu_whole").0, 0);
    assert_eq!(r.push(), None);
}

/// An `apply_patch` gone stale certifies only the bytes it gives: not, as here, what the check put
/// back over bytes that a program left before the patch began.
#[test]
fn a_late_patch_certifies_nothing() {
    let r = Run::new();
    r.pre("Write", &r.other("b\n"), "toolu_hold");
    r.put("program\n");
    let add = patch(&["*** Add File: a.txt", "+mine"]);
    r.pre("apply_patch", &add, "toolu_patch");
    r.put("mine\n");
    r.undone("mine\n", STRAY, "apply_patch of a.txt");
    let (code, err) = r.post("apply_patch", &add, "toolu_patch");
    assert_eq!(r.read(), STRAY);
    assert_eq!(r.certs(), []);
    assert!(code == 2 && err.contains(AGAIN), "{code} {err}");
}

/// A late patch whose change stands certifies the bytes it gives. Where the file holds others, the
/// agent is told the way a patch can give it a certificate: the file added whole with one patch,
/// which the push then lets through.
#[test]
fn a_late_patch_that_stands_can_be_certified_by_patches_alone() {
    let add = patch(&["*** Add File: a.txt", "+mine"]);
    let late = |left: &str| {
        let r = Run::new();
        r.pre("apply_patch", &add, "toolu_patch");
        r.age(MINUTES);
        assert_eq!(r.next().0, 0);
        r.put(left);
        let (code, err) = r.post("apply_patch", &add, "toolu_patch");
        assert_eq!(r.read(), left);
        (r, code, err)
    };
    let (r, code, err) = late("mine\n");
    assert_eq!((code, r.certs().len()), (0, 1), "{err}");
    assert_eq!(r.push(), None);
    let (r, code, err) = late("other\n");
    assert_eq!(r.certs(), []);
    assert!(code == 2 && err.contains("with one patch"), "{code} {err}");
    r.pre("apply_patch", &add, "toolu_whole");
    r.put("mine\n");
    let (code, err) = r.post("apply_patch", &add, "toolu_whole");
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.push(), None);
}
