//! What the check records of a Write, an Edit and a MultiEdit: a certificate for the bytes the
//! call's input gives, worked out from what its pre-hook read, and for no others. Where the file
//! holds others, the agent is told to write the whole file before it is committed.
//!
//! The harness is a small copy of tests/edit_batch_review_2794.rs's: the built hook is driven with
//! the payloads Claude Code sends, this test writes the bytes a tool leaves, and the push check
//! runs in this process.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::{Ledger, push_refusal};
use makiba::hooks::tracked_files::{Cert, blob_id, certified};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const START: &str = "one\ntwo\nthree\n";
const ASKED: &str = "one\nTWO\nthree\n";
/// Bytes that no call's input gives.
const OTHER: &str = "one\nother\nthree\n";
const B_START: &str = "two\nb\n";
const WAY_OUT: &str = "write the whole file";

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

/// `text` in UTF-16 LE behind its mark.
fn utf16(text: &str) -> Vec<u8> {
    let units = std::iter::once(0xfeff).chain(text.encode_utf16());
    units.flat_map(u16::to_le_bytes).collect()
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
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), start).unwrap();
        std::fs::write(repo.join("b.txt"), B_START).unwrap();
        git(&repo, &["add", "a.txt", "b.txt"]);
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
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook("PostToolUse", tool, input, id)
    }

    /// A whole call of `tool`, at whose post-hook a.txt holds `left`.
    fn call(&self, tool: &str, input: &Value, id: &str, left: impl AsRef<[u8]>) -> (i32, String) {
        self.pre(tool, input, id);
        self.put("a.txt", left);
        self.post(tool, input, id)
    }

    /// A Write of the whole a.txt, which leaves `left` and is certified.
    fn write_whole(&self, content: &str, left: impl AsRef<[u8]>) {
        let (code, err) = self.call("Write", &self.write("a.txt", content), "toolu_whole", &left);
        assert_eq!(code, 0, "{err}");
        assert!(self.holds(&left));
    }

    fn put(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        std::fs::write(self.tree.join(rel), bytes).unwrap();
    }

    fn write(&self, rel: &str, content: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "content": content})
    }

    fn edit(&self, rel: &str, old: &str, new: &str) -> Value {
        json!({"file_path": self.tree.join(rel), "old_string": old, "new_string": new})
    }

    fn multi(&self, edits: &[(&str, &str)]) -> Value {
        let edits: Vec<Value> = edits
            .iter()
            .map(|(old, new)| json!({"old_string": old, "new_string": new}))
            .collect();
        json!({"file_path": self.tree.join("a.txt"), "edits": edits})
    }

    /// The three calls whose input gives `ASKED` from `START`.
    fn asking(&self) -> [(&'static str, Value); 3] {
        [
            ("Write", self.write("a.txt", ASKED)),
            ("Edit", self.edit("a.txt", "two", "TWO")),
            ("MultiEdit", self.multi(&[("two", "TWO")])),
        ]
    }

    fn certs(&self) -> Vec<Cert> {
        certified(&self.dir)
    }

    /// Whether a certificate is for `bytes`.
    fn holds(&self, bytes: impl AsRef<[u8]>) -> bool {
        let id = blob_id(bytes.as_ref());
        self.certs().iter().any(|c| c.raw == id)
    }

    /// Why the push of a commit of a.txt as it is now is refused, if it is.
    fn push(&self) -> Option<String> {
        for (args, id) in [
            (vec!["add", "a.txt"], "toolu_add"),
            (vec!["commit", "-q", "-m", "work"], "toolu_commit"),
        ] {
            let input = json!({"command": format!("git {}", args.join(" "))});
            self.pre("Bash", &input, id);
            git(&self.tree, &args);
            let (code, err) = self.post("Bash", &input, id);
            assert_eq!(code, 0, "post of {id}: {err}");
        }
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

/// Asserts that `said` tells the agent what gives its file a certificate.
fn told((code, err): (i32, String), case: &str) {
    assert_eq!(code, 2, "{case}: {err}");
    assert!(err.contains(WAY_OUT), "{case}: {err}");
}

/// A file that holds other bytes than the call's input gives has no certificate, and the push
/// refuses a commit of it.
#[test]
fn other_bytes_than_the_inputs_have_no_certificate() {
    for n in 0..3 {
        let r = Run::new(START);
        let (tool, input) = r.asking()[n].clone();
        told(r.call(tool, &input, "toolu_call", OTHER), tool);
        assert!(r.certs().is_empty(), "{tool}");
        let why = r.push().expect(tool);
        assert!(why.contains("a.txt"), "{tool}: {why}");
    }
}

/// The whole file written before the commit pushes, and the other bytes still have no certificate.
#[test]
fn the_whole_file_written_before_the_commit_pushes() {
    for n in 0..3 {
        let r = Run::new(START);
        let (tool, input) = r.asking()[n].clone();
        told(r.call(tool, &input, "toolu_call", OTHER), tool);
        r.write_whole(ASKED, ASKED);
        assert!(!r.holds(OTHER), "{tool}");
        assert_eq!(r.push(), None, "{tool}");
    }
}

/// Each call that leaves what its input gives is certified, a MultiEdit's second edit made on what
/// its first left, and pushes.
#[test]
fn the_bytes_the_input_gives_are_certified() {
    for n in 0..4 {
        let r = Run::new(START);
        let two = r.multi(&[("two", "2 two"), ("2 two\nthree", "TWO\nthree")]);
        let (tool, input) = match r.asking().get(n) {
            Some(asking) => asking.clone(),
            None => ("MultiEdit", two),
        };
        let (code, err) = r.call(tool, &input, "toolu_call", ASKED);
        assert_eq!(code, 0, "{n} {tool}: {err}");
        let certs = r.certs();
        assert_eq!(certs.len(), 1, "{n} {tool}");
        assert_eq!(certs[0].raw, blob_id(ASKED.as_bytes()), "{n} {tool}");
        let source = certs[0].source.as_ref().map(|(raw, _)| raw.clone());
        let start = (tool != "Write").then(|| blob_id(START.as_bytes()));
        assert_eq!(source, start, "{n} {tool}");
        assert_eq!(r.push(), None, "{n} {tool}");
    }
}

/// One result is a call's own: not also the plain replacement where the tool takes the line's end
/// too, nor the content with no mark where the file had one.
#[test]
fn a_call_has_one_result() {
    let r = Run::new(START);
    let input = r.edit("a.txt", "two", "");
    told(
        r.call("Edit", &input, "toolu_edit", "one\n\nthree\n"),
        "Edit",
    );
    assert!(r.certs().is_empty());

    let r = Run::new(format!("\u{feff}{START}"));
    let input = r.write("a.txt", ASKED);
    told(r.call("Write", &input, "toolu_write", ASKED), "Write");
    assert!(r.certs().is_empty());
}

/// A Write keeps the mark of the file's encoding, and the encoding: such bytes are its own, also
/// beside a Bash call in flight.
#[test]
fn a_write_over_a_marked_file_is_certified() {
    let text = "one\n\u{1f600} é\n";
    for (start, left) in [
        (
            format!("\u{feff}{START}").into_bytes(),
            format!("\u{feff}{text}").into_bytes(),
        ),
        (utf16(START), utf16(text)),
    ] {
        for beside in [false, true] {
            let case = format!("{} {beside}", start.len());
            let r = Run::new(&start);
            let bash = json!({"command": "true"});
            if beside {
                r.pre("Bash", &bash, "toolu_bash");
            }
            r.write_whole(text, &left);
            if beside {
                let (code, err) = r.post("Bash", &bash, "toolu_bash");
                assert_eq!(code, 0, "{case}: {err}");
            }
            assert_eq!(std::fs::read(r.tree.join("a.txt")).unwrap(), left, "{case}");
            assert_eq!(r.push(), None, "{case}");
        }
    }
}

/// A Write whose record does not say how the file began has no certificate; the next one has.
#[test]
fn a_write_whose_record_does_not_say_the_mark_has_no_certificate() {
    let r = Run::new(START);
    let input = r.write("a.txt", ASKED);
    r.pre("Write", &input, "toolu_write");
    let f = r.dir.join("inflight/toolu_write.json");
    let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("mark");
    std::fs::write(&f, v.to_string()).unwrap();
    r.put("a.txt", ASKED);
    told(r.post("Write", &input, "toolu_write"), "Write");
    assert!(r.certs().is_empty());
    r.write_whole(ASKED, ASKED);
    assert_eq!(r.push(), None);
}

/// A post-hook whose id a later call on another file took certifies nothing there, though that file
/// holds what the first call's input gives.
#[test]
fn a_call_whose_id_another_took_has_no_certificate() {
    for (tool, left) in [("Write", ASKED), ("Edit", "TWO\nb\n")] {
        let r = Run::new(START);
        let (first, second) = if tool == "Write" {
            (r.write("a.txt", ASKED), r.write("b.txt", "mine\n"))
        } else {
            (r.edit("a.txt", "two", "TWO"), r.edit("b.txt", "two", "2"))
        };
        r.pre(tool, &first, "toolu_same");
        r.pre(tool, &second, "toolu_same");
        r.put("b.txt", left);
        told(r.post(tool, &first, "toolu_same"), tool);
        assert!(r.certs().is_empty(), "{tool}");
    }
}

/// The Edits whose bytes the check does not compute have no certificate, and the whole file written
/// gives them one.
#[test]
fn an_edit_not_computed_is_told_the_way_out() {
    let text = "one\ntwo\n";
    let edited = "one\nTWO\n";
    let cases: [(Vec<u8>, &str, Vec<u8>, &str); 4] = [
        // Mixed line ends: a text removed takes its line's end too.
        (
            "one\r\ntwo\nthree\n".into(),
            "",
            "one\r\nthree\n".into(),
            "one\r\nthree\n",
        ),
        // Several lines take the line end the file has more of.
        (
            "one\r\ntwo\r\nthree\n".into(),
            "2\n3",
            "one\r\n2\r\n3\r\nthree\n".into(),
            "one\r\n2\r\n3\r\nthree\n",
        ),
        (
            "one\r\ntwo\nthree\n".into(),
            "2\n3",
            "one\r\n2\n3\nthree\n".into(),
            "one\r\n2\n3\nthree\n",
        ),
        (utf16(text), "TWO", utf16(edited), edited),
    ];
    for (n, (start, new, left, whole)) in cases.into_iter().enumerate() {
        let r = Run::new(start);
        let input = r.edit("a.txt", "two", new);
        told(
            r.call("Edit", &input, "toolu_edit", &left),
            &format!("case {n}"),
        );
        assert!(r.certs().is_empty(), "case {n}");
        r.write_whole(whole, &left);
        assert_eq!(r.push(), None, "case {n}");
    }
}

/// A patch is certified, and pushes.
#[test]
fn a_patch_pushes() {
    let r = Run::new(START);
    let patch = "*** Begin Patch\n*** Update File: a.txt\n@@\n-two\n+TWO\n*** End Patch";
    let patch = json!({ "command": patch });
    let (code, err) = r.call("apply_patch", &patch, "toolu_patch", ASKED);
    assert_eq!(code, 0, "{err}");
    assert_eq!(r.push(), None);
}
