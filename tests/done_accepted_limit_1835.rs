//! Issue 1835: `report done` goes through when the person themself accepted, for that very head,
//! every finding its last diff review left open.
//!
//! - `pending add` with `limit`, `head` and `findings` records the whole list of the review's open
//!   `[Blocker]` and `[Major]` lines and the review itself in `accepts_limit`; a part of the list,
//!   or another permission beside it, is refused.
//! - `report done` is taken on the person's own yes to that list, for the reviewed head only and
//!   only while that review is the last one. It is marked, and makibad pushes nothing for it.
//! - The close of such a task needs the limit and the answer that decides now.
//!
//! The door runs in this process on the stand-in base; the "other" reader is a stand-in script
//! that answers as `codex exec --json` does. The fixture follows tests/review_gate.rs: the project
//! `p` is a git repository whose `main` is at a local bare origin, and each test has its own run,
//! worktree and state folder. A landing is a `pr_opened` and a `pr_merged` event, as the PR watch
//! writes them.

mod common;

use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::pending::PendingContext;
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const BLOCKER: &str = "[Blocker] a.txt:1 - broken - fix it";
const MAJOR: &str = "[Major] a.txt:2 - weak - mend it";
const LIMIT: &str = "a.txt is broken on an old system";
const REASON: &str = "the person takes the head as it is";
/// How a refusal of what may not stand beside accepted findings begins.
const RULE: &str = "an entry that accepts a review's findings takes";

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
        common::makibad::process_knowledge();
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
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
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

/// A stand-in reader at `path`: logged in, it reads the diff once and answers `text`.
fn reader(path: &Path, text: &str) {
    let read = json!({"type": "item.completed", "item": {"type": "command_execution",
        "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}});
    let said = json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}});
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\nprintf '%s\\n' '{read}'\nprintf '%s\\n' '{said}'\n"
    );
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    worker: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, and the keys of its
/// worker, the secretary and the person.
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
            params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let name = format!("w-{task}");
    let worker = issue_key(&w, Role::Worker, &name, Some(run), Some(&spawn)).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let base = Arc::new(Stub::new());
    base.launch(&LaunchSpec {
        argv: vec!["sleep".into(), "60".into()],
        cwd: "/".into(),
        name,
        tags: BTreeMap::from([
            ("makiba.role".to_string(), "worker".to_string()),
            ("makiba.task_id".to_string(), task.to_string()),
        ]),
        env: BTreeMap::new(),
        unset: vec![],
    })
    .unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    reader(&other, "FINDINGS: blocker=0 major=0 minor=0");
    reader(&same, "FINDINGS: blocker=0 major=0 minor=0");
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        base,
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        person,
        secretary,
        worker,
        other,
    }
}

/// An organization whose worker committed one head, on which the diff review found `BLOCKER` and
/// `MAJOR`, with `report done` refused; and that head.
fn refused(task: &str) -> (Org, String) {
    let o = org(task);
    let head = o.commit("a.txt");
    o.review(&format!(
        "{BLOCKER}\n{MAJOR}\nFINDINGS: blocker=1 major=1 minor=0"
    ));
    o.not_done(&head);
    (o, head)
}

impl Org {
    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn writer(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// A diff review of the committed head that answers `text`; its command's id.
    fn review(&self, text: &str) -> i64 {
        reader(&self.other, text);
        let v = self
            .call(&self.worker, "review", json!({"kind": "diff"}))
            .unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        self.conn()
            .query_row(
                "SELECT max(id) FROM commands WHERE verb = 'review' AND status = 'done'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn report(&self, text: &str) -> Response {
        self.call(
            &self.worker,
            "report",
            json!({"state": "done", "task": self.task, "text": text,
                   "lessons": "Lessons: none matched"}),
        )
    }

    fn done(&self, head: &str) -> Response {
        self.report(&format!("built at {head}"))
    }

    /// `report done` at `head` is refused over the blocker.
    fn not_done(&self, head: &str) {
        self.not_reported(&format!("built at {head}"));
    }

    fn not_reported(&self, text: &str) {
        let e = self.report(text).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(e.message.contains("your last diff review found"), "{e:?}");
        assert!(self.reported().is_none());
    }

    /// The payload of the worker's newest done report.
    fn reported(&self) -> Option<Value> {
        let text: Option<String> = self
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE id = (SELECT max(id) FROM events
                   WHERE kind = 'worker_reported' AND json_extract(payload_json, '$.state') = 'done')",
                [],
                |r| r.get(0),
            )
            .ok();
        text.map(|t| serde_json::from_str(&t).unwrap())
    }

    /// The secretary's add of `question` with the five parts and `more`, whose null takes a part
    /// out.
    fn add(&self, question: &str, more: Value) -> Response {
        let mut args = json!({"action": "add", "task": self.task, "question": question,
            "background": "the last diff review left findings",
            "if_yes": format!("yes to: {question}"), "if_no": "the task stays open",
            "recommend": "yes", "why": REASON});
        for (k, v) in more.as_object().unwrap() {
            if v.is_null() {
                args.as_object_mut().unwrap().remove(k);
            } else {
                args[k] = v.clone();
            }
        }
        self.call(&self.secretary, "pending", args)
    }

    /// The add of the entry that accepts `limit` for `head`, with `more`.
    fn add_limit(&self, limit: &str, head: &str, more: Value) -> Response {
        let mut all = json!({"limit": limit, "head": head});
        for (k, v) in more.as_object().unwrap() {
            all[k] = v.clone();
        }
        self.add(&question(&self.task, limit, head), all)
    }

    /// The entry that accepts `findings` of the review of `head` as `limit`; its id.
    fn ask(&self, limit: &str, head: &str, findings: &[&str]) -> i64 {
        let r = self.add_limit(limit, head, json!({"findings": findings}));
        assert!(
            r.is_ok(),
            "an entry that names every open finding is taken: {r:?}"
        );
        r.unwrap()["id"].as_i64().unwrap()
    }

    /// An entry holding `accepts` written straight into the ledger, as no add would; its id.
    fn written(&self, head: &str, accepts: Value) -> i64 {
        let w = self.writer();
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', ?2, ?3)",
                params![
                    self.task,
                    question(&self.task, LIMIT, head),
                    json!({"why": REASON, "accepts_limit": accepts}).to_string()
                ],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    fn answer(&self, id: i64, answer: &str) {
        self.call(&self.person, "answer", json!({"id": id, "answer": answer}))
            .unwrap();
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.writer()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(&self.task),
                ..Default::default()
            })
            .unwrap()
    }

    /// A later diff round of `head` that was started and has no end.
    fn round_started(&self, head: &str) -> i64 {
        self.event(
            "codex_round_started",
            json!({"task": self.task, "mode": "diff", "round": 2, "head": head,
                   "ended_recorded": true}),
        )
    }

    /// The end of the round `started`, whose answer was never recorded.
    fn round_ended(&self, started: i64) {
        self.event(
            "codex_round_ended",
            json!({"task": self.task, "mode": "diff", "started": started, "verdict": "passed",
                   "counted": true}),
        );
    }

    /// The person's own merge of the run's pull request at `head`, whose commits are at origin.
    fn landed(&self, head: &str) {
        let origin = root().join("origin.git");
        git(
            &self.worktree,
            &[
                "push",
                "-q",
                &origin.to_string_lossy(),
                &format!("HEAD:refs/heads/makiba/{}", self.task),
            ],
        );
        git(&root().join("repos/p"), &["fetch", "-q", "origin"]);
        self.event(
            "pr_opened",
            json!({"repo": "o/n", "pr": 7, "head_oid": head}),
        );
        self.event(
            "pr_merged",
            json!({"repo": "o/n", "pr": 7, "title": "t", "merged_at": "2026-12-01T00:00:00Z",
                   "merge_commit": "2".repeat(40), "task_id": self.task, "merged_by": null,
                   "head_oid": head, "merged_via": "hand"}),
        );
    }

    fn close(&self, pending: i64) -> Response {
        self.call(
            &self.secretary,
            "close",
            json!({"task_id": self.task, "limit": LIMIT, "reason": REASON, "pending": pending}),
        )
    }

    fn not_closed(&self, r: Response) {
        let e = r.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert_ne!(self.status(), "completed");
    }

    fn status(&self) -> String {
        self.conn()
            .query_row(
                "SELECT status FROM runs WHERE task_id = ?1",
                [&self.task],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn context(&self, id: i64) -> Value {
        let text: String = self
            .conn()
            .query_row(
                "SELECT context_json FROM pending WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    fn entries(&self) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }
}

/// makibad's form of the question that accepts `limit` of `task` for `head`, word for word.
fn question(task: &str, limit: &str, head: &str) -> String {
    format!(
        "Accept as a known limit of {task} and close it as completed once head {} lands by your \
         own merge: {limit}",
        &head[..7]
    )
}

fn message(r: Response) -> String {
    r.unwrap_err().message
}

/// 1. The Issue: the person accepted every finding, and `report done` is taken. Nothing is pushed
///    by makibad for it.
#[test]
fn report_done_is_taken_once_the_person_accepted_every_open_finding() {
    let (o, head) = refused("da1");
    let id = o.ask(LIMIT, &head, &[MAJOR, BLOCKER]);
    // Asked is not answered.
    o.not_done(&head);
    o.answer(id, "yes");

    let r = o.done(&head);
    assert!(r.is_ok(), "{r:?}");
    let reported = o.reported().unwrap();
    assert_eq!(reported["head"], json!(head), "{reported}");
    assert_eq!(reported["pending_id"], json!(id), "{reported}");
    let mark = &reported["accepted_limit"];
    assert_eq!(mark["pending"], json!(id), "{reported}");
    assert_eq!(mark["head"], json!(head), "{reported}");
    assert_eq!(mark["findings"], json!([BLOCKER, MAJOR]), "{reported}");
    assert_eq!(o.status(), "review");
    let (body, pushes): (String, i64) = o
        .conn()
        .query_row(
            "SELECT (SELECT body FROM messages WHERE kind = 'report_done'),
                    (SELECT count(*) FROM commands WHERE verb = 'push')",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(body.contains(&format!("pending entry {id}")), "{body}");
    assert!(body.contains("does not push the head"), "{body}");
    assert_eq!(pushes, 0, "makibad pushes no head with accepted findings");
}

/// 2. An entry that leaves a finding out is refused, and one written all the same lifts nothing.
#[test]
fn a_finding_the_entry_does_not_name_still_refuses() {
    let (o, head) = refused("da2");
    let m = message(o.add_limit(LIMIT, &head, json!({"findings": [BLOCKER]})));
    assert!(m.contains(MAJOR), "{m}");
    assert_eq!(o.entries(), 0);
    let review: i64 = o
        .conn()
        .query_row(
            "SELECT max(id) FROM commands WHERE verb = 'review'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let id = o.written(
        &head,
        json!({"task": o.task, "finding": LIMIT, "head": head, "findings": [BLOCKER],
               "review": review}),
    );
    o.answer(id, "yes");
    o.not_done(&head);
}

/// 3. The yes is for the reported head only.
#[test]
fn another_head_is_refused_as_before() {
    let (o, head) = refused("da3");
    let base = git(&o.worktree, &["rev-parse", "HEAD~1"]);
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    o.not_reported("built, with no head named");
    o.not_done(&base);
    let later = o.commit("b.txt");
    o.not_done(&later);
    // The accepted head is named, and the worktree is past it.
    o.not_done(&head);
}

/// 4. A later review of the same head, in the same words, is not the one the person accepted.
#[test]
fn a_later_review_of_the_same_head_refuses_again() {
    let (o, head) = refused("da4");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    o.review(&format!(
        "{BLOCKER}\n{MAJOR}\nFINDINGS: blocker=1 major=1 minor=0"
    ));
    o.not_done(&head);
}

/// 5. Only the person's own standing yes counts.
#[test]
fn a_yes_that_is_not_the_persons_own_a_no_and_a_withdrawal_lift_nothing() {
    let (o, head) = refused("da5");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.call(
        &o.secretary,
        "answer",
        json!({"id": id, "answer": "yes", "decided_by": "person"}),
    )
    .unwrap();
    o.not_done(&head);

    let id = o.ask("another limit", &head, &[BLOCKER, MAJOR]);
    o.answer(id, "no");
    o.not_done(&head);

    let id = o.ask("a third limit", &head, &[BLOCKER, MAJOR]);
    o.call(
        &o.secretary,
        "pending",
        json!({"action": "withdraw", "id": id}),
    )
    .unwrap();
    o.not_done(&head);
}

/// 6. Of two entries over one review the newest answer decides, not the higher id.
#[test]
fn the_newest_answer_over_a_review_decides() {
    let (o, head) = refused("da6");
    let first = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    let second = o.ask("another limit", &head, &[BLOCKER, MAJOR]);
    o.answer(second, "yes");
    o.answer(first, "no");
    o.not_done(&head);

    let (o, head) = refused("da6b");
    let first = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    let second = o.ask("another limit", &head, &[BLOCKER, MAJOR]);
    o.answer(second, "no");
    o.answer(first, "yes");
    let r = o.done(&head);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(
        o.reported().unwrap()["accepted_limit"]["pending"],
        json!(first)
    );
}

/// 7. A later round that runs, or whose answer was lost, stands against the accepted one.
#[test]
fn a_later_round_with_no_recorded_answer_refuses() {
    let (o, head) = refused("da7");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    let started = o.round_started(&head);
    o.not_done(&head);
    o.round_ended(started);
    o.not_done(&head);
}

/// 8. A finding an earlier round left open is one of the list.
#[test]
fn a_finding_carried_from_an_earlier_round_is_named_too() {
    let o = org("da8");
    o.commit("a.txt");
    o.review(&format!("{MAJOR}\nFINDINGS: blocker=0 major=1 minor=0"));
    let head = o.commit("b.txt");
    o.review(&format!(
        "FIX F1: open - still weak\n{BLOCKER}\nFINDINGS: blocker=1 major=0 minor=0"
    ));
    o.not_done(&head);
    let m = message(o.add_limit(LIMIT, &head, json!({"findings": [BLOCKER]})));
    assert!(m.contains(MAJOR), "{m}");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    let r = o.done(&head);
    assert!(r.is_ok(), "{r:?}");
}

/// 9. An entry with no list, as an older makiba wrote it or with the empty list, says nothing of
///    the findings.
#[test]
fn an_entry_that_names_no_finding_lifts_nothing() {
    let (o, head) = refused("da9");
    let id = o.written(
        &head,
        json!({"task": o.task, "finding": LIMIT, "head": head}),
    );
    o.answer(id, "yes");
    o.not_done(&head);

    let id = o.ask("a minor one", &head, &[]);
    assert!(o.context(id)["accepts_limit"].get("findings").is_none());
    o.answer(id, "yes");
    o.not_done(&head);
}

/// 10. A review whose findings cannot be read whole is not accepted.
#[test]
fn a_review_that_does_not_list_what_it_counts_is_not_accepted() {
    // One Blocker more is counted than listed.
    let o = org("da10");
    let head = o.commit("a.txt");
    let review = o.review(&format!("{BLOCKER}\nFINDINGS: blocker=2 major=0 minor=0"));
    assert!(
        o.add_limit(LIMIT, &head, json!({"findings": [BLOCKER]}))
            .is_err()
    );
    let accepts = json!({"task": o.task, "finding": LIMIT, "head": head, "findings": [BLOCKER],
                         "review": review});
    let id = o.written(&head, accepts);
    o.answer(id, "yes");
    o.not_done(&head);

    // One of the open findings holds no text.
    let (o, head) = refused("da10b");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    let changed = o
        .writer()
        .conn()
        .execute(
            "UPDATE commands SET result_json = json_insert(result_json, '$.result.open[#]',
                                                           json('{\"round\":1,\"asked\":null}'))
             WHERE verb = 'review' AND status = 'done'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    o.not_done(&head);
    assert!(
        o.add_limit("another", &head, json!({"findings": [BLOCKER, MAJOR]}))
            .is_err()
    );
}

/// 11. What the add takes, what it stores, and what the person is shown.
#[test]
fn the_entry_holds_the_whole_list_and_shows_it() {
    let (o, head) = refused("da11");
    let m = message(o.add_limit(LIMIT, &head, json!({})));
    assert!(m.contains(BLOCKER) && m.contains(MAJOR), "{m}");
    for findings in [
        json!([BLOCKER, MAJOR, "[Major] a.txt:3 - not one - no"]),
        json!([BLOCKER, BLOCKER]),
        json!([BLOCKER, "[Major] a.txt:2 - weak"]),
        json!("a text"),
        json!([1]),
    ] {
        assert!(
            o.add_limit(LIMIT, &head, json!({"findings": findings}))
                .is_err()
        );
    }
    // No findings without the limit and the head.
    assert!(
        o.add("a question", json!({"findings": [BLOCKER, MAJOR]}))
            .is_err()
    );
    assert_eq!(o.entries(), 0);

    let id = o.ask(LIMIT, &head, &[MAJOR, BLOCKER]);
    let context = o.context(id);
    let accepts = &context["accepts_limit"];
    assert_eq!(accepts["findings"], json!([BLOCKER, MAJOR]), "{context}");
    let review: i64 = o
        .conn()
        .query_row(
            "SELECT max(id) FROM commands WHERE verb = 'review'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(accepts["review"], json!(review), "{context}");
    let own = PendingContext::of(context)
        .own(id, "question", "q")
        .unwrap();
    assert_eq!(own["fixed"]["case"], "landed_limit_findings", "{own}");
    assert_eq!(own["shown"], json!([LIMIT, head, BLOCKER, MAJOR]), "{own}");

    // A review with no Blocker stops no report, so there is nothing to accept for it.
    let o = org("da11b");
    let head = o.commit("a.txt");
    o.review(&format!("{MAJOR}\nFINDINGS: blocker=0 major=1 minor=0"));
    assert!(
        o.add_limit(LIMIT, &head, json!({"findings": [MAJOR]}))
            .is_err()
    );
    let r = o.done(&head);
    assert!(r.is_ok(), "{r:?}");
    assert!(o.reported().unwrap().get("accepted_limit").is_none());
}

/// 12. The yes grants nothing its words do not say, and can close: no other permission and no
///     unusable reason, on a new entry or on one that is open.
#[test]
fn the_entry_carries_no_other_permission_and_a_reason_the_close_can_take() {
    let (o, head) = refused("da12");
    let list = json!([BLOCKER, MAJOR]);
    let others = [
        json!({"review_rounds": 9}),
        json!({"edits_tests": ["tests/a.rs"]}),
        json!({"stop_kind": "design"}),
        json!({"stop_line": "gate"}),
        json!({"why": "one\ntwo"}),
    ];
    // A limit that names the rounds and the file, so only the rule under test refuses them.
    let limit = "tests/a.rs needs 9 rounds";
    for more in others.iter().chain([&json!({"why": null})]) {
        let mut more = more.clone();
        more["findings"] = list.clone();
        let m = message(o.add_limit(limit, &head, more.clone()));
        assert!(m.contains(RULE), "{more}: {m}");
    }
    assert_eq!(o.entries(), 0);

    let id = o.ask(limit, &head, &[BLOCKER, MAJOR]);
    let before = o.context(id);
    for more in &others {
        // Without the limit, as an add of the same question, and with it.
        let m = message(o.add(&question(&o.task, limit, &head), more.clone()));
        assert!(m.contains(RULE), "{more}: {m}");
        let mut more = more.clone();
        more["findings"] = list.clone();
        let m = message(o.add_limit(limit, &head, more.clone()));
        assert!(m.contains(RULE), "{more}: {m}");
    }
    assert_eq!(o.context(id), before);
    // An add that leaves the reason out keeps the one the entry has.
    let r = o.add(
        &question(&o.task, limit, &head),
        json!({"why": null, "background": "more of it"}),
    );
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.context(id)["why"], json!(REASON));
}

/// 13. The same yes closes the task once that head landed; without the limit nothing does.
#[test]
fn the_deciding_yes_closes_the_task_with_its_limit() {
    let (o, head) = refused("da13");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    o.done(&head).unwrap();
    o.landed(&head);
    let plain = o.call(&o.secretary, "close", json!({"task_id": o.task}));
    o.not_closed(plain);
    let r = o.close(id);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.status(), "completed");
}

/// 14. A yes that a later no replaced closes nothing, with a done report or without one.
#[test]
fn a_yes_a_later_no_replaced_does_not_close_the_task() {
    for (task, reported) in [("da14", true), ("da14b", false)] {
        let (o, head) = refused(task);
        let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
        let other = o.ask("another limit", &head, &[BLOCKER, MAJOR]);
        o.answer(id, "yes");
        if reported {
            o.done(&head).unwrap();
        }
        o.answer(other, "no");
        o.landed(&head);
        o.not_closed(o.close(id));
    }
}

/// 15. A diff round that started after the accepted review stands against the close while it runs,
///     and after its answer was lost.
#[test]
fn a_later_round_with_no_recorded_answer_stops_the_close() {
    let (o, head) = refused("da15");
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    o.done(&head).unwrap();
    o.landed(&head);
    let started = o.round_started(&head);
    o.not_closed(o.close(id));
    o.round_ended(started);
    o.not_closed(o.close(id));
}

/// 16. The second question closes a task reported done over accepted findings only when the person
///     was asked it after that report.
#[test]
fn a_second_question_counts_only_when_asked_after_the_report() {
    let (o, head) = refused("da16");
    let second = format!(
        "Accept as a known limit of {} and close it as completed: {LIMIT}",
        o.task
    );
    let id = o.ask(LIMIT, &head, &[BLOCKER, MAJOR]);
    o.answer(id, "yes");
    let early = o.add(&second, json!({})).unwrap()["id"].as_i64().unwrap();
    o.done(&head).unwrap();
    o.answer(early, "yes");
    o.landed(&head);
    o.not_closed(o.close(early));

    let late = o.add(&second, json!({"if_yes": "it closes now"})).unwrap()["id"]
        .as_i64()
        .unwrap();
    assert!(late > early);
    o.answer(late, "yes");
    let r = o.close(late);
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(o.status(), "completed");
}
