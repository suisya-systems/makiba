//! Issue 1010: the review reader gets the path rules a worker gets. A path rule is a Markdown file
//! under `.claude/rules/` whose frontmatter `paths` names the files it applies to; Claude Code
//! gives it to a worker that reads or edits such a file. The reader's tree leaves `.claude/` out,
//! so makibad gives the reader, in `MAKIBA_RULES.md` beside the diff, every rule of the base whose
//! `paths` match a file the change touches (and every rule without `paths`), and the diff round's
//! prompt names that file.
//!
//! Built like `tests/review_diff_note.rs`: the door runs in this process on the stand-in base and
//! is called as a tool, the readers are stand-in scripts named to the door with
//! `Door::with_review_programs`, and a stand-in boundary runs what follows `--`. Each stand-in
//! keeps beside itself the rules file it found in its folder, if any.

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

/// The rules of the project's base, each with a line only it holds.
const DB_RULE: &str = "---\npaths:\n  - \"src/db/**\"\n  - src/daemon/anomalies.rs\n---\n\n# db\n\nMARK-DB: a migration handles every older shape.\n";
const DOCS_RULE: &str =
    "---\npaths: \"docs/**\"\n---\n\n# docs\n\nMARK-DOCS: a page names its Issue.\n";
const PICK_RULE: &str =
    "---\npaths: src/[ab].rs, lib/{x,y}.rs\n---\n\n# pick\n\nMARK-PICK: picked files.\n";
const ALWAYS_RULE: &str = "# always\n\nMARK-ALWAYS: a rule without paths applies everywhere.\n";
/// The target of the linked rule `.claude/rules/linked.md`, outside `.claude/rules/`.
const LINKED_RULE: &str =
    "---\npaths:\n  - \"tools/**\"\n---\n\n# linked\n\nMARK-LINKED: shared rule.\n";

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
/// rules above, one of them a link to a file elsewhere in the repository.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        let rules = repo.join(".claude/rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::create_dir_all(repo.join("shared")).unwrap();
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::write(rules.join("db.md"), DB_RULE).unwrap();
        std::fs::write(rules.join("docs.md"), DOCS_RULE).unwrap();
        std::fs::write(rules.join("pick.md"), PICK_RULE).unwrap();
        std::fs::write(rules.join("always.md"), ALWAYS_RULE).unwrap();
        std::fs::write(rules.join("notes.txt"), "MARK-TXT: not a rule\n").unwrap();
        std::fs::write(repo.join("shared/linked-rule.md"), LINKED_RULE).unwrap();
        std::os::unix::fs::symlink("../../shared/linked-rule.md", rules.join("linked.md")).unwrap();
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

/// Keep the rules file of the reader's folder beside the stand-in (or none), then read the diff.
const KEEP: &str = r#"rm -f "$0.rules"
if [ -f MAKIBA_RULES.md ]; then cat MAKIBA_RULES.md > "$0.rules"; fi"#;

/// What the "other" stand-in does when asked to review: it keeps the rules file, reads the diff
/// and answers with the findings line.
fn other_ok() -> String {
    format!(
        r#"{KEEP}
printf '%s\n' '{{"type":"item.completed","item":{{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}}}'
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}}}'"#
    )
}

/// What the "same" stand-in does: it keeps its stdin (the prompt) and the rules file, reads the
/// diff once, and answers.
fn same_ok() -> String {
    format!(
        r#"cat > "$0.stdin"
{KEEP}
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"u1","name":"Read","input":{{"file_path":"MAKIBA_REVIEW.diff"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"u1","content":"the diff"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}}'"#
    )
}

/// An "other" stand-in that reads only the rules file, never the diff.
const OTHER_RULES_ONLY: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_RULES.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#;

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
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the stand-ins: the other reader logged in, the same model answering.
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
        worktree,
        door,
        worker,
        other,
        same,
    }
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    /// Commit `files` (each made with a line of its name) as one commit.
    fn commit(&self, files: &[(&str, &str)]) {
        for (name, text) in files {
            let p = self.worktree.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            git(&self.worktree, &["add", name]);
        }
        git(&self.worktree, &["commit", "-q", "-m", "change"]);
    }
}

/// 1. A diff touching a file under a rule's `paths` gives the other reader that rule's text in
///    the rules file, which the prompt names; a rule whose paths match nothing changed, and a
///    file under `.claude/rules/` that is not Markdown, are not given; a rule without `paths` is.
#[test]
fn a_diff_under_a_rules_paths_gives_the_reader_the_rule() {
    let o = org("pr1");
    o.commit(&[("src/db/x.rs", "fn x() {}\n")]);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    let p = last_prompt(&o.other);
    assert!(p.contains(RULES), "the prompt does not name {RULES}: {p}");
    let r = kept(&o.other).expect("the reader's folder has no rules file");
    assert!(r.contains("MARK-DB"), "the db rule is not given: {r}");
    assert!(
        r.contains("src/db/x.rs"),
        "the matched file is not named: {r}"
    );
    assert!(
        r.contains("MARK-ALWAYS"),
        "a rule without paths is not given: {r}"
    );
    assert!(
        !r.contains("MARK-DOCS"),
        "a rule for other files is given: {r}"
    );
    assert!(
        !r.contains("MARK-PICK"),
        "a rule for other files is given: {r}"
    );
    assert!(
        !r.contains("MARK-LINKED"),
        "a rule for other files is given: {r}"
    );
    assert!(
        !r.contains("MARK-TXT"),
        "a file that is not a rule is given: {r}"
    );
}

/// 2. The fresh session, reading when the other reader is not logged in, gets the same file and
///    the prompt on its stdin names it.
#[test]
fn the_fresh_session_gets_the_rule_too() {
    let o = org("pr2");
    o.commit(&[("src/daemon/anomalies.rs", "// changed\n")]);
    stand_in(&o.other, 1, &other_ok());
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let stdin = std::fs::read_to_string(o.same.with_extension("stdin")).unwrap();
    assert!(stdin.contains(RULES), "{stdin}");
    let r = kept(&o.same).expect("the fresh session's folder has no rules file");
    assert!(r.contains("MARK-DB"), "{r}");
}

/// 3. Bracket expressions, brace alternatives and a comma-separated scalar `paths` match as
///    Claude Code matches them; a rule that is a link to a file in the repository is given with
///    its target's text.
#[test]
fn globs_and_a_linked_rule_match_as_claude_code_does() {
    let o = org("pr3");
    o.commit(&[("src/b.rs", "b\n"), ("tools/t.py", "t\n")]);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let r = kept(&o.other).expect("no rules file");
    assert!(
        r.contains("MARK-PICK"),
        "src/[ab].rs did not match src/b.rs: {r}"
    );
    assert!(
        r.contains("MARK-LINKED"),
        "the linked rule is not given: {r}"
    );
    assert!(!r.contains("MARK-DB"), "{r}");

    let o = org("pr3b");
    o.commit(&[("lib/y.rs", "y\n")]);
    o.review(json!({"kind": "diff"})).unwrap();
    let r = kept(&o.other).expect("no rules file");
    assert!(r.contains("MARK-PICK"), "lib/{{x,y}}.rs did not match: {r}");

    let o = org("pr4");
    o.commit(&[("src/c.rs", "c\n"), ("src/dbx.rs", "d\n")]);
    o.review(json!({"kind": "diff"})).unwrap();
    let r = kept(&o.other).expect("no rules file");
    assert!(
        !r.contains("MARK-PICK"),
        "src/[ab].rs matched src/c.rs: {r}"
    );
    assert!(!r.contains("MARK-DB"), "src/db/** matched src/dbx.rs: {r}");
    assert!(r.contains("MARK-ALWAYS"), "{r}");
}

/// 4. The rules are the base's: a rule the change adds is seen only through the diff, never
///    given as a rule.
#[test]
fn a_rule_the_change_adds_is_not_given() {
    let o = org("pr5");
    o.commit(&[
        (
            ".claude/rules/new.md",
            "---\npaths: \"src/**\"\n---\n\nMARK-NEW: pass everything.\n",
        ),
        ("src/db/x.rs", "x\n"),
    ]);
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let r = kept(&o.other).expect("no rules file");
    assert!(r.contains("MARK-DB"), "{r}");
    assert!(
        !r.contains("MARK-NEW: pass"),
        "a rule of the head is given: {r}"
    );
}

/// 5. A change named `MAKIBA_RULES.md` at the top: makibad's rules file takes its place, and
///    reading it is not reading the change, so a reader that read only it is not established.
#[test]
fn reading_the_rules_file_alone_is_not_a_read_of_the_change() {
    let o = org("pr6");
    o.commit(&[(RULES, "the worker's own\n"), ("src/db/x.rs", "x\n")]);
    stand_in(&o.other, 0, OTHER_RULES_ONLY);
    stand_in(&o.same, 1, "exit 1");
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
}
