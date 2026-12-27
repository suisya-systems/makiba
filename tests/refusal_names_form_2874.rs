//! Issue 2874 (takes in Issue 2841): where the tracked-files hook or the push refuses a git step or
//! a file write, the refusal names the form to use, and the worker's rules do not repeat what a
//! refusal says in time.
//!
//! Only words changed: each case also holds what the answer was before, its exit code, the files it
//! leaves and the count of stops. The push's way back is followed as the refusal words it, until
//! the push check passes, and every file then holds what it held before.
//!
//! The harness follows tests/worker_steps_2145.rs: the built hook is driven with the payloads
//! Claude Code sends, a Bash line runs by `bash -c` in the worktree, a file tool's call writes the
//! bytes its input determines, and the push check runs in this process.

use makiba::agents::{Role, rules_for};
use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::stops;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// A file each side changes on its own line, far enough apart for git to combine them.
const NOTES: &str = "one\nspacer a\nspacer b\nspacer c\nthree\n";
/// NOTES with the base's change of its last line.
const NOTES_MAIN: &str = "one\nspacer a\nspacer b\nspacer c\nthree on main\n";
/// NOTES with the worker's change of its first line and the base's of its last.
const NOTES_BOTH: &str = "one by the worker\nspacer a\nspacer b\nspacer c\nthree on main\n";
const BRANCH: &str = "makiba/t";
const PATCH: &str = ".makiba-keep/change.patch";
/// The line a project declares as its generator, where a test declares one.
const GEN: &str = "sh gen.sh made.txt";
/// The way to take the base in, as the hook and the push name it.
const MERGE: &str = "`git merge --no-edit origin/<base>` alone in";

/// What names the form of a formatter, a generator, a kept file and a transferred one.
const FORMS: [&str; 5] = [
    "a formatter runs only in its check form (`cargo fmt --all -- --check`, or the like), and \
     each change it shows is made with the Edit tool",
    "a code generator writes into $TMPDIR, and each file it makes is written in place with the \
     Write tool",
    "a file from .makiba-keep/ is written in place with the Write tool, not copied or moved",
    "a moved one is gone from both places",
    "a file handed over with transfer reaches a tracked path only with `place`",
];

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

/// What the hook said: its exit code and standard error.
type Out = (i32, String);

struct Run {
    root: PathBuf,
    hooks: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    generators: Option<String>,
    ids: AtomicU64,
    /// Removed when the run is dropped.
    _temp: tempfile::TempDir,
}

impl Run {
    /// A run with no call yet, over a main that has an origin and a side clone to move it.
    fn new() -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        for d in [&repo, &root.join("home"), &root.join("tmp")] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&repo, &["init", "-q", "-b", "main"]);
        for (p, c) in [
            ("a.txt", "alpha\n"),
            ("b.txt", "beta\n"),
            ("notes.txt", NOTES),
            ("conf.txt", "conf\n"),
            ("gen.sh", "printf 'generated\\n' > \"$1\"\n"),
        ] {
            std::fs::write(repo.join(p), c).unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git").to_string_lossy().into_owned();
        git(&root, &["init", "-q", "--bare", "-b", "main", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        git(&root, &["clone", "-q", &origin, "side"]);

        let tree = root.join("tree/t");
        let gitdir = run_repo::dir(&root.join("settings"), "t");
        let hooks = root.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, BRANCH, "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        for d in [&dir, &tree.join(".makiba-keep")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(gitdir.join("info/exclude"), "/.makiba-keep/\n").unwrap();
        Run {
            root,
            hooks,
            gitdir,
            tree,
            dir,
            generators: None,
            ids: AtomicU64::new(0),
            _temp: temp,
        }
    }

    /// Main moves at origin by a commit of `files`, and the project sees it.
    fn advance_main(&self, files: &[(&str, &str)]) {
        let side = self.root.join("side");
        for (p, c) in files {
            std::fs::write(side.join(p), c).unwrap();
        }
        git(&side, &["add", "-A"]);
        git(&side, &["commit", "-q", "-m", "main moves"]);
        git(&side, &["push", "-q", "origin", "HEAD:main"]);
        git(&self.root.join("repo"), &["fetch", "-q", "origin"]);
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str) -> Out {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.args(["hook", "tracked-files"])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("HOME", self.root.join("home"))
            .env_remove("MAKIBA_GENERATORS")
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME");
        if let Some(line) = &self.generators {
            c.env("MAKIBA_GENERATORS", json!([line]).to_string());
        }
        let mut child = c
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

    /// The pre-hook of a call: the call's id and the answer.
    fn pre(&self, tool: &str, input: &Value) -> (String, Out) {
        let id = format!("toolu_{}", self.ids.fetch_add(1, Ordering::SeqCst));
        let out = self.hook("PreToolUse", tool, input, &id);
        (id, out)
    }

    /// The Bash calls `lines` side by side: all start, each runs and must exit as it says, all end.
    /// The answer after the last, which judges them together.
    fn beside(&self, lines: &[(&str, i32)]) -> Out {
        let calls: Vec<(String, Value)> = lines
            .iter()
            .map(|(line, _)| {
                let input = json!({"command": line});
                let (id, (code, err)) = self.pre("Bash", &input);
                assert_eq!(code, 0, "the pre-hook of {line}: {err}");
                (id, input)
            })
            .collect();
        for (line, code) in lines {
            assert_eq!(self.sh(line), *code, "the exit of {line}");
        }
        let mut out = (0, String::new());
        for (id, input) in &calls {
            assert_eq!(out.0, 0, "before the last: {}", out.1);
            out = self.hook("PostToolUse", "Bash", input, id);
        }
        out
    }

    /// A line run as the worker's Bash runs it, with no editor git could open: its exit code.
    fn sh(&self, line: &str) -> i32 {
        Command::new("bash")
            .args(["-c", line])
            .current_dir(&self.tree)
            .env("TMPDIR", self.root.join("tmp"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_EDITOR", "false")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .code()
            .unwrap_or(-1)
    }

    /// A whole Bash call that exits `code`, and that the check must accept.
    fn passes_with(&self, line: &str, code: i32) {
        let (answer, err) = self.beside(&[(line, code)]);
        assert_eq!(answer, 0, "{line}: {err}");
    }

    fn passes(&self, line: &str) {
        self.passes_with(line, 0);
    }

    /// A whole call of a file tool that leaves `content` at `rel`, and must be accepted.
    fn file_tool(&self, tool: &str, input: &Value, rel: &str, content: &str) {
        let (id, (code, err)) = self.pre(tool, input);
        assert_eq!(code, 0, "the pre-hook of the {tool} of {rel}: {err}");
        std::fs::write(self.tree.join(rel), content).unwrap();
        let (code, err) = self.hook("PostToolUse", tool, input, &id);
        assert_eq!(code, 0, "the {tool} of {rel}: {err}");
    }

    fn write(&self, rel: &str, content: &str) {
        let input = json!({"file_path": self.tree.join(rel), "content": content});
        self.file_tool("Write", &input, rel, content);
    }

    /// A whole Edit call: the first `old` replaced by `new`.
    fn edit(&self, rel: &str, old: &str, new: &str) {
        let text = self.read(rel).unwrap();
        assert!(text.contains(old), "{rel} holds no {old:?}");
        let input = json!({"file_path": self.tree.join(rel), "old_string": old, "new_string": new});
        self.file_tool("Edit", &input, rel, &text.replacen(old, new, 1));
    }

    fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.tree.join(rel)).ok()
    }

    /// Every file git tracks, with its bytes.
    fn files(&self) -> BTreeMap<String, Option<String>> {
        let names = git(&self.tree, &["ls-files"]);
        names.lines().map(|p| (p.into(), self.read(p))).collect()
    }

    fn head(&self) -> String {
        git(&self.tree, &["rev-parse", "HEAD"])
    }

    /// The branch's head is at origin, as the run's repository sees it after a push.
    fn is_pushed(&self) {
        let r = format!("refs/remotes/origin/{BRANCH}");
        git(&self.tree, &["update-ref", &r, "HEAD"]);
    }

    fn push_check(&self) -> Option<String> {
        let base = git(&self.tree, &["rev-parse", "refs/remotes/origin/main"]);
        let ledger = Ledger::default();
        push_refusal(
            &self.hooks,
            &self.gitdir,
            "t",
            BRANCH,
            &base,
            &self.head(),
            &ledger,
        )
        .unwrap()
    }

    /// The call was refused after it ran, the run goes on: what the refusal says.
    fn undone(&self, (code, err): Out) -> String {
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("the change is undone"), "{err}");
        assert!(stops(&self.dir).is_empty(), "no stop: {err}");
        err
    }

    /// Follows the way back of the push's refusal `why` as it is worded: a soft reset to `back`,
    /// each named file written with Write, with those a merge of these commits combined and those
    /// the index shows where the refusal says so, one commit, and the base merged again where it
    /// says so, a conflict written whole. `combined` are the files a merge combined. The push check
    /// then passes, and every file holds what it held.
    fn way_back(&self, why: &str, back: &str, combined: &[&str]) {
        assert!(why.contains("`git reset --soft` to the "), "{why}");
        assert!(why.contains(&format!("({back})")), "{why}");
        assert!(why.contains("with the Write tool"), "{why}");
        let before = self.files();
        let mut rewrite: BTreeSet<String> = before
            .keys()
            .filter(|p| why.contains(&format!("{p} in commit ")))
            .cloned()
            .collect();
        assert!(!rewrite.is_empty(), "{why}");
        assert_eq!(
            why.contains("each file git combined in a merge among these commits"),
            !combined.is_empty(),
            "{why}"
        );
        rewrite.extend(combined.iter().map(|p| p.to_string()));

        self.passes(&format!("git reset -q --soft {back}"));
        if why.contains("`git diff --cached --name-only` after the reset lists every file") {
            let shown = git(&self.tree, &["diff", "--cached", "--name-only"]);
            rewrite.extend(shown.lines().map(str::to_string));
        }
        for rel in &rewrite {
            self.write(rel, before[rel].as_ref().unwrap());
        }
        self.passes("git add -u");
        self.passes("git commit -qm again");
        let again = why.contains("merge the base again after that commit");
        assert_eq!(again, !combined.is_empty(), "{why}");
        if again {
            // The rebuilt commit and the base changed conf.txt on one line: a conflict again.
            self.passes_with("git merge --no-edit origin/main", 1);
            assert!(self.read("conf.txt").unwrap().contains("<<<<<<<"));
            self.write("conf.txt", before["conf.txt"].as_ref().unwrap());
            self.passes("git add conf.txt");
            self.passes("git commit --no-edit");
        }
        assert_eq!(self.push_check(), None, "the way back leads to a push");
        assert_eq!(self.files(), before);
        assert!(stops(&self.dir).is_empty());
    }
}

/// The words `err` holds name every form of `FORMS`.
fn names_forms(err: &str) {
    for form in FORMS {
        assert!(err.contains(form), "{form:?} is not in: {err}");
    }
}

/// The push's refusal `why` names the form that is not refused.
fn names_next_time(why: &str) {
    assert!(why.contains(MERGE), "{why}");
    for form in [
        "not with a rebase or a cherry-pick, which the push refuses where it combined a file",
        "write a conflicted file whole with the Write tool, never with Edit",
    ] {
        assert!(why.contains(form), "{form:?} is not in: {why}");
    }
}

/// A step that may take the base in, joined with anything, is refused before it runs with the way
/// to take the base in; another step that checks files out is not sent to a merge.
#[test]
fn a_joined_step_is_told_how_the_base_is_taken_in() {
    let r = Run::new();
    r.edit("a.txt", "alpha", "alpha mine");
    r.passes("git commit -qam mine");
    r.advance_main(&[("b.txt", "beta on main\n")]);
    let (head, files) = (r.head(), r.files());
    for (line, taking_in) in [
        (
            "git fetch -q origin && git merge --no-edit origin/main",
            true,
        ),
        ("git pull --no-edit origin main 2>&1 | tail -3", true),
        ("git rebase origin/main | tail -3", true),
        ("cd . && git cherry-pick origin/main", true),
        ("git switch main | tail -3", false),
    ] {
        let (_, (code, err)) = r.pre("Bash", &json!({"command": line}));
        assert_eq!(code, 2, "{line}: {err}");
        assert!(
            err.contains("Run it in a Bash call of its own"),
            "{line}: {err}"
        );
        assert_eq!(err.contains(MERGE), taking_in, "{line}: {err}");
        assert_eq!(
            err.contains("the push refuses a file a rebase or a cherry-pick combined"),
            taking_in,
            "{line}: {err}"
        );
        assert_eq!((r.head(), r.files()), (head.clone(), files.clone()));
        assert!(stops(&r.dir).is_empty(), "{line}");
    }
}

/// A program that wrote a tracked file, or made a new one, is told the forms. A declared generator
/// is not: its own words say to run it again, and are what they were.
#[test]
fn a_programs_write_is_told_the_forms() {
    let r = Run::new();
    let err = r.undone(r.beside(&[("sh gen.sh a.txt", 0)]));
    names_forms(&err);
    assert_eq!(r.read("a.txt").as_deref(), Some("alpha\n"));

    let err = r.undone(r.beside(&[(GEN, 0)]));
    names_forms(&err);
    assert!(
        err.contains(
            "(a generator, a snapshot test) and it cannot write into $TMPDIR instead, report \
             blocked naming it, and do not work around the refusal"
        ),
        "{err}"
    );
    assert_eq!(r.read("made.txt"), None);

    // Beside a kept patch taken out.
    let mut r = Run::new();
    r.generators = Some(GEN.into());
    r.edit("a.txt", "alpha", "alpha mine");
    r.passes(&format!("git diff --binary > {PATCH}"));
    let err = r.undone(r.beside(&[(&format!("git apply -R {PATCH}"), 0), (GEN, 0)]));
    assert!(
        err.contains("run the generator again alone, after the git step has ended"),
        "{err}"
    );
    assert!(!err.contains("$TMPDIR") && !err.contains(FORMS[0]), "{err}");
    assert_eq!(r.read("made.txt"), None);

    // Beside a program that is not declared.
    let err = r.undone(r.beside(&[(GEN, 0), ("sh gen.sh other.txt", 0)]));
    assert!(
        err.contains(
            "(a generator, a snapshot test), report blocked naming it, and do not work around the \
             refusal"
        ),
        "{err}"
    );
    assert!(!err.contains("$TMPDIR") && !err.contains(FORMS[0]), "{err}");
    assert_eq!((r.read("made.txt"), r.read("other.txt")), (None, None));
}

/// A file copied or moved in from the kept folder is removed, and the refusal names Write. A moved
/// one is then gone from both places, which it says.
#[test]
fn a_file_from_the_kept_folder_is_told_the_forms() {
    let r = Run::new();
    for (line, kept) in [
        ("cp .makiba-keep/draft.txt draft.txt", Some("draft\n")),
        ("mv .makiba-keep/draft.txt draft.txt", None),
    ] {
        std::fs::write(r.tree.join(".makiba-keep/draft.txt"), "draft\n").unwrap();
        let err = r.undone(r.beside(&[(line, 0)]));
        names_forms(&err);
        assert_eq!(r.read("draft.txt"), None, "{line}");
        assert_eq!(
            r.read(".makiba-keep/draft.txt").as_deref(),
            kept,
            "{line}: as before, the check knows nothing of the kept folder"
        );
    }
}

/// A kept patch put back after the base changed one of its two files: that file is undone, and the
/// refusal says why its bytes cannot come back this way; the other file stays put back.
#[test]
fn a_kept_patch_over_a_moved_base_is_told_to_edit_again() {
    let r = Run::new();
    r.edit("notes.txt", "one\n", "one by the worker\n");
    r.edit("b.txt", "beta", "beta mine");
    r.passes(&format!("git diff --binary > {PATCH}"));
    r.passes(&format!("git apply -R {PATCH}"));
    r.advance_main(&[("notes.txt", NOTES_MAIN)]);
    r.passes("git fetch -q origin");
    r.passes("git merge --no-edit origin/main");
    let err = r.undone(r.beside(&[(&format!("git apply {PATCH}"), 0)]));
    assert!(
        err.contains(
            "a file the base changed since the patch was kept cannot get them back this way: edit \
             it again with the file tools"
        ),
        "{err}"
    );
    assert_eq!(r.read("notes.txt").as_deref(), Some(NOTES_MAIN));
    assert_eq!(r.read("b.txt").as_deref(), Some("beta mine\n"));
}

/// A program joined with `git add -A` stops the run as before; the agent is told the forms, and the
/// stop's record, which the person's entry is made from, holds none of them.
#[test]
fn a_stop_tells_the_agent_the_forms() {
    let r = Run::new();
    let (code, err) = r.beside(&[("sh gen.sh a.txt && git add -A", 0)]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("the run is stopped"), "{err}");
    assert_eq!(r.read("a.txt").as_deref(), Some("alpha\n"));
    let stopped = stops(&r.dir);
    assert_eq!(stopped.len(), 1, "{err}");
    let (_, told) = err.split_once("Once the run goes on: ").expect(&err);
    names_forms(told);
    assert!(
        err.contains("stage or commit nothing in the call that runs such a program"),
        "{err}"
    );
    let record = format!("{:?}", stopped[0]);
    for word in ["Once the run goes on", "TMPDIR", "check form"] {
        assert!(!record.contains(word), "{word}: {record}");
    }
}

/// A file a rebase, or a cherry-pick of the worker's own commit, combined is refused at the push
/// with the form for the next time, and the way back leads to a push.
#[test]
fn the_push_after_a_combining_rebase_or_cherry_pick_names_the_form() {
    for pick in [false, true] {
        let r = Run::new();
        r.edit("notes.txt", "one\n", "one by the worker\n");
        r.passes("git commit -qam mine");
        let mine = r.head();
        r.advance_main(&[("notes.txt", NOTES_MAIN)]);
        r.passes("git fetch -q origin");
        if pick {
            r.passes("git reset -q --keep origin/main");
            r.passes(&format!("git cherry-pick {mine}"));
        } else {
            r.passes("git rebase origin/main");
        }
        assert_eq!(r.read("notes.txt").as_deref(), Some(NOTES_BOTH));
        let why = r.push_check().expect("a combined file is refused");
        assert!(why.contains("notes.txt in commit"), "{why}");
        names_next_time(&why);
        let base = git(&r.tree, &["rev-parse", "origin/main"]);
        r.way_back(&why, &base, &[]);
    }
}

/// A merge on a pushed branch that combined one file and whose conflict in another was resolved
/// with Edit: the way back writes both, and takes the base in again, so that it stays a parent.
#[test]
fn the_push_after_an_edited_conflict_names_the_form() {
    let r = Run::new();
    r.edit("conf.txt", "conf", "conf mine");
    r.edit("notes.txt", "one\n", "one by the worker\n");
    r.passes("git commit -qam mine");
    assert_eq!(r.push_check(), None);
    r.is_pushed();
    r.advance_main(&[("conf.txt", "conf main\n"), ("notes.txt", NOTES_MAIN)]);
    r.passes("git fetch -q origin");
    r.passes_with("git merge --no-edit origin/main", 1);
    let marked = r.read("conf.txt").unwrap();
    r.edit("conf.txt", &marked, "conf both\n");
    r.passes("git add conf.txt");
    r.passes("git commit --no-edit");
    let why = r.push_check().expect("an Edit of the marks is refused");
    assert!(why.contains("conf.txt in commit"), "{why}");
    assert!(!why.contains("notes.txt"), "{why}");
    names_next_time(&why);
    r.way_back(&why, &format!("origin/{BRANCH}"), &["notes.txt"]);
    assert_eq!(r.read("notes.txt").as_deref(), Some(NOTES_BOTH));
    git(
        &r.tree,
        &["merge-base", "--is-ancestor", "origin/main", "HEAD"],
    );
}

/// The refusal names 20 files at most; where there are more, it says how to list every one.
#[test]
fn the_push_with_more_files_than_it_names_says_how_to_list_them() {
    let r = Run::new();
    // Made before the first hooked call, on a branch of its own, as a hidden write would be.
    git(&r.tree, &["switch", "-q", "-c", "hidden"]);
    for n in 0..21 {
        std::fs::write(r.tree.join(format!("f{n:02}.txt")), format!("file {n}\n")).unwrap();
    }
    git(&r.tree, &["add", "-A"]);
    git(&r.tree, &["commit", "-q", "-m", "hidden"]);
    git(&r.tree, &["switch", "-q", BRANCH]);
    r.passes("git reset -q --keep hidden");
    let why = r.push_check().expect("hidden files are refused");
    assert!(why.contains("f19.txt in commit"), "{why}");
    assert!(!why.contains("f20.txt"), "{why}");
    assert!(why.contains(" and 1 more"), "{why}");
    assert!(
        why.contains("`git diff --cached --name-only` after the reset lists every file to look at"),
        "{why}"
    );
    names_next_time(&why);
    let base = git(&r.tree, &["rev-parse", "origin/main"]);
    r.way_back(&why, &base, &[]);
    assert_eq!(r.read("f20.txt").as_deref(), Some("file 20\n"));
}

/// The rules say of a new file and of a copy what no refusal says before the text is lost (Issue
/// 2841), keep what no refusal says in time, and do not repeat what one does.
#[test]
fn the_rules_do_not_repeat_what_a_refusal_says_in_time() {
    for macos in [false, true] {
        let rules = rules_for(Role::Worker, macos).unwrap();
        for said in [
            "This holds for every tracked file, and for a new file that is to be committed: no \
             `sed`, redirect, heredoc or other script run through Bash edits one, and no `cp` or \
             `mv` brings one in from `.makiba-keep/` or `$TMPDIR`; write it with the Write tool (a \
             transferred file: the next item).",
            "and then you fetch and merge.",
            "`git apply -R .makiba-keep/change.patch` with nothing else in the call",
            "take the base in by that merge, not by a rebase: the push refuses a file a rebase or \
             cherry-pick combined",
        ] {
            assert!(rules.contains(said), "the rules do not say: {said}");
        }
        for gone in [
            "fetch and rebase",
            "Run each git step that checks files out of commits",
            "refuses such a step joined with anything else",
            "git's own merge of its two parents",
            "an Edit made from git's conflict marks",
            "put each file it makes in place with the Write tool",
            "make each change it shows with the Edit tool",
            "Never copy it there with Bash",
            "`git init` and `git clone` under `$TMPDIR` work",
            "do not look for another way",
        ] {
            assert!(!rules.contains(gone), "the rules still say: {gone}");
        }
    }
}
