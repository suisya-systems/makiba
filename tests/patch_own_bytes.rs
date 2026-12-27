//! What the check records of a patch of Codex's `apply_patch`: a certificate for the bytes the patch
//! gives, worked out from what its pre-hook read, whatever else is running, and for no others.
//! Where the file holds others, the agent is told a way that needs no tool but `apply_patch` and git.
//!
//! What a patch gives is what codex-cli 0.179.0 was measured to leave.
//!
//! The harness is a small copy of tests/file_tool_own_bytes.rs's: the built hook is driven with the
//! payloads Codex sends, this test writes the bytes a patch leaves, and the push check runs in this
//! process.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::{blob_id, certified};
use serde_json::{Value, json};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PATCH: &str = "apply_patch";
const START: &str = "one\ntwo\nthree\n";
const ASKED: &str = "one\nTWO\nthree\n";
/// Bytes that no patch here gives.
const OTHER: &str = "one\nother\nthree\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(["-c", "core.autocrlf=false"])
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

/// The input of a patch of the lines `body`.
fn patch(body: &[&str]) -> Value {
    json!({"command": format!("*** Begin Patch\n{}\n*** End Patch", body.join("\n"))})
}

/// The input of an Update of a.txt by the lines `body`.
fn update(body: &[&str]) -> Value {
    patch(&[&["*** Update File: a.txt"], body].concat())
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

impl Run {
    /// A run whose base holds `start` at a.txt.
    fn new(start: impl AsRef<[u8]>) -> Run {
        Run::of(&[("a.txt".to_string(), start.as_ref())])
    }

    /// A run whose base holds `files`.
    fn of(files: &[(String, &[u8])]) -> Run {
        Run::with(files, false)
    }

    /// A run whose base holds `files`, executable with `exec`.
    fn with(files: &[(String, &[u8])], exec: bool) -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for (rel, start) in files {
            std::fs::write(repo.join(rel), start).unwrap();
            if exec {
                // not an executable: a tracked file's mode, and nothing runs it
                let mode = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(repo.join(rel), mode).unwrap();
            }
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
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
            hooks,
            gitdir,
            tree,
            dir,
            home,
            base,
            _root: temp,
        }
    }

    fn hook(&self, event: &str, tool: &str, input: &Value, id: &str, more: Value) -> (i32, String) {
        let mut payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        for (k, v) in more.as_object().unwrap() {
            payload[k] = v.clone();
        }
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
        let (code, err) = self.hook("PreToolUse", tool, input, id, json!({}));
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook("PostToolUse", tool, input, id, json!({}))
    }

    fn put(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        std::fs::write(self.tree.join(rel), bytes).unwrap();
    }

    /// A whole patch, at whose post-hook a.txt holds `left`.
    fn patched(&self, input: &Value, id: &str, left: impl AsRef<[u8]>) -> (i32, String) {
        self.pre(PATCH, input, id);
        self.put("a.txt", left);
        self.post(PATCH, input, id)
    }

    /// Makes every call in flight `ms` older.
    fn age(&self, ms: u64) {
        for f in std::fs::read_dir(self.dir.join("inflight")).unwrap() {
            let f = f.unwrap().path();
            let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - ms);
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }

    /// `git <args>`, alone in a Bash call.
    fn git(&self, args: &[&str], id: &str) {
        let input = json!({"command": format!("git {}", args.join(" "))});
        self.pre("Bash", &input, id);
        git(&self.tree, args);
        let (code, err) = self.post("Bash", &input, id);
        assert_eq!(code, 0, "post of {id}: {err}");
    }

    /// Whether a certificate is for `bytes`.
    fn holds(&self, bytes: impl AsRef<[u8]>) -> bool {
        let id = blob_id(bytes.as_ref());
        certified(&self.dir).iter().any(|c| c.raw == id)
    }

    /// Why the push of a commit of `rel` as it is now is refused, if it is.
    fn push(&self, rel: &str) -> Option<String> {
        self.git(&["add", rel], "toolu_add");
        self.git(&["commit", "-q", "-m", "work"], "toolu_commit");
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

/// A file that holds other bytes than the patch gives has no certificate, the agent is told the way
/// out, and the push refuses a commit of it.
#[test]
fn other_bytes_than_the_patch_gives_have_no_certificate() {
    for (case, input, rel) in [
        ("update", update(&["@@", "-two", "+TWO"]), "a.txt"),
        ("add", patch(&["*** Add File: n.txt", "+new"]), "n.txt"),
        (
            "move",
            patch(&[
                "*** Update File: a.txt",
                "*** Move to: n.txt",
                "@@",
                "-two",
                "+TWO",
            ]),
            "n.txt",
        ),
    ] {
        let r = Run::new(START);
        r.pre(PATCH, &input, "toolu_patch");
        if case == "move" {
            std::fs::remove_file(r.tree.join("a.txt")).unwrap();
        }
        r.put(rel, OTHER);
        let (code, err) = r.post(PATCH, &input, "toolu_patch");
        assert_eq!(code, 2, "{case}: {err}");
        assert!(err.contains(rel), "{case}: {err}");
        assert!(err.contains("Delete File"), "{case}: {err}");
        for words in ["Add File", "executable or a link", "64 KiB"] {
            assert!(err.contains(words), "{case}: {err}");
        }
        assert!(err.contains("git diff HEAD -- "), "{case}: {err}");
        assert!(err.contains("report blocked"), "{case}: {err}");
        assert!(!err.contains("write the whole file"), "{case}: {err}");
        assert!(!r.holds(OTHER), "{case}");
        let why = r.push(rel).expect(case);
        assert!(why.contains(rel), "{case}: {why}");
    }
}

/// Neither has one whose change stands elsewhere than the patch puts it, nor one with another line
/// end: there is one result.
#[test]
fn a_change_at_another_place_has_no_certificate() {
    for left in ["x\na\nX\n", "X\r\na\nx\n", "X\na\nx"] {
        let r = Run::new("x\na\nx\n");
        let (code, err) = r.patched(&update(&["@@", "-x", "+X"]), "toolu_patch", left);
        assert_eq!(code, 2, "{left:?}: {err}");
        assert!(!r.holds(left), "{left:?}");
    }
}

/// The first way out: the file added whole over the one that is there, also beside a Bash call that
/// is still running.
#[test]
fn the_file_added_whole_pushes() {
    for beside in [false, true] {
        let r = Run::new(START);
        let (code, err) = r.patched(&update(&["@@", "-two", "+TWO"]), "toolu_patch", OTHER);
        assert_eq!(code, 2, "{err}");
        let look = json!({"command": "true"});
        if beside {
            r.pre("Bash", &look, "toolu_look");
        }
        let whole = patch(&["*** Add File: a.txt", "+one", "+TWO", "+three"]);
        let (code, err) = r.patched(&whole, "toolu_whole", ASKED);
        assert_eq!(code, 0, "{err}");
        if beside {
            let (code, err) = r.post("Bash", &look, "toolu_look");
            assert_eq!(code, 0, "{err}");
        }
        assert!(!r.holds(OTHER));
        assert_eq!(r.push("a.txt"), None);
    }
}

/// Where the file is already as it is meant to be, it is removed first; an Add that leaves it as it
/// was does not count.
#[test]
fn a_file_that_is_as_meant_is_removed_and_added_whole() {
    for removed in [true, false] {
        let r = Run::new(START);
        let (code, err) = r.patched(&update(&["@@", "-two", "+TWO"]), "toolu_patch", OTHER);
        assert_eq!(code, 2, "{err}");
        if removed {
            let remove = patch(&["*** Delete File: a.txt"]);
            r.pre(PATCH, &remove, "toolu_remove");
            std::fs::remove_file(r.tree.join("a.txt")).unwrap();
            let (code, err) = r.post(PATCH, &remove, "toolu_remove");
            assert_eq!(code, 0, "{err}");
        }
        let whole = patch(&["*** Add File: a.txt", "+one", "+other", "+three"]);
        let (code, err) = r.patched(&whole, "toolu_whole", OTHER);
        assert_eq!(code, 0, "{err}");
        assert_eq!(r.push("a.txt").is_none(), removed);
    }
}

/// The second, for a file whose line ends or mode an Add does not give: patched back to what git
/// holds, then changed again. Changed from the other bytes instead, it does not push.
#[test]
fn the_file_patched_back_to_what_git_holds_and_changed_again_pushes() {
    let (start, other) = ("one\r\ntwo\r\n", "one\r\nother\r\n");
    let left = "one\r\nTWO\r\n";
    let input = update(&["@@", "-two", "+TWO"]);
    for back in [true, false] {
        let r = Run::with(&[("a.txt".to_string(), start.as_bytes())], true);
        let (code, err) = r.patched(&input, "toolu_patch", other);
        assert_eq!(code, 2, "{err}");
        if back {
            let undo = update(&["@@", "-other", "+two"]);
            let (code, err) = r.patched(&undo, "toolu_undo", start);
            assert_eq!(code, 0, "{err}");
            let (code, err) = r.patched(&input, "toolu_again", left);
            assert_eq!(code, 0, "{err}");
        } else {
            let over = update(&["@@", "-other", "+TWO"]);
            let (code, err) = r.patched(&over, "toolu_over", left);
            assert_eq!(code, 0, "{err}");
        }
        assert_eq!(r.push("a.txt").is_none(), back);
        assert!(git(&r.tree, &["ls-tree", "HEAD", "a.txt"]).starts_with("100755 "));
    }
}

/// What Codex leaves of a patch it applies is certified, in every form of it.
#[test]
fn what_a_patch_gives_is_certified() {
    let cases: &[(&str, &str, &[&str], &str)] = &[
        ("replace", START, &["@@", "-two", "+TWO"], ASKED),
        ("no @@", START, &[" one", "-two", "+TWO"], ASKED),
        (
            "only added",
            START,
            &["@@ one", "+x"],
            "one\ntwo\nthree\nx\n",
        ),
        (
            "a line removed",
            START,
            &["@@", " two", "-three"],
            "one\ntwo\n",
        ),
        (
            "two hunks",
            START,
            &["@@", "-one", "+1", "+1b", "@@", "-three", "+3"],
            "1\n1b\ntwo\n3\n",
        ),
        (
            "added among changed",
            "a\nb\nc\n",
            &["@@", "-a", "+A", "-b", " c", "+d"],
            "A\nc\nd\n",
        ),
        (
            "under a context",
            "x\na\nx\n",
            &["@@ a", "-x", "+X"],
            "x\na\nX\n",
        ),
        (
            "at the end",
            "x\na\nx\n",
            &["@@", "-x", "+X", "*** End of File"],
            "x\na\nX\n",
        ),
        ("no last end", "one\ntwo", &["@@", "-one", "+1"], "1\ntwo\n"),
        (
            "blank last lines",
            "a\n\n\n",
            &["@@", "-a", "+A"],
            "A\n\n\n",
        ),
        (
            "a blank line not there",
            "one\ntwo\n",
            &["@@", "-two", "+TWO", " "],
            "one\nTWO\n",
        ),
        (
            "white space at an end",
            "one  \ntwo\t\n",
            &["@@", " one", "-two", "+TWO"],
            "one  \nTWO\n",
        ),
        (
            "another indent",
            "\tone\n    two\n",
            &["@@", "   one", "-\ttwo", "+TWO"],
            "\tone\nTWO\n",
        ),
        (
            "the exact line first",
            "two \nb\ntwo\n",
            &["@@", "-two", "+TWO"],
            "two \nb\nTWO\n",
        ),
        (
            "plain marks",
            "\u{201c}a\u{201d} \u{2013} b\nc\n",
            &["@@", " \"a\" - b", "-c", "+C"],
            "\u{201c}a\u{201d} \u{2013} b\nC\n",
        ),
        (
            "CR LF",
            "a\r\nb\r\n",
            &["@@", " a", "-b", "+B"],
            "a\r\nB\r\n",
        ),
        (
            "CR LF in the patch",
            "a\nb\n",
            &["@@", " a\r", "-b\r", "+B\r"],
            "a\nB\n",
        ),
        (
            "mixed ends",
            "a\r\nb\nc\n",
            &["@@", "-b", "+B"],
            "a\r\nB\r\nc\n",
        ),
        ("CR", "a\rb\nc\n", &["@@", "-c", "+C"], "a\rb\nC\r"),
        (
            "a mark",
            "\u{feff}a\nb\n",
            &["@@", "-b", "+B"],
            "\u{feff}a\nB\n",
        ),
    ];
    let rel = |n: usize| format!("f{n}.txt");
    let starts = cases.iter().map(|(_, start, _, _)| start.as_bytes());
    let files: Vec<(String, &[u8])> = starts.enumerate().map(|(n, s)| (rel(n), s)).collect();
    let r = Run::of(&files);
    for (n, (case, _, body, left)) in cases.iter().enumerate() {
        let header = format!("*** Update File: {}", rel(n));
        let input = patch(&[&[header.as_str()], *body].concat());
        r.pre(PATCH, &input, "toolu_patch");
        r.put(&rel(n), left);
        let (code, err) = r.post(PATCH, &input, "toolu_patch");
        assert_eq!(code, 0, "{case}: {err}");
        assert!(r.holds(left), "{case}");
    }
    assert_eq!(r.push("."), None);
}

/// So are the files of a patch that adds, moves and changes several.
#[test]
fn each_file_of_a_patch_is_certified() {
    let r = Run::new(START);
    let input = patch(&[
        "*** Add File: n.txt",
        "+new",
        "+",
        "*** Update File: a.txt",
        "*** Move to: b.txt",
        "@@",
        "-two",
        "+TWO",
    ]);
    r.pre(PATCH, &input, "toolu_patch");
    std::fs::remove_file(r.tree.join("a.txt")).unwrap();
    r.put("b.txt", ASKED);
    r.put("n.txt", "new\n\n");
    let (code, err) = r.post(PATCH, &input, "toolu_patch");
    assert_eq!(code, 0, "{err}");
    assert!(r.holds(ASKED) && r.holds("new\n\n"));
    assert_eq!(r.push("."), None);
}

/// A patch's own bytes count beside a command that goes on in the background, and when its hooks
/// ran late; other bytes do in neither case.
#[test]
fn a_patch_counts_beside_a_running_command_and_when_late() {
    for late in [false, true] {
        for (left, counts) in [(ASKED, true), (OTHER, false)] {
            let case = format!("late {late}, {left:?}");
            let r = Run::new(START);
            let input = update(&["@@", "-two", "+TWO"]);
            if !late {
                let serve = json!({"command": "./serve", "run_in_background": true});
                r.pre("Bash", &serve, "toolu_serve");
                let more = json!({"tool_response": {"backgroundTaskId": "b1"}});
                let (code, err) = r.hook("PostToolUse", "Bash", &serve, "toolu_serve", more);
                assert_eq!(code, 0, "{case}: {err}");
            }
            r.pre(PATCH, &input, "toolu_patch");
            if late {
                r.age(120_000);
                let look = json!({"command": "true"});
                r.pre("Bash", &look, "toolu_look");
                let (code, err) = r.post("Bash", &look, "toolu_look");
                assert_eq!(code, 0, "{case}: {err}");
            }
            r.put("a.txt", left);
            let (code, err) = r.post(PATCH, &input, "toolu_patch");
            assert_eq!(code, if counts { 0 } else { 2 }, "{case}: {err}");
            assert_eq!(r.holds(left), counts, "{case}");
        }
    }
}

/// Beside a call of another tool on the file whose end was not seen, the same holds, and the agent
/// is told.
#[test]
fn a_patch_beside_an_open_call_on_its_file_is_told_of_other_bytes() {
    for (left, counts) in [(ASKED, true), (OTHER, false)] {
        let r = Run::new(START);
        let edit =
            json!({"file_path": r.tree.join("a.txt"), "old_string": "one", "new_string": "1"});
        r.pre("Edit", &edit, "toolu_edit");
        r.age(120_000);
        let input = update(&["@@", "-two", "+TWO"]);
        let (code, err) = r.patched(&input, "toolu_patch", left);
        assert_eq!(code, if counts { 0 } else { 2 }, "{left:?}: {err}");
        assert_eq!(r.holds(left), counts, "{left:?}");
    }
}

/// A patch that gave its file up to a later one vouches for nothing there, however old it is, and
/// also when an earlier call of its id was refused.
#[test]
fn a_patch_that_gave_its_file_up_vouches_for_nothing() {
    for (age, marked) in [(120_000, false), (172_800_000, false), (120_000, true)] {
        let r = Run::new(START);
        if marked {
            std::fs::write(r.dir.join("refused/toolu_first"), "").unwrap();
        }
        let first = update(&["@@", "-two", "+TWO"]);
        r.pre(PATCH, &first, "toolu_first");
        r.age(age);
        let look = json!({"command": "true"});
        r.pre("Bash", &look, "toolu_look");
        assert_eq!(r.post("Bash", &look, "toolu_look").0, 0);
        let second = update(&["@@", "-one", "+1"]);
        let (code, err) = r.patched(&second, "toolu_second", "1\ntwo\nthree\n");
        assert_eq!(code, 0, "{age}: {err}");
        r.put("a.txt", ASKED);
        r.post(PATCH, &first, "toolu_first");
        assert!(!r.holds(ASKED), "{age} {marked}");
    }
}

/// A file changed with no hook seen is put back at the next call, and is not certified.
#[test]
fn a_change_no_hook_saw_is_put_back() {
    let r = Run::new(START);
    let look = json!({"command": "true"});
    r.pre("Bash", &look, "toolu_first");
    assert_eq!(r.post("Bash", &look, "toolu_first").0, 0);
    r.put("a.txt", OTHER);
    let (code, err) = r.hook("PreToolUse", "Bash", &look, "toolu_look", json!({}));
    assert!(code == 2 && err.contains("a.txt"), "{code} {err}");
    assert_eq!(
        std::fs::read_to_string(r.tree.join("a.txt")).unwrap(),
        START
    );
    assert!(!r.holds(OTHER));
}

/// The pre-hook of a patch whose lines are found nowhere in long files ends within the hook's time,
/// whether the lines are many, long, or in many files. Past the work it may take, the bytes are not
/// known, and the patch is not certified: the last file's here, though its lines are found.
#[test]
fn a_patch_that_is_long_to_find_is_answered_in_time() {
    let many = ("same\n".repeat(60_000), "-same\n".repeat(9_000), 1);
    let long = "x".repeat(2_000);
    let wide = (
        format!("{long}\n").repeat(1_500),
        format!("-{long}\n").repeat(25),
        1,
    );
    let files = ("same\n".repeat(60_000), "-same\n".repeat(200), 10);
    for (case, (start, lines, count)) in [("many", many), ("wide", wide), ("files", files)] {
        let rel = |n: usize| format!("f{n}.txt");
        let mut held: Vec<(String, &[u8])> =
            (0..count).map(|n| (rel(n), start.as_bytes())).collect();
        held.push(("z.txt".to_string(), START.as_bytes()));
        let r = Run::of(&held);
        let mut text = String::new();
        for n in 0..count {
            text += &format!("*** Update File: {}\n@@\n{lines}-other\n", rel(n));
        }
        text += "*** Update File: z.txt\n@@\n-two\n+TWO";
        let input = patch(&[&text]);
        let began = std::time::Instant::now();
        r.pre(PATCH, &input, "toolu_patch");
        let took = began.elapsed();
        assert!(took.as_secs() < 15, "{case}: {took:?}");
        r.put("z.txt", ASKED);
        let (code, err) = r.post(PATCH, &input, "toolu_patch");
        assert_eq!(code, 2, "{case}: {err}");
        assert!(!r.holds(ASKED), "{case}");
    }
}
