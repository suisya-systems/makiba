//! Issue 1045: a design review round gets the path rules of the files the design names. #1010 gave
//! the diff round's reader, in `MAKIBA_RULES.md` beside the diff, every rule of the base whose
//! `paths` match a file the change touches; a design round reads a note, not a diff, so before
//! this it got no rule for the files the design plans to change, and its prompt named no rules
//! file.
//!
//! Built like `tests/review_path_rules.rs`: the door runs in this process on the stand-in base and
//! is called as a tool, the readers are stand-in scripts named to the door with
//! `Door::with_review_programs`, and a stand-in boundary runs what follows `--`. Each stand-in
//! keeps beside itself the rules file it found in its folder, if any, and reads the design note.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The rules file's name in the reader's folder.
const RULES: &str = "MAKIBA_RULES.md";

/// The rules of the project's base, each with a line only it holds; none applies to every file,
/// so a rules file is written only when a named file matches a rule's `paths`.
const DB_RULE: &str = "---\npaths:\n  - \"src/db/**\"\n---\n\n# db\n\nMARK-DB: a migration handles every older shape.\n";
const DOCS_RULE: &str =
    "---\npaths: \"docs/**\"\n---\n\n# docs\n\nMARK-DOCS: a page names its Issue.\n";

/// A design note naming a file under the db rule's `paths` that does not exist yet, among prose.
/// Each note ends in a tail that names no file (no slash, no dot), so that it clears the design
/// note floor of 200 bytes (Issue 909).
const NOTE_DB: &str = "# Design\n\nThe change adds `src/db/new_table.rs` with a migration, and a case to the existing tests. It touches nothing else, e.g. no screen.\n\n\
The reasons, the tests that check it and what is left out are all in this note, so that the \
reader needs nothing but the committed head and the note itself to judge the design; no other \
file holds any part of it\n";
/// A design note naming only files that no rule's `paths` match.
const NOTE_OTHER: &str = "# Design\n\nThe change edits `src/other.rs` and file.txt only, and adds no migration.\n\n\
The reasons, the tests that check it and what is left out are all in this note, so that the \
reader needs nothing but the committed head and the note itself to judge the design; no other \
file holds any part of it\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The root of the organization's folders, made once per process: the project's base holds the
/// rules above.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        let rules = repo.join(".claude/rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::write(rules.join("db.md"), DB_RULE).unwrap();
        std::fs::write(rules.join("docs.md"), DOCS_RULE).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(
            root.as_path(),
            &["init", "-q", "--bare", &origin.to_string_lossy()],
        );
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        root
    })
}

/// Keep the rules file of the reader's folder beside the stand-in (or none).
const KEEP: &str = r#"rm -f "$0.rules"
if [ -f MAKIBA_RULES.md ]; then cat MAKIBA_RULES.md > "$0.rules"; fi"#;

/// What the "other" stand-in does when asked to review: it keeps the rules file, reads the design
/// note and answers with the findings line.
fn other_ok() -> String {
    format!(
        r#"{KEEP}
printf '%s\n' '{{"type":"item.completed","item":{{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}}}'"#
    )
}

/// What the "same" stand-in does: it keeps its stdin (the prompt) and the rules file, reads the
/// design note once, and answers.
fn same_ok() -> String {
    format!(
        r#"cat > "$0.stdin"
{KEEP}
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"u1","name":"Read","input":{{"file_path":"MAKIBA_DESIGN.md"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"u1","content":"the design"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}}'"#
    )
}

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: each call appends its arguments, NUL-terminated, then a record
/// separator, to `<path>.args`; it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done >> \"$0.args\"\nprintf '\\036' >> \"$0.args\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// The prompt of the other reader's last review call: its last argument.
fn last_prompt(path: &Path) -> String {
    let bytes = std::fs::read(path.with_extension("args")).unwrap_or_default();
    let last = bytes
        .split(|b| *b == 0x1e)
        .filter(|c| !c.is_empty())
        .map(|c| {
            c.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
        })
        .rfind(|c| c.first().map(String::as_str) != Some("login"))
        .expect("the other reader was not called");
    last.last().cloned().unwrap_or_default()
}

/// The rules file the stand-in at `path` found in its folder at its last call, if any.
fn kept(path: &Path) -> Option<String> {
    std::fs::read_to_string(path.with_extension("rules")).ok()
}

struct Org {
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>` and no commit of its
/// own, the worker's key, and the stand-ins: the other reader logged in, the same model answering.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, &other_ok());
    stand_in(&same, 0, &same_ok());
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        door,
        worker,
        other,
        same,
    }
}

impl Org {
    fn design(&self, note: &str) -> Response {
        self.door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "design", "note": note}),
            None,
            true,
        )
    }
}

/// 1. A design note naming a file under a rule's `paths` (a file the design adds, not yet in any
///    commit) gives the other reader that rule's text in the rules file, naming the file, and the
///    design prompt names the rules file; a rule whose paths match no named file is not given.
#[test]
fn a_design_naming_a_file_under_a_rules_paths_gives_the_reader_the_rule() {
    let o = org("dr1");
    let v: Value = o.design(NOTE_DB).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    let p = last_prompt(&o.other);
    assert!(
        p.contains(RULES),
        "the design prompt does not name {RULES}: {p}"
    );
    let r = kept(&o.other).expect("the design reader's folder has no rules file");
    assert!(r.contains("MARK-DB"), "the db rule is not given: {r}");
    assert!(
        r.contains("src/db/new_table.rs"),
        "the named file is not named: {r}"
    );
    assert!(
        !r.contains("MARK-DOCS"),
        "a rule for other files is given: {r}"
    );
}

/// 2. The fresh session, reading when the other reader is not logged in, gets the same file and
///    the prompt on its stdin names it.
#[test]
fn the_fresh_session_gets_the_design_rule_too() {
    let o = org("dr2");
    stand_in(&o.other, 1, &other_ok());
    let v: Value = o.design(NOTE_DB).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let stdin = std::fs::read_to_string(o.same.with_extension("stdin")).unwrap();
    assert!(stdin.contains(RULES), "{stdin}");
    let r = kept(&o.same).expect("the fresh session's folder has no rules file");
    assert!(r.contains("MARK-DB"), "{r}");
}

/// 3. A design naming no file under any rule's `paths` gets no rules file, and its prompt names
///    none.
#[test]
fn a_design_naming_no_ruled_file_gets_no_rule() {
    let o = org("dr3");
    let v: Value = o.design(NOTE_OTHER).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert!(kept(&o.other).is_none(), "{:?}", kept(&o.other));
    let p = last_prompt(&o.other);
    assert!(!p.contains(RULES), "the prompt names a rules file: {p}");
}
