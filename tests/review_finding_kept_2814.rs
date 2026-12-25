//! Issue 2814: a `[Blocker]` or `[Major]` finding of a diff round is kept until a later round's
//! reader answers it. Each passed answer records every finding still open (`open`); each diff round
//! asks its reader about them, those never asked about first; the ones past the number one round
//! asks wait and are shown; and an answer over 64 KiB loses none of its findings.
//!
//! The world is that of `tests/review_extension_2414.rs`, cut down: the door runs in this process
//! on the stand-in base, and the reader is a stand-in script that keeps its last prompt and answers
//! what the test put in its reply file. Nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const PERSON_KEY: &str = "6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f";
const CLEAN: &str = "FINDINGS: blocker=0 major=0 minor=0";
const MAJOR: &str = "[Major] file.txt:1 - a finding - a fix";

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

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// The root of the organization's folders, made once per process. Its project has a word list, so
/// that a change of `words/` alone may have a short round.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, ".github/trust-paths", "trusted/\n");
        write(&repo, ".makiba/word-paths", "words/\n");
        write(&repo, "words/en.tsv", "key\thello\n");
        write(&repo, "file.txt", "first\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        let origin = origin.to_string_lossy();
        git(&root, &["init", "-q", "--bare", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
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

/// A stand-in program `body`, logged in.
fn stand_in(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

/// The reader: it keeps its last argument (the prompt), copies out the round's fix file when there
/// is one (else removes the copy), and prints the reply the test wrote.
const OTHER: &str = r#"for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
if [ -f MAKIBA_FIX.diff ]; then cp MAKIBA_FIX.diff "$0.fix"; else rm -f "$0.fix"; fi
cat "$0.reply""#;

struct Org {
    task: String,
    db: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    secretary: String,
    other: PathBuf,
}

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
    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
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
    let name = format!("w-{task}");
    let worker = issue_key(&w, Role::Worker, &name, Some(run), Some(&spawn)).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let other = state.join("bin/other/codex");
    let same = state.join("bin/same/claude");
    stand_in(&other, OTHER);
    stand_in(&same, "exit 1");
    let boundary = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(boundary.parent().unwrap()).unwrap();
    common::exe::write(
        &boundary,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(boundary);
    Org {
        task: task.into(),
        db,
        worktree,
        door,
        worker,
        secretary,
        other,
    }
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    /// A commit in the worktree changing `name`; returns its id.
    fn commit(&self, name: &str) -> String {
        write(&self.worktree, name, &format!("key\t{name}\n"));
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// A diff round whose reader writes `messages`, after a read of the diff when `reads` (else it
    /// opened no file of the change, and the round is not established).
    fn diff(&self, messages: &[&str], reads: bool) -> Response {
        let mut out = String::new();
        if reads {
            for file in ["MAKIBA_REVIEW.diff", "MAKIBA_SHORT.diff"] {
                let read = json!({"type": "item.completed", "item": {"type": "command_execution",
                    "command": format!("cat {file}"), "exit_code": 0, "status": "completed"}});
                out.push_str(&format!("{read}\n"));
            }
        }
        for text in messages {
            let said = json!({"type": "item.completed",
                              "item": {"type": "agent_message", "text": text}});
            out.push_str(&format!("{said}\n"));
        }
        std::fs::write(self.other.with_extension("reply"), out).unwrap();
        self.call(&self.worker, "review", json!({"kind": "diff"}))
    }

    /// A round that must pass, its reader's messages `messages`; its answer.
    fn said(&self, messages: &[&str]) -> Value {
        let r = self.diff(messages, true);
        let r = r.unwrap_or_else(|e| panic!("round refused: {e:?}"));
        assert_eq!(r["verdict"], "passed", "{r}");
        r
    }

    fn round(&self, text: &str) -> Value {
        self.said(&[text])
    }

    /// A round that is refused; the refusal's message.
    fn denied(&self) -> String {
        match self.diff(&[CLEAN], true) {
            Err(e) if e.kind == ErrorKind::Conflict => {
                assert!(e.message.contains("REVIEW_ROUND_DENIED"), "{}", e.message);
                e.message
            }
            other => panic!("expected REVIEW_ROUND_DENIED, got {other:?}"),
        }
    }

    /// The prompt of the reader's last round.
    fn prompt(&self) -> String {
        std::fs::read_to_string(self.other.with_extension("prompt")).unwrap()
    }

    /// The fix file the reader's last round found in its folder, if any.
    fn fix(&self) -> Option<String> {
        std::fs::read_to_string(self.other.with_extension("fix")).ok()
    }

    /// The payload of this task's newest event of `kind`.
    fn event(&self, kind: &str) -> Value {
        let p: String = self
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id DESC LIMIT 1",
                [kind, &self.task],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&p).unwrap()
    }

    /// Every recorded answer as an older makiba recorded it: without `open`.
    fn as_an_older_makiba(&self) {
        self.conn()
            .execute(
                "UPDATE commands SET result_json = json_remove(result_json, '$.result.open')
                 WHERE verb = 'review'",
                [],
            )
            .unwrap();
    }
}

fn majors(findings: &[&str]) -> String {
    format!(
        "{}\nFINDINGS: blocker=0 major={} minor=0",
        findings.join("\n"),
        findings.len()
    )
}

/// The findings of a list of `open`, `asked` or `carried`, in its order.
fn findings(list: &Value) -> Vec<&str> {
    let list = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
    list.iter()
        .map(|f| f["finding"].as_str().unwrap())
        .collect()
}

#[test]
fn a_finding_an_extension_left_with_no_verdict_is_asked_again_until_a_reader_answers_it() {
    let o = org("fk-again");
    o.commit("a.txt");
    o.round(CLEAN);
    o.round(CLEAN);
    let r = o.round(&majors(&[MAJOR]));
    let kept = |asked: Value| json!([{"finding": MAJOR, "round": 3, "asked": asked}]);
    assert_eq!(r["open"], kept(Value::Null), "{r}");
    o.commit("b.txt");
    let r = o.round(CLEAN);
    assert_eq!(r["extension"]["carried"][0]["verdict"], "none", "{r}");
    assert_eq!(r["open"], kept(json!(4)), "{r}");
    o.commit("c.txt");
    let r = o.round(&format!("FIX F1: answered\n{CLEAN}"));
    assert_eq!(r["extension"]["form"], "carried-findings", "{r}");
    let answered = json!([{"name": "F1", "finding": MAJOR, "verdict": "answered"}]);
    assert_eq!(r["extension"]["carried"], answered, "{r}");
    assert_eq!(r["open"], json!([]), "{r}");
}

#[test]
fn a_finding_before_rounds_with_no_answer_is_asked_with_the_fix_since_the_round_that_read() {
    let o = org("fk-between");
    let read = o.commit("a.txt");
    o.round(&majors(&[MAJOR]));
    o.commit("b.txt");
    for _ in 0..2 {
        let r = o.diff(&[CLEAN], false).unwrap();
        assert_eq!(r["verdict"], "not-established", "{r}");
        assert!(r.get("open").is_none(), "{r}");
    }
    o.commit("c.txt");
    let r = o.round(CLEAN);
    assert_eq!(r["round"], 4, "{r}");
    assert_eq!(findings(&r["extension"]["carried"]), [MAJOR], "{r}");
    let e = o.event("review_round_extended");
    assert_eq!(e["fix"]["from"], json!(read), "{e}");
    let fix = o.fix().expect("the round's folder held MAKIBA_FIX.diff");
    assert!(fix.contains("b.txt") && fix.contains("c.txt"), "{fix}");
}

#[test]
fn a_round_within_the_allowance_asks_about_an_earlier_finding() {
    let o = org("fk-within");
    o.commit("a.txt");
    o.round(&majors(&[MAJOR]));
    assert!(!o.prompt().contains("FIX F1:"), "{}", o.prompt());
    o.commit("b.txt");
    let r = o.round(CLEAN);
    assert_eq!(r["round"], 2, "{r}");
    assert!(r.get("extension").is_none(), "{r}");
    let asked = json!([{"name": "F1", "finding": MAJOR, "verdict": "none"}]);
    assert_eq!(r["asked"], asked, "{r}");
    assert_eq!(findings(&r["open"]), [MAJOR], "{r}");
    let p = o.prompt();
    assert!(
        p.contains(&format!("F1: {MAJOR}\n")) && p.contains("FIX F1:"),
        "{p}"
    );
    assert!(!p.contains("extension past the task's allowance"), "{p}");
    let r = o.round(&format!("FIX F1: answered\n{CLEAN}"));
    assert_eq!(r["open"], json!([]), "{r}");
    // With nothing open, the next round asks nothing.
    o.commit("c.txt");
    let r = o.round(CLEAN);
    assert_eq!(r["extension"]["form"], "unread-head", "{r}");
    assert!(r.get("asked").is_none(), "{r}");
    assert!(!o.prompt().contains("FIX F"), "{}", o.prompt());
}

#[test]
fn findings_past_what_one_round_asks_wait_are_shown_and_are_asked_next() {
    let o = org("fk-many");
    let all: Vec<String> = (1..=25)
        .map(|i| format!("[Major] file.txt:{i} - finding {i} - a fix"))
        .collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    o.commit("a.txt");
    o.round(&majors(&all));
    // The reader finds the twenty it was asked about again, in the same words.
    let r = o.round(&majors(&all[..20]));
    assert_eq!(findings(&r["asked"]), all[..20], "{r}");
    assert_eq!(findings(&r["open"]), all, "{r}");
    assert_eq!(r["open"][19]["asked"], 2, "{r}");
    assert_eq!(r["open"][20]["asked"], Value::Null, "{r}");
    assert!(o.prompt().contains("5 more finding(s)"), "{}", o.prompt());
    // The five that waited are asked before the twenty.
    let r = o.round(CLEAN);
    let asked = findings(&r["asked"]);
    assert_eq!(asked[..5], all[20..], "{r}");
    assert_eq!(asked.len(), 20, "{r}");
    o.commit("b.txt");
    o.round(CLEAN);
    o.commit("c.txt");
    let r = o.round(CLEAN);
    assert_eq!(r["round"], 5, "{r}");
    // A change of words alone gets no short round, and the refusal lists every one.
    o.commit("words/en.tsv");
    let message = o.denied();
    for f in &all {
        assert!(message.contains(&format!("\n- {f}")), "{f}: {message}");
    }
    let d = o.event("codex_round_denied");
    assert_eq!(d["open"].as_array().unwrap().len(), 25, "{d}");
}

#[test]
fn an_answer_over_the_bound_loses_no_finding_and_no_verdict_of_its_final_message() {
    let o = org("fk-long");
    let long = "x".repeat(70 * 1024);
    o.commit("a.txt");
    let r = o.round(&format!(
        "{MAJOR}\n{long}\nFINDINGS: blocker=0 major=1 minor=0"
    ));
    assert!(!r["text"].as_str().unwrap().contains(MAJOR));
    assert_eq!(findings(&r["open"]), [MAJOR]);
    // A verdict of an earlier message that the final one does not give ends nothing.
    let r = o.said(&["FIX F1: answered", CLEAN]);
    assert_eq!(findings(&r["asked"]), [MAJOR], "{r}");
    assert_eq!(r["asked"][0]["verdict"], "none", "{r}");
    assert_eq!(findings(&r["open"]), [MAJOR], "{r}");
    let r = o.round(&format!("FIX F1: answered\n{long}\n{CLEAN}"));
    assert!(!r["text"].as_str().unwrap().contains("FIX F1"));
    assert_eq!(r["asked"][0]["verdict"], "answered");
    assert_eq!(r["open"], json!([]));
}

#[test]
fn the_answers_of_an_older_makiba_start_the_list_at_its_newest_passed_round() {
    let o = org("fk-older");
    let [first, third, fourth] =
        ["one", "three", "four"].map(|n| format!("[Major] file.txt:1 - round {n} - a fix"));
    o.commit("a.txt");
    o.round(&majors(&[&first]));
    o.as_an_older_makiba();
    o.round(&format!("FIX F1: answered\n{CLEAN}"));
    o.as_an_older_makiba();
    o.round(&majors(&[&third]));
    o.as_an_older_makiba();
    o.commit("b.txt");
    o.round(&majors(&[&fourth]));
    o.as_an_older_makiba();
    o.commit("c.txt");
    let r = o.round(CLEAN);
    // Its own finding, then the one its reader was asked about and did not answer; not the first.
    let left = [fourth.as_str(), third.as_str()];
    assert_eq!(findings(&r["extension"]["carried"]), left, "{r}");
    assert_eq!(findings(&r["open"]), left, "{r}");
}

#[test]
fn two_findings_that_begin_alike_are_two() {
    let o = org("fk-alike");
    let same = "y".repeat(500);
    let [a, b] = ["one", "two"].map(|end| format!("[Major] file.txt:1 - {same} {end}"));
    o.commit("a.txt");
    o.round(&majors(&[&a, &b]));
    let r = o.round(&format!("FIX F1: answered\nFIX F2: open - still\n{CLEAN}"));
    let p = o.prompt();
    assert!(
        p.contains(&format!("F1: {a}\n")) && p.contains(&format!("F2: {b}\n")),
        "{p}"
    );
    assert_eq!(findings(&r["open"]), [b.as_str()], "{r}");
}

#[test]
fn a_finding_with_a_nul_byte_is_asked_about() {
    let o = org("fk-nul");
    let nul = "[Major] file.txt:1 - a\0b - a fix";
    o.commit("a.txt");
    o.round(&majors(&[nul]));
    let r = o.round(CLEAN);
    assert_eq!(findings(&r["asked"]), [nul], "{r}");
    assert_eq!(findings(&r["open"]), [nul], "{r}");
    let p = o.prompt();
    assert!(
        p.contains("F1: [Major] file.txt:1 - a\\0b - a fix\n"),
        "{p}"
    );
}

#[test]
fn a_done_report_lists_every_open_finding_and_show_gives_it_whole() {
    let o = org("fk-done");
    let long = "z".repeat(500);
    let all: Vec<String> = (1..=10)
        .map(|i| format!("[Major] file.txt:{i} - {long} - a fix"))
        .collect();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    o.commit("a.txt");
    o.round(&majors(&all));
    o.round(CLEAN);
    o.call(
        &o.worker,
        "report",
        json!({"state": "done", "task": o.task, "text": "all done",
               "lessons": "Lessons: none matched"}),
    )
    .unwrap();
    let (id, kind): (i64, String) = o
        .conn()
        .query_row(
            "SELECT id, kind FROM messages WHERE kind = 'report_done' AND recipient = 'secretary'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let shown = o.call(&o.secretary, "show", json!({"id": id})).unwrap();
    let body = shown["body"]
        .as_str()
        .unwrap_or_else(|| panic!("no body: {shown}"));
    assert!(
        body.contains("10 finding(s) no reader has answered"),
        "{body}"
    );
    for f in &all {
        assert!(body.contains(&format!("\n- {f}")), "{f}: {body}");
    }
    let delivered = makiba::daemon::delivery::wrap(id, "w", &kind, body);
    assert!(delivered.contains("[cut: "), "{delivered}");
    let e = o.event("worker_reported");
    assert_eq!(findings(&e["review"]["open"]), all, "{e}");
}
