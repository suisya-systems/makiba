//! Issue 2878 (line S-27), beside tests/patch_reversal_overlap_2878.rs: what the check after a call
//! works out for a kept patch's reversal is taken only for the one line it knows
//! (`git apply -R <patch>`, in the foreground, from the worktree's root); a file a refused reversal
//! made is never a declared generator's; and a path with a merge conflict in the index is held as
//! any other.
//!
//! The harness is a cut of that file's: the built hook driven around Bash lines.

use makiba::daemon::run_repo;
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

#[path = "common/look_again.rs"]
mod look_again;

/// Ten lines, so that a change of the first and one of the last are hunks of their own.
const LINES: &str = "one\n2\n3\n4\n5\n6\n7\n8\n9\nten\n";
const BACK: &str = "git apply -R .makiba-keep/change.patch";
/// The project's declared generator.
const GEN: &str = "sh gen.sh";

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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Run {
    root: tempfile::TempDir,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    ids: AtomicU64,
}

impl Run {
    /// A run with no call yet, over a commit that holds `a.txt`, `LINES`.
    fn new() -> Run {
        let root = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(root.path()).unwrap();
        let repo = top.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), LINES).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let tree = top.join("tree/t");
        let gitdir = run_repo::dir(&top.join("settings"), "t");
        let hooks = top.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        for d in [&dir, &top.join("home"), &tree.join(".makiba-keep")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
        Run {
            root,
            gitdir,
            tree,
            dir,
            ids: AtomicU64::new(0),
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
            .env("MAKIBA_GENERATORS", json!([GEN]).to_string())
            .env("HOME", self.root.path().join("home"))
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

    /// The pre-hook of a call, which must pass; the call's id.
    fn starts(&self, tool: &str, input: &Value) -> String {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let (code, err) = self.hook("PreToolUse", tool, input, &id);
        assert_eq!(code, 0, "the pre-hook of {input}: {err:.400}");
        id
    }

    /// A whole Write call, which must pass.
    fn write(&self, rel: &str, content: &str) {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        let id = self.starts("Write", &input);
        std::fs::write(self.tree.join(rel), content).unwrap();
        let (code, err) = self.hook("PostToolUse", "Write", &input, &id);
        assert_eq!(code, 0, "the Write of {rel}: {err:.400}");
    }

    /// The Bash calls `inputs` side by side: all start, `ran` does what they did, all end in order.
    /// The answer after the last, which judges them together.
    fn beside(&self, inputs: &[Value], ran: impl FnOnce()) -> (i32, String) {
        let ids: Vec<String> = inputs.iter().map(|i| self.starts("Bash", i)).collect();
        ran();
        let mut out = (0, String::new());
        for (input, id) in inputs.iter().zip(&ids) {
            assert_eq!(out.0, 0, "before the last: {}", out.1);
            out = self.hook("PostToolUse", "Bash", input, id);
        }
        out
    }

    /// `git diff` of the worktree kept as the patch, as makibad's `keep` writes it.
    fn keep(&self) {
        let patch = git(&self.tree, &["diff", "--binary"]);
        self.put(".makiba-keep/change.patch", &patch);
    }

    /// `content` at `rel`, outside any call the hook sees.
    fn put(&self, rel: &str, content: &str) {
        std::fs::write(self.tree.join(rel), content).unwrap();
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.tree.join(rel)).ok()
    }

    /// The check refused the call over `rel`, left `content` there, and the run goes on.
    fn undone(&self, (code, err): (i32, String), rel: &str, content: Option<&str>, what: &str) {
        assert_eq!(code, 2, "{what}: the write is refused: {err:.400}");
        assert!(err.contains(rel), "{what}: {err}");
        assert_eq!(self.read(rel).as_deref(), content, "{what}");
        assert!(stops(&self.dir).is_empty(), "{what}: no stop");
    }

    /// `a.txt` with both ends changed by a file tool, the kept patch holding the first change.
    fn with_other_changes(&self) -> String {
        self.write("a.txt", &first(LINES));
        self.keep();
        let both = last(&first(LINES));
        self.write("a.txt", &both);
        both
    }

    /// A merge conflict over `a.txt` in the index; the file stays as it is.
    fn conflict(&self) {
        let blob = git(&self.tree, &["rev-parse", "HEAD:a.txt"]);
        let blob = blob.trim();
        let stages: String = (1..4)
            .map(|s| format!("100644 {blob} {s}\ta.txt\n"))
            .collect();
        self.put(".makiba-keep/stages", &stages);
        git(&self.tree, &["rm", "-q", "--cached", "a.txt"]);
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.tree)
            .args(["update-index", "--index-info"])
            .stdin(std::fs::File::open(self.tree.join(".makiba-keep/stages")).unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!git(&self.tree, &["ls-files", "-u"]).is_empty());
    }
}

fn first(text: &str) -> String {
    text.replacen("one", "ONE", 1)
}

fn last(text: &str) -> String {
    text.replacen("ten", "TEN", 1)
}

fn bash(command: &str) -> Value {
    json!({"command": command})
}

/// The reversal failed and the other call wrote what it would have left. A line that hides the
/// failure, or does not wait for the end, vouches for nothing.
#[test]
fn a_line_that_is_not_the_plain_reversal_vouches_for_nothing() {
    let mut forms: Vec<Value> = [
        format!("! {BACK}"),
        format!("{BACK} &"),
        format!("({BACK})"),
        format!("{BACK} 2>/dev/null"),
        format!("git merge --abort; {BACK}"),
    ]
    .iter()
    .map(|line| bash(line))
    .collect();
    forms.push(json!({"command": BACK, "run_in_background": true}));
    let mut taken = Vec::new();
    for form in forms {
        let r = Run::new();
        let both = r.with_other_changes();
        let out = r.beside(&[form.clone(), bash("sh other.sh")], || {
            r.put("a.txt", &last(LINES))
        });
        if out.0 == 0 {
            taken.push(form);
        } else {
            r.undone(out, "a.txt", Some(&both), &form.to_string());
        }
    }
    assert!(taken.is_empty(), "taken for the reversal: {taken:#?}");
}

/// Two reversals beside a declared generator, one of which makes a file no one knows: refused as
/// the reversal's, it is not taken for the generator's either.
#[test]
fn a_file_a_refused_reversal_made_is_not_the_generators() {
    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    r.put(
        ".makiba-keep/made.patch",
        "diff --git a/n.txt b/n.txt\ndeleted file mode 100644\n--- a/n.txt\n+++ /dev/null\n\
         @@ -1 +0,0 @@\n-other\n",
    );
    let made = "git apply -R .makiba-keep/made.patch";
    let out = r.beside(&[bash(BACK), bash(made), bash(GEN)], || {
        git(&r.tree, &["apply", "-R", ".makiba-keep/change.patch"]);
        git(&r.tree, &["apply", "-R", ".makiba-keep/made.patch"]);
        assert_eq!(r.read("n.txt").as_deref(), Some("other\n"));
    });
    r.undone(out, "n.txt", None, "made by a reversal");
}

/// The same with a reversal the check cannot follow: one whose patch names the file in a form of its
/// own, and one that still runs past its stale mark.
#[test]
fn a_file_made_beside_a_reversal_not_followed_is_not_the_generators() {
    let body = "@@ -1 +0,0 @@\n-other\n";
    let odd = format!("--- old/n.txt\n+++ /dev/null\n{body}");
    let plain = format!(
        "diff --git a/n.txt b/n.txt\ndeleted file mode 100644\n--- a/n.txt\n+++ /dev/null\n{body}"
    );
    for (what, patch, stale) in [("stale", plain, true), ("odd header", odd, false)] {
        let r = Run::new();
        r.put(".makiba-keep/change.patch", &patch);
        let id = r.starts("Bash", &bash(BACK));
        if stale {
            let rec = r.dir.join("inflight").join(format!("{id}.json"));
            let mut v: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - 120_000);
            std::fs::write(&rec, v.to_string()).unwrap();
        }
        let out = r.beside(&[bash(GEN)], || {
            git(&r.tree, &["apply", "-R", ".makiba-keep/change.patch"]);
            assert_eq!(r.read("n.txt").as_deref(), Some("other\n"), "{what}");
            if !stale {
                let (code, err) = r.hook("PostToolUse", "Bash", &bash(BACK), &id);
                assert_eq!(code, 0, "{what}: {err}");
            }
        });
        r.undone(out, "n.txt", None, what);
    }
}

/// A declared generator's own new file stays when the generator runs alone, or beside a git step
/// that applies no kept patch. Beside a reversal it is removed, and the refusal says why and what to
/// do; run again alone, the generator is taken at its word.
#[test]
fn a_generators_file_stays_unless_a_kept_patch_is_applied_beside_it() {
    look_again::once_more(stays_unless_beside_a_patch);
}

fn stays_unless_beside_a_patch() {
    let made = |r: &Run| r.put("gen.txt", "made\n");
    let taken = |r: &Run, out: (i32, String), what: &str| {
        look_again::answered(out.0, &out.1);
        assert_eq!(out.0, 0, "{what}: {}", out.1);
        assert_eq!(r.read("gen.txt").as_deref(), Some("made\n"), "{what}");
        let certified = std::fs::read_to_string(r.dir.join("certified")).unwrap_or_default();
        r.put(".makiba-keep/made", "made\n");
        let id = git(&r.tree, &["hash-object", ".makiba-keep/made"]);
        assert!(certified.contains(id.trim()), "{what}: for the push");
    };

    let r = Run::new();
    let out = r.beside(&[bash(GEN)], || made(&r));
    taken(&r, out, "alone");

    let r = Run::new();
    let out = r.beside(&[bash("git merge --abort"), bash(GEN)], || made(&r));
    taken(&r, out, "beside another git step");

    let r = Run::new();
    r.write("a.txt", &first(LINES));
    r.keep();
    let out = r.beside(&[bash(BACK), bash(GEN)], || {
        git(&r.tree, &["apply", "-R", ".makiba-keep/change.patch"]);
        made(&r);
    });
    let again = "run the generator again alone, after the git step has ended";
    assert!(out.1.contains(again), "{}", out.1);
    assert!(!out.1.contains("report blocked"), "{}", out.1);
    r.undone(out, "gen.txt", None, "beside a reversal");
    assert_eq!(r.read("a.txt").unwrap(), LINES, "the reversal stays");
    let out = r.beside(&[bash(GEN)], || made(&r));
    taken(&r, out, "again, alone");
}

/// Nor does another git step, one that applies no patch, bring a conflict's exception back.
#[test]
fn a_git_step_beside_the_reversal_vouches_for_no_path_with_a_conflict() {
    let r = Run::new();
    let both = r.with_other_changes();
    r.conflict();
    let calls = [bash(BACK), bash("git merge --abort"), bash("sh other.sh")];
    let out = r.beside(&calls, || {
        git(&r.tree, &["apply", "-R", ".makiba-keep/change.patch"]);
        r.put("a.txt", "other\n");
    });
    r.undone(out, "a.txt", Some(&both), "a failed merge step");
}

/// A conflict over the path in the index lets no other call's write stay beside a reversal, and the
/// reversal alone is taken there as elsewhere.
#[test]
fn a_write_beside_the_reversal_on_a_path_with_a_conflict_is_put_back() {
    for alone in [true, false] {
        let r = Run::new();
        let both = r.with_other_changes();
        r.conflict();
        let back = || {
            git(&r.tree, &["apply", "-R", ".makiba-keep/change.patch"]);
        };
        if alone {
            let (code, err) = r.beside(&[bash(BACK)], back);
            assert_eq!(code, 0, "{err}");
            assert_eq!(r.read("a.txt"), Some(last(LINES)));
        } else {
            let out = r.beside(&[bash(BACK), bash("sh other.sh")], || {
                back();
                r.put("a.txt", "other\n");
            });
            r.undone(out, "a.txt", Some(&both), "a conflict");
        }
    }
}
