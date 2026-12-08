//! Issue 1651: a design gets up to three review rounds without asking. A round with no Blocker and
//! no Major lets makibad approve it as before; the newest round is the one judged; and no fourth
//! round runs without the person's own yes to a question that says how many design rounds.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is; the person and the operator answer with keys of their own. No model is called: the
//! readers are stand-in scripts this test writes (the same shape as tests/review_cap_1394.rs).
//! Each test has its own run, worktree and state folder; nothing waits on a clock.

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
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
    /// `key` sets the task's allowance of `kind`, naming a pending entry when `pending` is given.
    fn set(&self, key: &str, kind: &str, allowed: Value, pending: Option<i64>) -> Response {
        let mut args = json!({"task": self.task, "kind": kind, "allowed": allowed,
                              "reason": "the findings are not closed"});
        if let Some(id) = pending {
            args["pending"] = json!(id);
        }
        self.call(key, "review", args)
    }

    /// `pending add` by the secretary.
    fn add(&self, k: &Keys, question: &str, more: Value) -> Response {
        let mut args = json!({"action": "add", "task": self.task, "question": question});
        for (name, v) in more.as_object().unwrap() {
            args[name] = v.clone();
        }
        self.call(&k.secretary, "pending", args)
    }

    /// An entry asking for `rounds` rounds of `kind`; returns its id.
    fn ask(&self, k: &Keys, kind: &str, rounds: Value, why: &str) -> i64 {
        let shown = rounds
            .as_str()
            .map_or_else(|| rounds.to_string(), String::from);
        let question = format!("Allow {shown} {kind} review rounds in all ({why})?");
        let more = json!({"review_rounds": rounds, "review_kind": kind});
        self.add(k, &question, more)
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

    /// The design question of the task, added and escalated by the secretary.
    fn escalate_design(&self, k: &Keys) -> Value {
        let more = json!({
            "background": "the design is written and reviewed",
            "if_yes": "the worker makes the test commit",
            "if_no": "the worker changes the design",
            "recommend": "yes",
            "why": "it is small",
            "stop_kind": "design",
            "recommend_answer": "yes",
        });
        let id = self.add(k, "Approve the design?", more).unwrap()["id"]
            .as_i64()
            .unwrap();
        self.call(
            &k.secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        )
        .unwrap_or_else(|e| panic!("escalate {id}: {e:?}"))
    }

    /// An event of this task written as an older or an unfinished call leaves it.
    fn event(&self, kind: &str, actor: &str, payload: Value) {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some(actor),
            payload: Some(&payload),
            run_task_id: Some(&self.task),
            ..Default::default()
        })
        .unwrap();
    }

    fn caps(&self) -> Vec<Value> {
        self.events("codex_round_cap_changed")
    }

    /// Runs the three rounds a task has without asking, then sees the fourth refused.
    fn three_rounds_and_no_fourth(&self) {
        for round in 1..=3 {
            let v = self.design().unwrap();
            assert_eq!(v["verdict"], "passed", "{v}");
            assert_eq!(v["round"], round, "{v}");
            assert_eq!(v["allowed"], 3, "{v}");
        }
        let (m, h) = denied(&self.design(), ErrorKind::Conflict);
        assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
        assert!(h.contains("person's yes"), "{h}");
        assert_eq!(self.started("design"), 3);
        assert_eq!(reviews(&self.other).len(), 3);
    }
}

/// Refused as past the design cap: the message names it and how to pass it, nothing is written.
fn past_the_cap(o: &Org, r: Response) {
    let before = o.caps().len();
    let (m, h) = denied(&r, ErrorKind::Denied);
    let said = format!("{m} {h}");
    assert!(said.contains("3 design rounds"), "{said}");
    assert!(said.contains("review_rounds"), "{said}");
    assert!(said.contains("review_kind"), "{said}");
    assert_eq!(o.caps().len(), before);
}

#[test]
fn three_design_rounds_run_without_asking_and_a_fourth_does_not() {
    let o = org("dr1", "code");
    o.findings(0, 1);
    o.three_rounds_and_no_fourth();
}

#[test]
fn a_clean_round_after_a_major_is_approved_on_that_round() {
    let o = org("dr2", "code");
    let k = keys(&o);
    o.findings(1, 1);
    assert_eq!(o.design().unwrap()["round"], 1);
    o.findings(0, 0);
    assert_eq!(o.design().unwrap()["round"], 2);
    let v = o.escalate_design(&k);
    assert_eq!(v["status"], "answered", "{v}");
    assert_eq!(v["answered_by"], "makibad", "{v}");
    assert_eq!(v["approved_on"]["round"], 2, "{v}");
}

#[test]
fn a_newer_round_with_no_answer_goes_to_the_person() {
    let o = org("dr3", "code");
    let k = keys(&o);
    assert_eq!(o.design().unwrap()["round"], 1);
    // A round admitted and not answered: still running, or cut off by a restart.
    o.event(
        "codex_round_started",
        "w-dr3",
        json!({"task": o.task, "mode": "design", "round": 2, "allowed": 3}),
    );
    let v = o.escalate_design(&k);
    assert_eq!(v["status"], "escalated", "{v}");
}

#[test]
fn a_major_left_after_the_third_round_goes_to_the_person() {
    let o = org("dr4", "code");
    let k = keys(&o);
    o.findings(0, 1);
    o.three_rounds_and_no_fourth();
    let v = o.escalate_design(&k);
    assert_eq!(v["status"], "escalated", "{v}");
}

#[test]
fn only_the_persons_yes_to_design_rounds_opens_a_fourth() {
    let o = org("dr5", "code");
    let k = keys(&o);
    o.findings(1, 0);
    o.three_rounds_and_no_fourth();
    o.set(&k.secretary, "design", json!(3), None).unwrap();

    past_the_cap(&o, o.set(&k.secretary, "design", json!(4), None));
    past_the_cap(&o, o.set(&k.secretary, "design", json!("unlimited"), None));

    let of_diff = o.ask(&k, "diff", json!(7), "diff rounds only");
    o.answer(&k.person, false, of_diff, "yes");
    let by_operator = o.ask(&k, "design", json!(5), "the operator answers");
    o.answer(&k.operator, false, by_operator, "yes");
    let by_secretary = o.ask(&k, "design", json!(5), "the secretary enters it");
    o.answer(&k.secretary, true, by_secretary, "yes");
    for id in [of_diff, by_operator, by_secretary] {
        past_the_cap(&o, o.set(&k.secretary, "design", json!(4), Some(id)));
    }

    let yes = o.ask(&k, "design", json!(4), "one finding is open");
    o.answer(&k.person, false, yes, "yes");
    past_the_cap(&o, o.set(&k.secretary, "design", json!(5), Some(yes)));
    // A yes to design rounds raises no diff allowance.
    let r = o.set(&k.secretary, "diff", json!(6), Some(yes));
    denied(&r, ErrorKind::Denied);
    o.set(&k.secretary, "design", json!(4), Some(yes)).unwrap();
    assert_eq!(o.caps().last().unwrap()["pending"], yes);
    assert_eq!(o.design().unwrap()["round"], 4);
    denied(&o.design(), ErrorKind::Conflict);
}

#[test]
fn a_question_for_more_design_rounds_says_what_it_asks() {
    let o = org("dr6", "code");
    let k = keys(&o);
    let design = |rounds: Value| json!({"review_rounds": rounds, "review_kind": "design"});
    for (question, more) in [
        ("Allow 3 design review rounds?", design(json!(3))),
        ("Allow 4 more review rounds?", design(json!(4))),
        ("Allow more design review rounds?", design(json!(4))),
        ("Allow design rounds?", json!({"review_kind": "design"})),
        (
            "Allow 6 plan review rounds?",
            json!({"review_rounds": 6, "review_kind": "plan"}),
        ),
        // A yes to more rounds must never read as the person's approval of the design.
        (
            "Allow 4 design review rounds?",
            json!({"review_rounds": 4, "review_kind": "design", "stop_kind": "design"}),
        ),
    ] {
        let r = o.add(&k, question, more.clone());
        assert!(
            matches!(&r, Err(e) if e.kind == ErrorKind::Usage),
            "{question} {more}: {r:?}"
        );
    }
    let question = "Allow 4 design review rounds?";
    o.add(&k, question, design(json!(4))).unwrap();
    // A later add of the same open question is checked against the entry as it would become.
    let r = o.add(&k, question, json!({"stop_kind": "design"}));
    denied(&r, ErrorKind::Usage);
    o.add(
        &k,
        "Allow unlimited design review rounds?",
        design(json!("unlimited")),
    )
    .unwrap();
}

#[test]
fn an_older_design_allowance_past_three_counts_only_with_the_persons_word() {
    for (task, allowed) in [("dr7", json!(6)), ("dr8", json!("unlimited"))] {
        let o = org(task, "code");
        o.event(
            "codex_round_cap_changed",
            "secretary",
            json!({"task": o.task, "mode": "design", "allowed": allowed, "previous": 1,
                   "reason": "set before the cap"}),
        );
        o.three_rounds_and_no_fourth();
    }
    // The person's own call needs no entry.
    let o = org("dr9", "code");
    let k = keys(&o);
    o.door
        .handle(
            Some(&k.person),
            "review",
            json!({"task": o.task, "kind": "design", "allowed": 4, "reason": "go on"}),
            None,
            false,
        )
        .unwrap();
    for round in 1..=4 {
        let v = o.design().unwrap();
        assert_eq!(v["round"], round, "{v}");
        assert_eq!(v["allowed"], 4, "{v}");
    }
}

#[test]
fn the_installed_worker_rules_say_the_three_rounds() {
    root();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "call `review` again with the whole fixed design, by yourself",
        "three design rounds in all",
        "no further design round runs without the person's yes",
    ] {
        assert!(text.contains(phrase), "{phrase:?} is missing");
    }
    assert!(
        !text.contains("you have one design round"),
        "the old rule stays"
    );
}
