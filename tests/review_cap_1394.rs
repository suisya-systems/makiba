//! Issue 1394: no diff round past five in total, and no diff allowance past five set by the
//! secretary, without the person's own yes to a question that says how many rounds.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is; the person and the operator answer with keys of their own. No model is called: the
//! readers are stand-in scripts this test writes (the same shape as tests/review_unread_head.rs).
//! Each test has its own run, worktree and state folder; nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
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
        git(&repo, &["add", "file.txt"]);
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
        }
        root
    })
}

/// What the "other" stand-in does when asked to review.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"[Major] file.txt:1 - a finding - a fix\nFINDINGS: blocker=0 major=1 minor=0"}}'"#;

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
    same: PathBuf,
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
        same,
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
    /// `key` sets the task's diff allowance, naming a pending entry when `pending` is given.
    fn set(&self, key: &str, allowed: Value, pending: Option<i64>) -> Response {
        let mut args = json!({"task": self.task, "kind": "diff", "allowed": allowed,
                              "reason": "the findings are not closed"});
        if let Some(id) = pending {
            args["pending"] = json!(id);
        }
        self.call(key, "review", args)
    }

    /// `pending add` by the secretary.
    fn add(&self, k: &Keys, task: &str, question: &str, more: Value) -> Response {
        let mut args = json!({"action": "add", "task": task, "question": question});
        for (name, v) in more.as_object().unwrap() {
            args[name] = v.clone();
        }
        self.call(&k.secretary, "pending", args)
    }

    /// An entry of `task` asking for `rounds` diff rounds; returns its id.
    fn ask(&self, k: &Keys, task: &str, rounds: Value, why: &str) -> i64 {
        let shown = rounds
            .as_str()
            .map_or_else(|| rounds.to_string(), String::from);
        let question = format!("Allow {shown} diff rounds in all ({why})?");
        self.add(k, task, &question, json!({"review_rounds": rounds}))
            .unwrap()["id"]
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

    /// Another task of the same project, with no launch.
    fn other_task(&self, task: &str) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    }

    fn caps(&self) -> Vec<Value> {
        self.events("codex_round_cap_changed")
    }
}

/// Refused as past the cap: the message names the cap and how to pass it, and nothing is written.
fn past_the_cap(o: &Org, r: Response) {
    let before = o.caps().len();
    let (m, h) = denied(&r, ErrorKind::Denied);
    let said = format!("{m} {h}");
    assert!(said.contains("5 diff rounds"), "{said}");
    assert!(said.contains("review_rounds"), "{said}");
    assert_eq!(o.caps().len(), before);
}

#[test]
fn the_secretary_raises_to_five_alone_and_not_past_it_without_an_entry() {
    let o = org("rc1", "code");
    let k = keys(&o);
    let v = o.set(&k.secretary, json!(5), None).unwrap();
    assert_eq!(v["allowed"], 5, "{v}");
    // An entry named at or below five is not recorded: five needs none.
    o.set(&k.secretary, json!(4), Some(999)).unwrap();
    let c = o.caps();
    assert_eq!(c.len(), 2, "{c:?}");
    assert!(c.iter().all(|p| p.get("pending").is_none()), "{c:?}");

    let r = o.set(&k.secretary, json!(6), None);
    past_the_cap(&o, r);
    let r = o.set(&k.secretary, json!("unlimited"), None);
    past_the_cap(&o, r);
    let r = o.set(&k.secretary, json!(6), Some(999));
    past_the_cap(&o, r);

    // The design allowance has a cap of its own (Issue 1651).
    let r = o.call(
        &k.secretary,
        "review",
        json!({"task": o.task, "kind": "design", "allowed": 6, "reason": "design"}),
    );
    denied(&r, ErrorKind::Denied);
}

#[test]
fn only_the_persons_yes_of_the_same_task_for_that_many_passes_the_cap() {
    let o = org("rc2", "code");
    let k = keys(&o);
    o.other_task("rc2other");

    let open = o.ask(&k, &o.task, json!(7), "still open");
    let r = o.set(&k.secretary, json!(6), Some(open));
    past_the_cap(&o, r);

    let by_operator = o.ask(&k, &o.task, json!(7), "the operator answers");
    o.answer(&k.operator, false, by_operator, "yes");
    let by_secretary = o.ask(&k, &o.task, json!(7), "the secretary enters it");
    o.answer(&k.secretary, true, by_secretary, "yes");
    let no = o.ask(&k, &o.task, json!(7), "the person says no");
    o.answer(&k.person, false, no, "no");
    let of_another = o.ask(&k, "rc2other", json!(7), "another task");
    o.answer(&k.person, false, of_another, "yes");
    let unmarked = o
        .add(&k, &o.task, "Approve the design of 7 parts?", json!({}))
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    o.answer(&k.person, false, unmarked, "yes");
    for id in [by_operator, by_secretary, no, of_another, unmarked] {
        let r = o.set(&k.secretary, json!(6), Some(id));
        past_the_cap(&o, r);
    }

    let yes = o.ask(&k, &o.task, json!(7), "the last two findings");
    o.answer(&k.person, false, yes, "yes");
    for too_many in [json!(8), json!("unlimited")] {
        let r = o.set(&k.secretary, too_many, Some(yes));
        past_the_cap(&o, r);
    }
    let v = o.set(&k.secretary, json!(7), Some(yes)).unwrap();
    assert_eq!(v["allowed"], 7, "{v}");
    let c = o.caps();
    assert_eq!(c.last().unwrap()["pending"], yes, "{c:?}");
    // The same entry named again grants no more than its number.
    o.set(&k.secretary, json!(6), Some(yes)).unwrap();
    // Past five, every raise names the entry, also one that goes back up.
    let r = o.set(&k.secretary, json!(7), None);
    past_the_cap(&o, r);

    let unlimited = o.ask(&k, &o.task, json!("unlimited"), "a long task");
    o.answer(&k.person, false, unlimited, "yes");
    let v = o
        .set(&k.secretary, json!("unlimited"), Some(unlimited))
        .unwrap();
    assert_eq!(v["allowed"], "unlimited", "{v}");
    assert_eq!(o.caps().last().unwrap()["pending"], unlimited);
}

#[test]
fn an_entry_whose_question_does_not_name_its_rounds_is_refused() {
    let o = org("rc3", "code");
    let k = keys(&o);
    for question in [
        "Allow more diff rounds?",
        "Allow 70 diff rounds?",
        "Allow more diff rounds?\nThat is 7.",
    ] {
        let r = o.add(&k, &o.task, question, json!({"review_rounds": 7}));
        let (m, _) = denied(&r, ErrorKind::Usage);
        assert!(m.contains('7'), "{question}: {m}");
    }
    for rounds in [json!(5), json!(0), json!("many")] {
        let r = o.add(
            &k,
            &o.task,
            "Allow 5 or 0 or many diff rounds?",
            json!({"review_rounds": rounds}),
        );
        denied(&r, ErrorKind::Usage);
    }
    // What the person reads first, the plain question, names the number too.
    let plain = |q: &str| {
        json!({"question": q, "if_yes": "more reviews", "if_no": "land it as it is",
               "recommend": "yes", "why": "two findings are open"})
    };
    let question = "Allow 7 diff rounds?";
    let r = o.add(
        &k,
        &o.task,
        question,
        json!({"review_rounds": 7, "plain": plain("May the reviews go on?")}),
    );
    denied(&r, ErrorKind::Usage);
    o.add(&k, &o.task, question, json!({"review_rounds": 7}))
        .unwrap();
    // A later add of the same open question is checked against the entry as it would become.
    let r = o.add(
        &k,
        &o.task,
        question,
        json!({"plain": plain("May the reviews go on?")}),
    );
    denied(&r, ErrorKind::Usage);
    let r = o.add(&k, &o.task, question, json!({"review_rounds": 8}));
    denied(&r, ErrorKind::Usage);
    o.add(
        &k,
        &o.task,
        question,
        json!({"plain": plain("May there be up to 7 reviews in all?")}),
    )
    .unwrap();
}

#[test]
fn no_sixth_round_starts_without_the_persons_yes() {
    let o = org("rc4", "code");
    let k = keys(&o);
    o.commit("a.txt");
    for round in 1..=3 {
        assert_eq!(o.diff().unwrap()["round"], round);
    }
    // Below five an unread head still gets its one round.
    for (round, name) in [(4, "b.txt"), (5, "c.txt")] {
        o.commit(name);
        assert_eq!(o.diff().unwrap()["round"], round);
    }
    let d = o.commit("d.txt");
    let r = o.diff();
    let (m, h) = denied(&r, ErrorKind::Conflict);
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
    assert!(h.contains("report") && h.contains("secretary"), "{h}");
    assert!(h.contains("findings"), "{h}");
    assert_eq!(reviews(&o.other).len(), 5);
    assert_eq!(o.started("diff"), 5);

    let yes = o.ask(
        &k,
        &o.task,
        json!(6),
        "the new commit; open: [Major] file.txt:1 - a finding - a fix",
    );
    o.answer(&k.person, false, yes, "yes");
    o.set(&k.secretary, json!(6), Some(yes)).unwrap();
    let v = o.diff().unwrap();
    assert_eq!(v["round"], 6, "{v}");
    assert_eq!(v["head"], d, "{v}");

    // The number the person agreed to is where it stops, for a new head too.
    o.commit("e.txt");
    let r = o.diff();
    let (m, _) = denied(&r, ErrorKind::Conflict);
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
    assert_eq!(reviews(&o.other).len(), 6);
    assert_eq!(o.started("diff"), 6);
    assert!(reviews(&o.same).is_empty(), "the fallback ran");
}

#[test]
fn the_persons_own_raise_needs_no_entry() {
    let o = org("rc5", "code");
    let k = keys(&o);
    let v = o
        .door
        .handle(
            Some(&k.person),
            "review",
            json!({"task": o.task, "allowed": 8, "reason": "go on"}),
            None,
            false,
        )
        .unwrap();
    assert_eq!(v["allowed"], 8, "{v}");
    o.commit("a.txt");
    for round in 1..=6 {
        assert_eq!(o.diff().unwrap()["round"], round);
    }
}

#[test]
fn an_older_allowance_past_five_stays_and_is_not_raised_without_a_yes() {
    let o = org("rc6", "code");
    let k = keys(&o);
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    w.append_event(&NewEvent {
        kind: "codex_round_cap_changed",
        actor: Some("secretary"),
        payload: Some(
            &json!({"task": o.task, "mode": "diff", "allowed": 7, "previous": 3,
                              "reason": "set before the cap"}),
        ),
        run_task_id: Some(&o.task),
        ..Default::default()
    })
    .unwrap();
    drop(w);
    o.commit("a.txt");
    for round in 1..=7 {
        assert_eq!(o.diff().unwrap()["round"], round);
    }
    o.commit("b.txt");
    let r = o.diff();
    let (m, _) = denied(&r, ErrorKind::Conflict);
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
    assert_eq!(o.started("diff"), 7);
    let r = o.set(&k.secretary, json!(8), None);
    past_the_cap(&o, r);
}
