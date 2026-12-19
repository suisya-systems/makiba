//! Issue 2429: a design that adds or changes a place that writes a pending entry names the
//! entry-words test and the screen words from the start.
//!
//! A design whose `Files:` list a file that `tests/entry_words_2138.rs` (at the round's base)
//! lists as writing a pending entry, or a file or folder of that file's module folder, is not put
//! to the person (`pending escalate`, a hold for the person) and is not approved by makibad
//! itself, unless its `Files:` also name that test and both screen word files, or its note says
//! `Pending writers: none` on a line of its own; the refusal names what is missing. A design that
//! lists no such place is not affected. The design reader is asked the same question, and the
//! worker rules say it.
//!
//! The door runs in this process on a `state.db` of each test, as in
//! `tests/design_auto_approval.rs`; a design round is the `commands` row the review verb writes,
//! written by SQL (no reader runs here). Project `p`'s base holds the entry-words test listing
//! `daemon/w.rs`; project `q`'s base holds `src/daemon/w.rs` but no such test.

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

const ENTRY_WORDS: &str = "tests/entry_words_2138.rs";
const EN: &str = "roles/locale/screen/en.tsv";
const JA: &str = "roles/locale/screen/ja.tsv";

/// The part of `tests/entry_words_2138.rs` the check reads: its list of writers.
const ENTRY_WORDS_TEXT: &str = "//! The writers.\n\nconst INSERTS: [(&str, usize); 1] = [\n    (\"daemon/w.rs\", 1),\n];\n\n#[test]\nfn listed() {}\n";

/// A design note whose file list is `files`, in the strict form, with `extra` lines before it.
fn note(files: &[&str], extra: &str) -> String {
    let mut n = format!(
        "The design of the task: what it changes and why, at enough length to be a design.\n{extra}\nFiles:\n"
    );
    for f in files {
        n.push_str(&format!("- {f}\n"));
    }
    n.push_str("\nThe end of the design.\n");
    n
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A project's repository under `repos/<name>` with `files` on `main`.
fn project(root: &Path, name: &str, files: &[(&str, &str)]) {
    let repo = root.join("repos").join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    for (path, text) in files {
        let p = repo.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        git(&repo, &["add", path]);
    }
    git(&repo, &["commit", "-q", "-m", "first"]);
}

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        project(
            &root,
            "p",
            &[
                ("src/daemon/w.rs", "// a writer\n"),
                ("src/plain.rs", "// plain\n"),
                (ENTRY_WORDS, ENTRY_WORDS_TEXT),
                (".github/trust-paths", "# the trust list\n\nsrc/guard.rs\n"),
            ],
        );
        project(
            &root,
            "q",
            &[
                ("src/daemon/w.rs", "// a writer\n"),
                (".github/trust-paths", "# the trust list\n"),
            ],
        );
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

fn base_of(name: &str) -> String {
    git(&root().join("repos").join(name), &["rev-parse", "main"])
}

/// The organization of one test: its `state.db`, door and the secretary's key.
struct Org {
    state: PathBuf,
    door: Door,
    secretary: String,
}

fn org(name: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        state,
        door,
        secretary,
    }
}

impl Org {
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

    fn secretary(&self, verb: &str, args: Value) -> Response {
        self.door
            .handle(Some(&self.secretary), verb, args, None, true)
    }

    /// A one-off code run of `task` in `project`, dispatched by the secretary, with a passed design
    /// round (no blocker, no major) on `note` at the project's base.
    fn task(&self, task: &str, project: &str, note: &str) {
        let r = self.secretary(
            "dispatch",
            json!({
                "kind": "code", "task_id": task, "title": format!("the task {task}"),
                "brief": "write the design first", "project": project,
                "branch": format!("makiba/{task}"),
            }),
        );
        assert!(r.is_ok(), "dispatch: {r:?}");
        let result = json!({
            "verdict": "passed", "kind": "design", "reader": "codex", "round": 1, "allowed": 3,
            "base": base_of(project), "head": base_of(project), "text": "the answer",
            "findings": {"blocker": 0, "major": 0, "minor": 0},
        });
        self.writer()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
                 VALUES (?1, 'review', ?2, 'done', ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    format!("w-{task}"),
                    json!({"kind": "design", "note": note}).to_string(),
                    json!({"ok": true, "result": result}).to_string()
                ],
            )
            .unwrap();
    }

    /// The design question of `task`, added by the secretary; its id.
    fn add(&self, task: &str) -> i64 {
        let r = self
            .secretary(
                "pending",
                json!({
                    "action": "add", "task": task,
                    "question": format!("Approve the design of {task}?"),
                    "background": "the design is written and reviewed",
                    "if_yes": "the worker makes the test commit",
                    "if_no": "the worker changes the design",
                    "recommend": "yes", "why": "the review found nothing left",
                    "stop_kind": "design", "recommend_answer": "yes",
                }),
            )
            .unwrap();
        r["id"].as_i64().unwrap()
    }

    /// The secretary's escalate of the design question of `task`: its id and the answer.
    fn escalate(&self, task: &str) -> (i64, Response) {
        let id = self.add(task);
        (
            id,
            self.secretary("pending", json!({"action": "escalate", "id": id})),
        )
    }

    fn entry(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, answered_by FROM pending WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    fn count(&self, sql: &str, task: &str) -> i64 {
        self.conn().query_row(sql, [task], |r| r.get(0)).unwrap()
    }

    fn approvals(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'design_approved'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

/// The refusal of `r`, which must be one: its message.
fn refused(case: &str, r: &Response) -> String {
    match r {
        Err(DoorError { message, .. }) => message.clone(),
        Ok(v) => panic!("{case}: not refused: {v}"),
    }
}

/// The files a refusal names as missing: what follows its "lack ".
fn lacking(message: &str) -> &str {
    message
        .split_once("lack ")
        .map(|(_, rest)| rest)
        .unwrap_or_else(|| panic!("the refusal names nothing missing: {message}"))
}

/// 1. A design that lists a writer, a file or folder of its module folder, or a folder above it,
///    and none of the three files, is refused at the secretary's escalate, naming all three; the
///    entry stays open and makibad approves nothing.
#[test]
fn a_design_listing_a_writer_without_the_words_is_not_put_forward() {
    let o = org("refused");
    let cases = [
        "src/daemon/w.rs",
        "src/daemon/w/x.rs",
        "src/daemon/w/a/b.rs",
        "src/daemon/w/",
        "src/daemon/w/a/",
        "src/daemon/",
    ];
    for (n, place) in cases.into_iter().enumerate() {
        let task = format!("r{n}");
        o.task(&task, "p", &note(&[place, "src/plain.rs"], ""));
        let (id, r) = o.escalate(&task);
        let message = refused(place, &r);
        assert!(message.contains(place), "{place}: {message}");
        let missing = lacking(&message);
        for file in [ENTRY_WORDS, EN, JA] {
            assert!(
                missing.contains(file),
                "{place}: {file} not named: {message}"
            );
        }
        assert_eq!(o.entry(id), ("open".into(), None), "{place}");
    }
    assert_eq!(o.approvals(), 0);
}

/// 2. A design that names some of the three files is refused naming only the others; a design that
///    lists only a `tests.rs` of the module folder is not refused.
#[test]
fn the_refusal_names_only_what_is_missing() {
    let o = org("partial");
    o.task("s1", "p", &note(&["src/daemon/w.rs", ENTRY_WORDS, EN], ""));
    let (id, r) = o.escalate("s1");
    let message = refused("partial", &r);
    let missing = lacking(&message);
    assert!(missing.contains(JA), "{message}");
    assert!(!missing.contains(EN), "{message}");
    assert!(!missing.contains(ENTRY_WORDS), "{message}");
    assert_eq!(o.entry(id), ("open".into(), None));

    o.task("s2", "p", &note(&["src/daemon/w/tests.rs"], ""));
    let (id, r) = o.escalate("s2");
    assert!(r.is_ok(), "tests.rs: {r:?}");
    assert_eq!(o.entry(id), ("answered".into(), Some("makibad".into())));
}

/// 2b. A hold for the person whose question is such a design is refused the same way, and
///     nothing of it is recorded.
#[test]
fn a_hold_for_the_person_on_such_a_design_is_refused() {
    let o = org("hold");
    o.task("h1", "p", &note(&["src/daemon/w.rs"], ""));
    let r = o.secretary(
        "merge",
        json!({"action": "hold", "task": "h1", "for_person": true,
               "reason": "Approve the design of h1?",
               "background": "the design is written and reviewed",
               "if_yes": "the worker makes the test commit",
               "if_no": "the worker changes the design",
               "recommend": "yes", "why": "the review found nothing left",
               "stop_kind": "design", "recommend_answer": "yes"}),
    );
    let message = refused("hold", &r);
    let missing = lacking(&message);
    for file in [ENTRY_WORDS, EN, JA] {
        assert!(missing.contains(file), "{file} not named: {message}");
    }
    let pending = "SELECT count(*) FROM pending p JOIN runs r ON r.id = p.run_id
                   WHERE r.task_id = ?1";
    assert_eq!(o.count(pending, "h1"), 0);
    let held = "SELECT count(*) FROM events WHERE kind = 'merge_held'
                AND json_extract(payload_json, '$.task_id') = ?1";
    assert_eq!(o.count(held, "h1"), 0);
}

/// 3 and 4. A design that names all three files goes to the person (the existing test it names
/// keeps it from makibad's approval); one that says `Pending writers: none` is approved by makibad.
#[test]
fn a_design_that_names_the_words_or_says_it_adds_none_goes_on() {
    let o = org("named");
    o.task(
        "n1",
        "p",
        &note(&["src/daemon/w.rs", ENTRY_WORDS, EN, JA], ""),
    );
    let (id, r) = o.escalate("n1");
    let r = r.unwrap_or_else(|e| panic!("all named: {e:?}"));
    assert_eq!(r["status"], json!("escalated"), "{r}");
    assert_eq!(o.entry(id), ("escalated".into(), None));

    o.task(
        "n2",
        "p",
        &note(&["src/daemon/w.rs"], "\nPending writers: none\n"),
    );
    let (id, r) = o.escalate("n2");
    let r = r.unwrap_or_else(|e| panic!("none: {e:?}"));
    assert_eq!(r["answered_by"], json!("makibad"), "{r}");
    assert_eq!(o.entry(id), ("answered".into(), Some("makibad".into())));
}

/// 5. A design that lists no writer, or a project whose base has no entry-words test, is approved
///    by makibad as before.
#[test]
fn a_design_with_no_writer_is_not_affected() {
    let o = org("plain");
    for (task, project, file) in [("u1", "p", "src/plain.rs"), ("u2", "q", "src/daemon/w.rs")] {
        o.task(task, project, &note(&[file], ""));
        let (id, r) = o.escalate(task);
        let r = r.unwrap_or_else(|e| panic!("{task}: {e:?}"));
        assert_eq!(r["answered_by"], json!("makibad"), "{task}: {r}");
        assert_eq!(o.entry(id), ("answered".into(), Some("makibad".into())));
    }
}

/// 6. makibad's own approval (`design_approval::decide`, which the person's own escalate also
///    asks) does not approve such a design, whoever escalates it.
#[test]
fn makibad_does_not_approve_such_a_design_itself() {
    let o = org("decide");
    o.task("d1", "p", &note(&["src/daemon/w.rs"], ""));
    let id = o.add("d1");
    let on = makiba::daemon::design_approval::decide(&o.conn(), &root().join("repos"), id).unwrap();
    assert_eq!(on, None);
    // The same design with the line saying it adds none is approved, so the None is not vacuous.
    o.task(
        "d2",
        "p",
        &note(&["src/daemon/w.rs"], "\nPending writers: none\n"),
    );
    let id = o.add("d2");
    let on = makiba::daemon::design_approval::decide(&o.conn(), &root().join("repos"), id).unwrap();
    assert!(on.is_some());
}

/// 7. The design reader is asked whether the design adds a place that writes a pending entry.
#[test]
fn the_design_reader_is_asked_about_pending_writers() {
    let prompt = makiba::daemon::review::design_prompt(false, None);
    for phrase in [
        "If this tree holds `tests/entry_words_2138.rs`",
        "adds a place that writes a pending entry",
        "`roles/locale/screen/en.tsv`",
        "`roles/locale/screen/ja.tsv`",
        "`Pending writers: none`",
        "is a [Major] finding",
    ] {
        assert!(prompt.contains(phrase), "{phrase:?} missing: {prompt}");
    }
}

/// 8. The worker rules, as the agent reads them, say the same in the section "The review".
#[test]
fn the_worker_rules_say_it() {
    // `root` sets MAKIBA_SHARE_DIR to a folder of this process, once.
    root();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let (_, rest) = text
        .split_once("## The review ")
        .expect("the installed worker rules have no section \"The review\"");
    let review = rest.split(" ## ").next().unwrap();
    for phrase in [
        "In a repository with `tests/entry_words_2138.rs`, a design that adds a place that writes a pending entry, or a new case of one, names in `Files:` that test, `roles/locale/screen/en.tsv` and `roles/locale/screen/ja.tsv`",
        "says `Pending writers: none` on a line of its own",
        "Otherwise makibad neither puts it to the person nor approves it itself",
    ] {
        assert!(
            review.contains(phrase),
            "the section \"The review\" of the installed worker rules lacks {phrase:?}"
        );
    }
}
