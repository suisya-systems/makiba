//! Issue 1426, diff review round 1: what `makiba setup` shows before it asks must be what the
//! person reads. Text from the repository (paths, a branch name, Cargo source lines) is printed
//! with its control characters escaped, so a crafted name cannot clear or rewrite the proposal;
//! and a proposal that could not be written is never applied, whatever the answer.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Org {
    /// The repository `acme/shop`, its default branch `branch`, its files `tree`.
    fn new(branch: &str, tree: Value) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("setup-shown-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let org = Org {
            _tmp: tmp,
            dir,
            door,
            person,
            gh,
            answers,
            _ghdir: ghdir,
        };
        org.answer(
            "repos/acme/shop",
            &json!({"default_branch": branch}).to_string(),
        );
        let encoded: String = branch
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        org.answer(
            &format!("repos/acme/shop/git/trees/{encoded}?recursive=1"),
            &json!({"truncated": false, "tree": tree}).to_string(),
        );
        org
    }

    fn answer(&self, path: &str, body: &str) {
        let name: String = path
            .chars()
            .map(|c| if "/?=&%".contains(c) { '_' } else { c })
            .collect();
        std::fs::write(self.answers.join(name), body).unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        StateWriter::open(&self.dir.join("state.db"))
            .unwrap()
            .conn()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn setup(&self, input: &str, out: &mut dyn std::io::Write) -> Result<(), (ErrorKind, String)> {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(input.as_bytes().to_vec());
        setup::run(
            "acme/shop",
            None,
            &self.gh.display().to_string(),
            &mut door,
            &mut input,
            out,
        )
    }
}

/// No control character from the repository reaches the terminal, and a newline in a name does
/// not make a line of its own.
#[test]
fn repository_text_is_shown_with_its_control_characters_escaped() {
    let org = Org::new(
        "m\u{1b}[2Jain",
        json!([
            {"path": "a\u{1b}[2J\u{1b}[H/yarn.lock", "type": "blob"},
            {"path": "b\nNothing to apply.\n/go.sum", "type": "blob"},
            {"path": "c\r\u{9b}2K/rust-toolchain", "type": "blob"},
            {"path": "Cargo.lock", "type": "blob"}
        ]),
    );
    org.answer(
        "repos/acme/shop/contents/Cargo.lock?ref=m%1B%5B2Jain",
        "source = \"registry+https://x.example.com/\u{1b}]0;title\u{7}index\"\n",
    );
    let mut out = Vec::new();
    let r = org.setup("n\n", &mut out);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out:?}");
    for c in ['\u{1b}', '\u{7}', '\r', '\u{9b}'] {
        assert!(!out.contains(c), "{c:?} reached the terminal: {out:?}");
    }
    assert!(
        !out.lines().any(|l| l == "Nothing to apply."),
        "a name made a line of its own: {out}"
    );
    for shown in [
        "read from GitHub at m\\u{1b}[2Jain;",
        "- a\\u{1b}[2J\\u{1b}[H/yarn.lock: makiba does not read this lockfile",
        "- b\\nNothing to apply.\\n/go.sum: makiba does not read this lockfile",
        "rustup downloads the toolchain c\\r\\u{9b}2K/rust-toolchain pins",
        "\\u{1b}]0;title\\u{7}index",
    ] {
        assert!(out.contains(shown), "missing {shown:?} in:\n{out}");
    }
}

/// A terminal that cannot be written to.
struct Closed;

impl std::io::Write for Closed {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

/// A proposal that could not be shown is not applied, even on yes.
#[test]
fn a_proposal_that_was_not_shown_is_not_applied() {
    let org = Org::new(
        "main",
        json!([{"path": "rust-toolchain.toml", "type": "blob"}]),
    );
    let (sets, projects) = (
        org.count("SELECT count(*) FROM events WHERE kind = 'config_set'"),
        org.count("SELECT count(*) FROM commands WHERE verb = 'project'"),
    );
    let r = org.setup("y\n", &mut Closed);
    let Err((kind, e)) = r else {
        panic!("applied a proposal it could not show");
    };
    assert_eq!(kind, ErrorKind::Unavailable, "{e}");
    assert_eq!(
        org.count("SELECT count(*) FROM events WHERE kind = 'config_set'"),
        sets
    );
    assert_eq!(
        org.count("SELECT count(*) FROM commands WHERE verb = 'project'"),
        projects
    );
}

/// Diff review round 2: a project registered with no repository is not another repository's
/// slug; `setup` attaches this one to it, as `project` does, by the inferred slug and by
/// `--slug`.
#[test]
fn a_project_with_no_repository_takes_this_one() {
    let org = Org::new(
        "main",
        json!([{"path": "rust-toolchain.toml", "type": "blob"}]),
    );
    StateWriter::open(&org.dir.join("state.db"))
        .unwrap()
        .ensure_project("shop", None, None)
        .unwrap();
    StateWriter::open(&org.dir.join("state.db"))
        .unwrap()
        .ensure_project("other", None, None)
        .unwrap();
    let mut out = Vec::new();
    let r = org.setup("n\n", &mut out);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("2. project shop for acme/shop (the slug is the repository's name)"),
        "{out}"
    );
    assert!(!out.contains("name another slug"), "{out}");

    let mut door = |verb: &str, args: Value| {
        org.door
            .handle(Some(&org.person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let mut input = std::io::Cursor::new(b"n\n".to_vec());
    let mut out = Vec::new();
    let r = setup::run(
        "acme/shop",
        Some("other"),
        &org.gh.display().to_string(),
        &mut door,
        &mut input,
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out}");
    assert!(
        out.contains("2. project other for acme/shop (the slug given with --slug)"),
        "{out}"
    );
}

/// Diff review round 2: every bidirectional mark is escaped, U+061C among them.
#[test]
fn every_bidirectional_mark_is_escaped() {
    let marks = [
        '\u{61c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
        '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ];
    let path: String = marks.iter().collect::<String>() + "/yarn.lock";
    let org = Org::new("main", json!([{"path": path, "type": "blob"}]));
    let mut out = Vec::new();
    let r = org.setup("n\n", &mut out);
    let out = String::from_utf8(out).unwrap();
    assert_eq!(r, Ok(()), "{out:?}");
    for c in marks {
        assert!(!out.contains(c), "{c:?} reached the terminal: {out:?}");
    }
}
