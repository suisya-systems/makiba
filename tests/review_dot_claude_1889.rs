//! Issue 1889: the review reader's tree leaves `.claude/` (and `.codex/`) out, so that no reader
//! program reads the head's files there as its own settings. Design rounds blocked on "the file
//! does not exist" for a tracked `.claude/rules` file. The reader must get the file (a whole copy
//! somewhere in its folder) or be told that `.claude/` is left out, so that its absence is no
//! finding.
//!
//! Built like `tests/review_path_rules.rs`: the door runs in this process on the stand-in base
//! and is called as a tool, the readers are stand-in scripts, and a stand-in boundary runs what
//! follows `--`. The other stand-in keeps beside itself the names of the files of its folder whose
//! whole content is byte-equal to the committed rule file. The diff in the folder holds the rule's
//! lines only with `+` before them, so it never counts as the file.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The rule file the worker's head records, and its text.
const RULE_PATH: &str = ".claude/rules/r.md";
const RULE: &str = "---\npaths:\n  - \"src/**\"\n---\n\n# r\n\nMARK-1889: a rule of the head.\n";

/// A design note naming the rule file among prose, long enough for the design note floor.
const NOTE: &str = "# Design\n\nThe change edits the rule `.claude/rules/r.md` and `src/x.rs` only, and adds nothing else.\n\n\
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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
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

/// Keep beside the stand-in the files of its folder that are whole copies of the rule (`$0.want`).
const KEEP: &str = r#"rm -f "$0.copies"
find . -path ./.git -prune -o -type f -exec cmp -s {} "$0.want" \; -print > "$0.copies""#;

/// The other stand-in: keeps the copies, reads the diff and the note, and answers.
fn other_ok() -> String {
    format!(
        r#"{KEEP}
printf '%s\n' '{{"type":"item.completed","item":{{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}}}'"#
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

struct Org {
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the stand-ins: the other reader logged in and answering.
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
    stand_in(&same, 1, "exit 1");
    std::fs::write(other.with_extension("want"), RULE).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    // The head records the rule file and a source file.
    for (name, text) in [(RULE_PATH, RULE), ("src/x.rs", "fn x() {}\n")] {
        let p = worktree.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        git(&worktree, &["add", name]);
    }
    git(&worktree, &["commit", "-q", "-m", "change"]);
    Org {
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    /// The reader got the rule file whole, or its prompt says `.claude/` is left out.
    fn assert_file_or_told(&self, v: &Value) {
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["reader"], "codex", "{v}");
        assert!(
            git(&self.worktree, &["ls-tree", "-r", "--name-only", "HEAD"])
                .lines()
                .any(|l| l == RULE_PATH),
            "the head does not record {RULE_PATH}"
        );
        let copies = std::fs::read_to_string(self.other.with_extension("copies"))
            .expect("the reader stand-in did not run");
        let prompt = last_prompt(&self.other);
        let told = prompt.contains("`.claude/`") && prompt.contains("no finding");
        assert!(
            !copies.trim().is_empty() || told,
            "the reader got neither {RULE_PATH} nor word that `.claude/` is left out: {prompt}"
        );
    }
}

/// 1. A diff round of a head that records a `.claude/rules` file.
#[test]
fn a_diff_round_gets_the_rule_file_or_word_that_dot_claude_is_left_out() {
    let o = org("dc1");
    let v = o.review(json!({"kind": "diff"})).unwrap();
    o.assert_file_or_told(&v);
}

/// 2. A design round whose note names the head's `.claude/rules` file.
#[test]
fn a_design_round_gets_the_rule_file_or_word_that_dot_claude_is_left_out() {
    let o = org("dc2");
    let v = o.review(json!({"kind": "design", "note": NOTE})).unwrap();
    o.assert_file_or_told(&v);
}
