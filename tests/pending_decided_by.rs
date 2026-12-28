//! Issue 1519: an answer to a pending entry records who decided it (`decided_by`, the enterer's
//! claim) apart from who entered it (`answered_by`, what the key shows), and `pending count` gives
//! the answers of a period by both, and how they compare with the recommendation.
//!
//! 1. Each key's answer, with and without a claim, and a claim that is no one's name.
//! 2. The claim opens nothing: an answer that claims the person decided is taken as its key's.
//!    Where the answer is accepted, the count first shows the claim, so the claim is there for a
//!    gate to read; then the gate is shut, and the person's own key opens the same one. Where the
//!    answer is refused, the entry is left as it was.
//! 3. The count, over entries written here with their times: what is counted, the period, and the
//!    recommendation. An answer recorded without a claim is not known.
//! 4. The other writes of an answer: a prompt's, a second answer, `pass` and `merge refuse`.
//! 5. The `makiba` command, against the door served on the test transport.
//!
//! No wall clock.

use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, BlockKind, EventStream, LaunchSpec, State, Status,
    Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, Response, issue_key, sha256_hex};
use makiba::daemon::prepare::{DESIGN_WAIT, Places, Prepare};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const HEAD: &str = "1111111111111111111111111111111111111111";
const SCREEN: [&str; 5] = [
    "Bash command",
    "  rm build.log",
    "Do you want to proceed?",
    "> 1. Yes",
    "  2. No",
];

/// A base with one worker terminal, of task `t1` (spawn `s1`), blocked on a permission prompt.
/// Every key is taken.
struct Prompted(Stub);

impl Prompted {
    fn terminal() -> Terminal {
        Terminal {
            id: TerminalRef("term-1".into()),
            name: "w-t1".into(),
            tags: BTreeMap::from([
                ("makiba.spawn".to_string(), "s1".to_string()),
                ("makiba.org".to_string(), "/org".to_string()),
                ("makiba.task_id".to_string(), "t1".to_string()),
                ("makiba.role".to_string(), "worker".to_string()),
            ]),
            status: Some(Status {
                state: State::Blocked,
                kind: Some(BlockKind::Permission),
                msg: None,
            }),
            turn: Some(1),
            alive: true,
            replaced: false,
            exit_code: None,
        }
    }
}

impl Base for Prompted {
    fn name(&self) -> &'static str {
        "stub"
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.0.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.0.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        Ok(vec![Prompted::terminal()])
    }
    fn get(&self, _t: &TerminalRef) -> Result<Terminal, BaseError> {
        Ok(Prompted::terminal())
    }
    fn read(&self, _t: &TerminalRef, _lines: usize) -> Result<Vec<String>, BaseError> {
        Ok(SCREEN.iter().map(|l| l.to_string()).collect())
    }
    fn keys(&self, _t: &TerminalRef, _keys: &[&str]) -> Result<(), BaseError> {
        Ok(())
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.0.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.0.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.0.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.0.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.0.worker_denies()
    }
}

/// One `state.db` with run `t1`, dispatched design-first, its door, and three keys.
struct Case {
    door: Arc<Door>,
    tmp: tempfile::TempDir,
    db: PathBuf,
    secretary: String,
    person: String,
    operator: String,
}

impl Case {
    fn new() -> Case {
        Case::on(Arc::new(Stub::new()))
    }

    fn on(base: Arc<dyn Base>) -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.append_event(&NewEvent {
            kind: "delegate_sent",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": "t1", "design_first": true})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        // The operator's row as `makiba approval-key --operator` writes it.
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let door = Arc::new(Door::new(w, base, "fake".into()));
        Case {
            door,
            tmp,
            db,
            secretary,
            person,
            operator,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn ask(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, false)
    }

    /// An entry of `t1`, of `kind`, with the context `context`; its id.
    fn entry(&self, kind: &str, question: &str, context: Value) -> i64 {
        let c = self.conn();
        c.execute(
            "INSERT INTO pending (run_id, kind, question, context_json)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), ?1, ?2, ?3)",
            params![kind, question, context.to_string()],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn question(&self, question: &str) -> i64 {
        self.entry("question", question, json!({}))
    }

    fn answer(&self, key: &str, id: i64, answer: &str, claim: Option<&str>) -> Response {
        let mut args = json!({"id": id, "answer": answer});
        if let Some(d) = claim {
            args["decided_by"] = json!(d);
        }
        self.ask(key, "answer", args)
    }

    /// `pending count` with `args`, by the person.
    fn count(&self, mut args: Value) -> Value {
        args["action"] = json!("count");
        self.ask(&self.person, "pending", args)
            .unwrap_or_else(|e| panic!("pending count: {e:?}"))
    }

    /// The answers of all time by (who decided, who entered).
    fn pairs(&self) -> BTreeMap<(Option<String>, String), i64> {
        self.count(json!({}))["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    (
                        r["decided_by"].as_str().map(String::from),
                        r["entered_by"].as_str().unwrap().to_string(),
                    ),
                    r["answers"].as_i64().unwrap(),
                )
            })
            .collect()
    }

    /// The entry's status, who entered its answer, and its context.
    fn row(&self, id: i64) -> (String, Option<String>, String) {
        self.conn()
            .query_row(
                "SELECT status, answered_by, context_json FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    /// The person's claimed yes, entered with `key` (`by`) to `id`, is accepted, and the claim is
    /// recorded beside who entered it.
    fn claimed(&self, key: &str, by: &str, id: i64) {
        let before = self.pairs().get(&pair(Some("person"), by)).copied();
        self.answer(key, id, "yes", Some("person")).unwrap();
        assert_eq!(self.row(id).1.as_deref(), Some(by));
        assert_eq!(
            self.pairs().get(&pair(Some("person"), by)).copied(),
            Some(before.unwrap_or(0) + 1),
            "the claim is recorded"
        );
    }

    fn event(&self, kind: &str, payload: Value) {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("t1"),
                ..Default::default()
            })
            .unwrap();
    }

    /// Whether the design of `t1` still waits, as makibad's marker for the commit hook says.
    fn design_waits(&self) -> bool {
        let state = self.db.parent().unwrap();
        let places = Places {
            workers: self.tmp.path().join("workers"),
            docs: self.tmp.path().join("docs"),
            repos: self.tmp.path().join("repos"),
            settings: state.join("settings"),
            state_db: self.db.clone(),
        };
        let w = StateWriter::open(&self.db).unwrap();
        Prepare::new(places, BaseDenies::default())
            .design_markers(&w)
            .unwrap();
        state
            .join("git-hooks")
            .join(DESIGN_WAIT)
            .join("t1")
            .exists()
    }
}

fn pair(decided: Option<&str>, entered: &str) -> (Option<String>, String) {
    (decided.map(String::from), entered.to_string())
}

fn kind_of(r: Response) -> ErrorKind {
    match r {
        Ok(v) => panic!("accepted: {v}"),
        Err(e) => e.kind,
    }
}

// ---- 1. who decided and who entered ----------------------------------------------------------------

#[test]
fn who_decided_is_recorded_apart_from_who_entered() {
    let c = Case::new();
    for (key, claim) in [
        (&c.operator, Some("person")),
        (&c.operator, Some("operator")),
        (&c.operator, None),
        (&c.person, None),
        (&c.secretary, Some("person")),
        (&c.secretary, Some("secretary")),
        (&c.secretary, None),
    ] {
        let id = c.question("Use the stub base?");
        c.answer(key, id, "yes", claim).unwrap();
    }
    assert_eq!(
        c.pairs(),
        BTreeMap::from([
            (pair(Some("person"), "operator"), 1),
            (pair(Some("operator"), "operator"), 1),
            (pair(None, "operator"), 1),
            (pair(Some("person"), "person"), 1),
            (pair(Some("person"), "secretary"), 1),
            (pair(Some("secretary"), "secretary"), 1),
            (pair(None, "secretary"), 1),
        ])
    );
    let id = c.question("Keep the old name?");
    let before = c.row(id);
    assert_eq!(
        kind_of(c.answer(&c.operator, id, "yes", Some("nobody"))),
        ErrorKind::Usage
    );
    assert_eq!(c.row(id), before);
}

// ---- 2. the claim opens nothing --------------------------------------------------------------------

#[test]
fn a_claimed_yes_accepts_no_known_limit() {
    let c = Case::new();
    let (finding, reason) = ("a helper is lazy", "the person accepted it");
    let early = "2000-01-01T00:00:00.000Z";
    let review = json!({"result": {"verdict": "passed", "kind": "diff", "reader": "codex",
        "round": 1, "head": HEAD, "findings": {"blocker": 1, "major": 0, "minor": 0}}});
    c.conn()
        .execute(
            "INSERT INTO commands (received_at, actor, verb, args_json, status, result_json,
                                   finished_at)
             VALUES (?1, 'w-t1', 'review', '{\"kind\":\"diff\"}', 'done', ?2, ?1)",
            params![early, review.to_string()],
        )
        .unwrap();
    c.event(
        "pr_opened",
        json!({"repo": "o/n", "pr": 7, "head_oid": HEAD}),
    );
    c.event(
        "pr_merged",
        json!({"repo": "o/n", "pr": 7, "title": "t", "merged_at": early, "merge_commit": HEAD,
               "task_id": "t1", "merged_by": null, "head_oid": HEAD, "merged_via": "gate"}),
    );
    let question = format!("Accept as a known limit of t1 and close it as completed: {finding}");
    let ask = || c.entry("question", &question, json!({"why": reason}));
    let close = |id: i64| {
        let args = json!({"task_id": "t1", "limit": finding, "reason": reason, "pending": id});
        c.ask(&c.secretary, "close", args)
    };
    let id = ask();
    c.claimed(&c.operator, "operator", id);
    assert_eq!(kind_of(close(id)), ErrorKind::Conflict);
    let id = ask();
    c.claimed(&c.secretary, "secretary", id);
    assert_eq!(kind_of(close(id)), ErrorKind::Conflict);
    let id = ask();
    c.answer(&c.person, id, "yes", None).unwrap();
    close(id).unwrap();
}

#[test]
fn a_claimed_yes_passes_no_language_check() {
    let c = Case::new();
    c.event(
        "pr_opened",
        json!({"repo": "o/n", "pr": 7, "head_oid": HEAD}),
    );
    let question =
        "Approve the change to the language check of o/n#7: tools/language-allowlist.txt";
    let passed = || -> i64 {
        c.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'stop_passed'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let id = c.question(question);
    c.claimed(&c.operator, "operator", id);
    let id = c.question(question);
    c.claimed(&c.secretary, "secretary", id);
    assert_eq!(passed(), 0);
    let id = c.question(question);
    c.answer(&c.person, id, "yes", None).unwrap();
    assert_eq!(passed(), 1);
}

#[test]
fn the_secretarys_claimed_yes_approves_no_design() {
    let c = Case::new();
    let ask = || {
        let id = c.entry(
            "question",
            "Is this design approved?",
            json!({"kind": "design"}),
        );
        c.conn()
            .execute(
                "UPDATE pending SET status = 'escalated' WHERE id = ?1",
                [id],
            )
            .unwrap();
        id
    };
    let id = ask();
    let before = c.pairs();
    assert_eq!(
        kind_of(c.answer(&c.secretary, id, "yes", Some("person"))),
        ErrorKind::Denied
    );
    let (status, by, _) = c.row(id);
    assert_eq!((status.as_str(), by), ("escalated", None));
    assert_eq!(c.pairs(), before, "a refused claim is not counted");
    assert!(c.design_waits());
    let id = ask();
    c.answer(&c.person, id, "yes", None).unwrap();
    assert!(!c.design_waits());
}

#[test]
fn an_answer_kept_for_the_person_is_refused_whatever_it_claims() {
    let c = Case::new();
    let claimed = c.question("Use the stub base?");
    c.claimed(&c.operator, "operator", claimed);
    let owner = c.entry("question", "Rename the screen?", json!({"owner": true}));
    let auto = c.entry(
        "question",
        "Try it again?",
        json!({"stop_line": "auto_mode"}),
    );
    let merge = c.entry(
        "merge",
        "Merge o/n#7?",
        json!({"repo": "o/n", "pr": 7, "head": HEAD, "method": "squash", "text": "t",
               "text_sum": sha256_hex("t")}),
    );
    let before = [owner, auto, merge].map(|id| c.row(id));
    for id in [owner, merge] {
        assert_eq!(
            kind_of(c.answer(&c.operator, id, "yes", Some("person"))),
            ErrorKind::Denied
        );
    }
    for id in [auto, merge] {
        assert_eq!(
            kind_of(c.answer(&c.secretary, id, "yes", Some("person"))),
            ErrorKind::Denied
        );
    }
    let approve = json!({"action": "approve", "id": merge, "shown": sha256_hex("t"),
                         "decided_by": "person"});
    assert_eq!(
        kind_of(c.ask(&c.operator, "merge", approve)),
        ErrorKind::Denied
    );
    assert_eq!([owner, auto, merge].map(|id| c.row(id)), before);
    assert_eq!(
        c.pairs(),
        BTreeMap::from([(pair(Some("person"), "operator"), 1)])
    );
}

// ---- 3. the count ----------------------------------------------------------------------------------

#[test]
fn the_count_splits_the_answers_of_a_period() {
    let c = Case::new();
    let put = |status: &str, answer: Option<&str>, by: Option<&str>, at: &str, context: Value| {
        c.conn()
            .execute(
                "INSERT INTO pending (kind, question, status, answer, answered_by, answered_at,
                                      context_json)
                 VALUES ('question', 'q', ?1, ?2, ?3, ?4, ?5)",
                params![status, answer, by, at, context.to_string()],
            )
            .unwrap();
    };
    let answered = |answer: &str, by: &str, day: u32, context: Value| {
        let at = format!("2026-01-{day:02}T00:00:00.000Z");
        put("answered", Some(answer), Some(by), &at, context);
    };
    let row = |decided: Option<&str>, entered: &str, n: [i64; 5]| {
        json!({"decided_by": decided, "entered_by": entered, "answers": n[0],
               "as_recommended": n[1], "differed": n[2], "recommended_none": n[3],
               "recommendation_not_recorded": n[4]})
    };
    // Recorded before this change: no key's answer says who decided, save makibad's own.
    answered("yes", "person", 1, json!({"recommend_answer": "yes"}));
    answered("no", "operator", 1, json!({"recommend_answer": "yes"}));
    answered("yes", "secretary", 1, json!({}));
    answered("yes", "makibad", 1, json!({"recommend_answer": "yes"}));
    // Not answers: a hand-merge request that was merged, and entries without an answer.
    answered("merged", "makibad", 1, json!({}));
    put(
        "open",
        None,
        None,
        "2026-01-01",
        json!({"decided_by": "person"}),
    );
    put("withdrawn", None, None, "2026-01-01", json!({}));
    assert_eq!(
        c.count(json!({})),
        json!({"from": null, "to": null, "answers": 4, "rows": [
            row(Some("makibad"), "makibad", [1, 1, 0, 0, 0]),
            row(None, "operator", [1, 0, 1, 0, 0]),
            row(None, "person", [1, 1, 0, 0, 0]),
            row(None, "secretary", [1, 0, 0, 0, 1]),
        ], "explain_asked": 0})
    );
    // One pair: each comparison with the recommendation, on its own day.
    let says = |rec: &str| json!({"decided_by": "person", "recommend_answer": rec});
    answered("no", "operator", 10, says("no"));
    answered("yes", "operator", 11, says("no"));
    answered("yes", "operator", 12, says("none"));
    answered("yes", "operator", 13, json!({"decided_by": "person"}));
    let period = |from: &str, to: &str| c.count(json!({"from": from, "to": to}));
    let all = period("2026-01-10", "2026-01-14");
    assert_eq!(
        all["rows"],
        json!([row(Some("person"), "operator", [4, 1, 1, 1, 1])])
    );
    assert_eq!(all["answers"], 4);
    assert_eq!(all["from"], "2026-01-10T00:00:00.000Z");
    // An answer at `from` is in, one at `to` is out.
    assert_eq!(
        period("2026-01-11", "2026-01-12")["rows"],
        json!([row(Some("person"), "operator", [1, 0, 1, 0, 0])])
    );
    // 09:00 at +09:00 is 00:00 UTC.
    assert_eq!(
        period("2026-01-12T09:00:00+09:00", "2026-01-13T09:00:00+09:00")["rows"],
        json!([row(Some("person"), "operator", [1, 0, 0, 1, 0])])
    );
    assert_eq!(c.count(json!({"from": "2026-01-13"}))["answers"], 1);
    assert_eq!(c.count(json!({"to": "2026-01-02"}))["answers"], 4);
    for bad in [
        json!("yesterday"),
        json!("now"),
        json!("2026-13-45"),
        json!(5),
    ] {
        for end in ["from", "to"] {
            let mut args = json!({"action": "count"});
            args[end] = bad.clone();
            assert_eq!(
                kind_of(c.ask(&c.person, "pending", args)),
                ErrorKind::Usage,
                "{end} {bad}"
            );
        }
    }
    // The operator and the secretary read the same count.
    for key in [&c.operator, &c.secretary] {
        let read = c.ask(key, "pending", json!({"action": "count"})).unwrap();
        assert_eq!(read, c.count(json!({})));
    }
}

// ---- 4. the other writes of an answer --------------------------------------------------------------

#[test]
fn a_prompts_answer_records_the_claim() {
    let c = Case::on(Arc::new(Prompted(Stub::new())));
    let text = SCREEN[2..].join("\n");
    let conn = c.conn();
    let run: i64 = conn
        .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
        .unwrap();
    conn.execute(
        "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
         VALUES (?1, 's1', 'fake', 'b', '/w', 'verified', 'c1')",
        [run],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (kind, run_id, occurred_at, payload_json)
         VALUES ('terminal_status', ?1, '2000-01-01T00:00:00.000Z',
                 json_object('spawn_id', 's1', 'state', 'blocked', 'kind', 'permission'))",
        [run],
    )
    .unwrap();
    let w = StateWriter::open(&c.db).unwrap();
    issue_key(&w, Role::Worker, "w-t1", Some(run), Some("s1")).unwrap();
    drop(w);
    let prompt = || {
        conn.execute(
            "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum)
             VALUES (?1, 'prompt', 'w-t1 asks for permission', ?2, ?3)",
            params![run, text, sha256_hex(&text)],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    let id = prompt();
    let bad = c.answer(&c.secretary, id, "yes", Some("nobody"));
    assert_eq!(kind_of(bad), ErrorKind::Usage);
    assert_eq!(c.row(id).0, "open");
    c.answer(&c.secretary, id, "yes", Some("secretary"))
        .unwrap();
    c.answer(&c.secretary, prompt(), "yes", None).unwrap();
    assert_eq!(
        c.pairs(),
        BTreeMap::from([
            (pair(Some("secretary"), "secretary"), 1),
            (pair(None, "secretary"), 1),
        ])
    );
}

#[test]
fn a_second_answer_replaces_the_first() {
    let c = Case::new();
    let id = c.entry(
        "question",
        "Try it again?",
        json!({"stop_line": "auto_mode"}),
    );
    c.answer(&c.person, id, "no", Some("operator")).unwrap();
    assert_eq!(
        c.pairs(),
        BTreeMap::from([(pair(Some("operator"), "person"), 1)])
    );
    c.answer(&c.person, id, "yes", None).unwrap();
    assert_eq!(
        c.pairs(),
        BTreeMap::from([(pair(Some("person"), "person"), 1)])
    );
    // An entry open again with an older answer's claim: an answer without one takes it away.
    let id = c.entry("question", "Go on?", json!({"decided_by": "person"}));
    c.answer(&c.operator, id, "yes", None).unwrap();
    assert_eq!(c.pairs().get(&pair(None, "operator")), Some(&1));
}

#[test]
fn the_persons_pass_and_merge_refusal_are_the_persons_decisions() {
    let c = Case::new();
    let pass = c.entry(
        "question",
        "The gate refused o/n#7",
        json!({"stop_line": "gate", "pass": {"holder": "gate", "case_sum": "sum",
               "case": {"repo": "o/n", "pr": 7, "head": HEAD, "verdict": "rejected"}}}),
    );
    c.ask(&c.person, "pass", json!({"id": pass, "shown": "sum"}))
        .unwrap();
    let merge = c.entry(
        "merge",
        "Merge o/n#8?",
        json!({"repo": "o/n", "pr": 8, "head": HEAD, "method": "squash", "text": "t",
               "text_sum": sha256_hex("t")}),
    );
    c.ask(&c.person, "merge", json!({"action": "refuse", "id": merge}))
        .unwrap();
    assert_eq!(
        c.pairs(),
        BTreeMap::from([(pair(Some("person"), "person"), 2)])
    );
}

// ---- 5. the command --------------------------------------------------------------------------------

#[test]
fn the_command_claims_and_counts() {
    let c = Case::new();
    let root = c.tmp.path();
    for (file, key) in [("person.key", &c.person), ("operator.key", &c.operator)] {
        std::fs::write(root.join(file), format!("{key}\n")).unwrap();
    }
    // One JSON line in, one out, as makibad serves the door.
    let path = root.join("door.sock");
    let listener = makiba::transport::listen(&path).unwrap();
    let door = c.door.clone();
    std::thread::spawn(move || {
        listener.serve(move |s| {
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_err() {
                return;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or_default();
            let answer = match door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ) {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => json!({"ok": false, "error": {"kind": e.kind.as_str(),
                                 "message": e.message, "hint": e.hint}}),
            };
            let mut s = s;
            let _ = writeln!(s, "{answer}");
        })
    });
    let makiba = |args: &[&str]| -> Value {
        let o = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(args)
            .env("MAKIBA_STATE_DIR", c.db.parent().unwrap())
            .env("MAKIBA_PERSON_KEY", root.join("person.key"))
            .env("MAKIBA_OPERATOR_KEY", root.join("operator.key"))
            .env("MAKIBA_APPROVAL_KEY", root.join("approval.key"))
            .env("MAKIBA_DOOR", &path)
            .env("MAKIBA_TEST_TRANSPORT", "tcp")
            .env("MAKIBA_ACTOR", "operator")
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            o.status.code(),
            Some(0),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let id = c.question("Use the stub base?").to_string();
    makiba(&["answer", &id, "yes", "--decided-by", "person"]);
    let from = ["pending", "count", "--from", "2000-01-01"];
    let counted = makiba(&from);
    assert_eq!(counted["answers"], 1, "{counted}");
    assert_eq!(counted["rows"][0]["decided_by"], "person", "{counted}");
    assert_eq!(counted["rows"][0]["entered_by"], "operator", "{counted}");
    let counted = makiba(&["pending", "count", "--to", "2000-01-01"]);
    assert_eq!(counted["answers"], 0, "{counted}");
}
