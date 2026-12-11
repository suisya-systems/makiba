//! Issue 1929: the person's own yes to a question about review rounds raises that task's
//! allowance by itself, up to the number the question named; nothing else has to be called for
//! the next round to run.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is; the person and the operator answer with keys of their own. No model is called: the
//! readers are stand-in scripts this test writes (the same shape as tests/design_rounds_1651.rs).
//! Each test has its own run, worktree and state folder; nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key's content, which no answer may carry back.
const PERSON_KEY: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";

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
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/trust-paths"), "src/guard.rs\n").unwrap();
        git(&repo, &["add", "file.txt", ".github/trust-paths"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// What the "other" stand-in does when asked to review: it reads the diff and the design note and
/// answers with the findings kept beside it (`Org::findings`), none by default.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
found=$(cat "$0.findings" 2>/dev/null || echo 'blocker=0 major=0 minor=0')
printf '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: %s"}}\n' "$found""#;

/// A design note the approval can read: its files touch no trust boundary.
const NOTE: &str = "# Design\nAdd one plain source file that answers the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\nFiles:\n- \
src/plain.rs\n";

/// What the "same" stand-in does: one successful read, then its result.
const SAME_OK: &str = r#"cat > "$0.stdin"
prev=; for a in "$@"; do [ "$prev" = --settings ] && cp "$a" "$0.settings"; prev=$a; done
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// A stand-in boundary (Issue 262) that runs what follows `--`, so that the stand-in readers
/// here keep writing their records beside themselves.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: it appends its arguments (one per line, then a line `--`) to
/// `<path>.args` and its folder to `<path>.cwd`, answers `login status` with `login`, and else
/// runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" -- >> \"$0.args\"\npwd >> \"$0.cwd\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// The calls a stand-in received: each its list of arguments.
fn calls(path: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(path.with_extension("args")).unwrap_or_default();
    let mut out = vec![];
    let mut one = vec![];
    for l in text.lines() {
        if l == "--" {
            out.push(std::mem::take(&mut one));
        } else {
            one.push(l.to_string());
        }
    }
    out
}

/// The review calls (not `login status`) a stand-in received.
fn reviews(path: &Path) -> Vec<Vec<String>> {
    calls(path)
        .into_iter()
        .filter(|c| c.first().map(String::as_str) != Some("login"))
        .collect()
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// An `in_use` run of `task` of `kind` (`code` with its own repository on `makiba/<task>`, or
/// `document`), the worker's key, and the stand-ins: the other reader logged in and answering
/// `OTHER_OK`, the same model answering `SAME_OK`.
fn org(task: &str, kind: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = if kind == "code" {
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
        worktree
    } else {
        let d = root.join("docs").join(task);
        std::fs::create_dir_all(d.join("out")).unwrap();
        d
    };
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
             VALUES (?1, ?2, ?3, 'fake', 'the brief', ?4, 'verified')",
            rusqlite::params![run, spawn, kind, worktree.to_string_lossy()],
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
    stand_in(&other, 0, OTHER_OK);
    stand_in(&same, 0, SAME_OK);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn design(&self) -> Response {
        self.call(
            &self.worker,
            "review",
            json!({"kind": "design", "note": NOTE}),
        )
    }

    /// The findings the reader answers with from now on.
    fn findings(&self, blocker: u32, major: u32) {
        std::fs::write(
            self.other.with_extension("findings"),
            format!("blocker={blocker} major={major} minor=0"),
        )
        .unwrap();
    }

    /// The payloads of this task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, &self.task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect()
    }

    fn started(&self, mode: &str) -> usize {
        self.events("codex_round_started")
            .iter()
            .filter(|p| p["mode"] == json!(mode))
            .count()
    }
}

fn denied(r: &Response, kind: ErrorKind) -> (String, String) {
    match r {
        Err(e) if e.kind == kind => (e.message.clone(), e.hint.clone()),
        other => panic!("expected {kind:?}, got {other:?}"),
    }
}

/// The keys of those who set allowances and answer questions.
struct Keys {
    secretary: String,
    person: String,
    operator: String,
}

fn keys(o: &Org) -> Keys {
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    Keys {
        secretary: issue_key(&w, Role::Secretary, "secretary", None, None).unwrap(),
        person: issue_key(&w, Role::Person, "person", None, None).unwrap(),
        operator: issue_key(&w, Role::Person, "operator", None, None).unwrap(),
    }
}

impl Org {
    fn diff(&self) -> Response {
        self.call(&self.worker, "review", json!({"kind": "diff"}))
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// An entry of the task, added by the secretary, asking for `rounds` rounds of `kind` in
    /// all; returns its id.
    fn ask(&self, k: &Keys, kind: &str, rounds: Value, why: &str) -> i64 {
        let shown = rounds
            .as_str()
            .map_or_else(|| rounds.to_string(), String::from);
        let question = format!("Allow {shown} {kind} review rounds in all ({why})?");
        let args = json!({"action": "add", "task": self.task, "question": question,
                          "review_rounds": rounds, "review_kind": kind});
        self.call(&k.secretary, "pending", args)
            .unwrap_or_else(|e| panic!("add: {e:?}"))["id"]
            .as_i64()
            .unwrap()
    }

    /// An answer entered with `key`; the person and the operator use the command, not the tool.
    fn answer(&self, key: &str, tool: bool, id: i64, answer: &str) {
        let args = json!({"id": id, "answer": answer, "decided_by": "person"});
        self.door
            .handle(Some(key), "answer", args, None, tool)
            .unwrap_or_else(|e| panic!("answer {id}: {e:?}"));
    }

    fn caps(&self) -> Vec<Value> {
        self.events("codex_round_cap_changed")
    }

    /// Runs the five diff rounds a task has without asking, the last two on new heads, then
    /// sees a sixth on a new head refused; returns that head.
    fn five_diff_rounds(&self) -> String {
        self.commit("a.txt");
        for round in 1..=3 {
            assert_eq!(self.diff().unwrap()["round"], round);
        }
        for (round, name) in [(4, "b.txt"), (5, "c.txt")] {
            self.commit(name);
            assert_eq!(self.diff().unwrap()["round"], round);
        }
        let head = self.commit("d.txt");
        self.denied_round(&self.diff());
        assert_eq!(self.started("diff"), 5);
        head
    }

    /// The worker's call was refused as past its rounds.
    fn denied_round(&self, r: &Response) {
        let (m, _) = denied(r, ErrorKind::Conflict);
        assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
    }
}

#[test]
fn the_persons_yes_runs_the_next_diff_round_with_no_other_call() {
    let o = org("yr1", "code");
    let k = keys(&o);
    let d = o.five_diff_rounds();

    let yes = o.ask(&k, "diff", json!(7), "two findings are open");
    o.answer(&k.person, false, yes, "yes");
    // No allowance is set by anyone after the answer: the yes itself raised it.
    let v = o.diff().unwrap();
    assert_eq!(v["round"], 6, "{v}");
    assert_eq!(v["head"], d, "{v}");
    assert_eq!(v["allowed"], 7, "{v}");
    let c = o.caps();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["mode"], "diff", "{c:?}");
    assert_eq!(c[0]["allowed"], 7, "{c:?}");
    assert_eq!(c[0]["pending"], yes, "{c:?}");

    // Up to the number the question named, and no further.
    o.commit("e.txt");
    assert_eq!(o.diff().unwrap()["round"], 7);
    o.commit("f.txt");
    o.denied_round(&o.diff());
    assert_eq!(o.started("diff"), 7);
}

#[test]
fn a_yes_that_is_not_the_persons_own_raises_nothing() {
    let o = org("yr2", "code");
    let k = keys(&o);
    o.five_diff_rounds();

    let by_operator = o.ask(&k, "diff", json!(7), "the operator answers");
    o.answer(&k.operator, false, by_operator, "yes");
    let by_secretary = o.ask(&k, "diff", json!(7), "the secretary enters it");
    o.answer(&k.secretary, true, by_secretary, "yes");
    let no = o.ask(&k, "diff", json!(7), "the person says no");
    o.answer(&k.person, false, no, "no");

    assert!(o.caps().is_empty(), "{:?}", o.caps());
    o.denied_round(&o.diff());
    assert_eq!(o.started("diff"), 5);
}

#[test]
fn the_persons_yes_to_design_rounds_runs_the_next_design_round() {
    let o = org("yr3", "code");
    let k = keys(&o);
    o.findings(1, 0);
    for round in 1..=3 {
        assert_eq!(o.design().unwrap()["round"], round);
    }
    o.denied_round(&o.design());

    let yes = o.ask(&k, "design", json!(4), "one finding is open");
    o.answer(&k.person, false, yes, "yes");
    let v = o.design().unwrap();
    assert_eq!(v["round"], 4, "{v}");
    let c = o.caps();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["mode"], "design", "{c:?}");
    assert_eq!(c[0]["allowed"], 4, "{c:?}");
    assert_eq!(c[0]["pending"], yes, "{c:?}");
    o.denied_round(&o.design());
    assert_eq!(o.started("design"), 4);
    // The reader was called for each round that ran, and for no refused one.
    assert_eq!(reviews(&o.other).len(), 4);
}

#[test]
fn a_yes_to_unlimited_rounds_lifts_the_cap() {
    let o = org("yr4", "code");
    let k = keys(&o);
    o.five_diff_rounds();
    let yes = o.ask(&k, "diff", json!("unlimited"), "a long task");
    o.answer(&k.person, false, yes, "yes");
    let c = o.caps();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["allowed"], "unlimited", "{c:?}");
    let v = o.diff().unwrap();
    assert_eq!(v["round"], 6, "{v}");
    assert_eq!(v["allowed"], "unlimited", "{v}");

    // An allowance already unlimited is not lowered by a later yes to a number.
    let eight = o.ask(&k, "diff", json!(8), "a number after unlimited");
    o.answer(&k.person, false, eight, "yes");
    assert_eq!(o.caps().len(), 1, "{:?}", o.caps());
    o.commit("e.txt");
    let v = o.diff().unwrap();
    assert_eq!(v["round"], 7, "{v}");
    assert_eq!(v["allowed"], "unlimited", "{v}");
}

#[test]
fn a_yes_to_no_more_rounds_than_allowed_changes_nothing() {
    let o = org("yr5", "code");
    let k = keys(&o);
    o.five_diff_rounds();
    let seven = o.ask(&k, "diff", json!(7), "two findings are open");
    o.answer(&k.person, false, seven, "yes");
    assert_eq!(o.caps().len(), 1);

    let six = o.ask(&k, "diff", json!(6), "fewer than before");
    o.answer(&k.person, false, six, "yes");
    let again = o.ask(&k, "diff", json!(7), "the same again");
    o.answer(&k.person, false, again, "yes");
    let c = o.caps();
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["pending"], seven, "{c:?}");

    let v = o.diff().unwrap();
    assert_eq!(v["round"], 6, "{v}");
    assert_eq!(v["allowed"], 7, "{v}");
}

#[test]
fn the_secretary_is_not_told_to_raise_the_allowance_after_the_yes() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md");
    let skill = std::fs::read_to_string(&p).unwrap();
    assert!(skill.contains("review_rounds"), "the section is gone");
    assert!(
        !skill.contains("After their yes: mcp__makiba__review"),
        "{} still has the secretary raise the allowance after the person's yes",
        p.display()
    );
    assert!(
        !skill.contains("in the review call"),
        "{} still has the secretary call review for design rounds after the yes",
        p.display()
    );
}
