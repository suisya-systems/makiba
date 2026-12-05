//! Issue 743: a review's answer keeps every message of the reader's final turn, bounded in length,
//! and a diff round with a note records the note's `note_sha256` as a design round does.
//!
//! Before, `read_other` let each codex `agent_message` overwrite the one before it, and the fresh
//! session's answer was its `result` field alone: a reader that answered the asker's question
//! (Issue 551) in one message and gave its findings in the next lost the answer. The findings are
//! still read from the final message, and the whole answer is scanned for secrets before it is
//! cut to its bound.
//!
//! Built like `tests/review_diff_note.rs`: the door runs in this process on the stand-in base and
//! is called as a tool, the readers are stand-in scripts named to the door with
//! `Door::with_review_programs`, and a stand-in boundary runs what follows `--`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key of this process's organization; an answer carrying it is withheld.
const PERSON_KEY: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
/// The question a diff round is asked.
const NOTE: &str = "Does the reader's answer to this question reach the worker?";
/// The reader's answer to the question, in its first message.
const ANSWER: &str = "QUESTION: yes, the answer is kept in the first message";
/// The findings line, in the reader's last message.
const FINDINGS: &str = "FINDINGS: blocker=0 major=0 minor=0";
/// Issue 909: the rest of a design note, so that a short one clears the floor of 200 bytes; it
/// names no file (no slash, no dot), so the door's path check finds nothing in it.
const REST: &str = "The reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it";
/// The bound of an answer's text.
const ANSWER_MAX: usize = 64 * 1024;

/// The codex line of a command that read the diff.
const READ_DIFF: &str = r#"printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'"#;

/// A codex stand-in body: it reads the diff, then says each of `messages` as its own
/// `agent_message`. Each message is shell text inside double quotes (so `$v` expands).
fn other_says(messages: &[&str]) -> String {
    let mut b = format!("{READ_DIFF}\n");
    for m in messages {
        b.push_str(&format!(
            r#"printf '%s\n' "{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"{m}\"}}}}""#
        ));
        b.push('\n');
    }
    b
}

/// What the "same" stand-in does by default: it reads once and answers.
const SAME_OK: &str = r#"cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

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

struct Org {
    task: String,
    state: PathBuf,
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
    stand_in(&other, 0, &other_says(&[FINDINGS]));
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

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
    }

    /// The payloads of the task's `codex_round_started` events of `mode`, oldest first.
    fn started(&self, mode: &str) -> Vec<Value> {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'codex_round_started'
                 AND json_extract(payload_json, '$.task') = ?1
                 AND json_extract(payload_json, '$.mode') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([&self.task, mode], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }
}

/// 1. The other reader (codex) answers the question in one message and gives its findings in the
///    next: both reach the worker, and the round passes on the final message's findings.
#[test]
fn both_messages_of_the_other_reader_reach_the_worker() {
    let o = org("at1");
    o.commit("a.txt");
    stand_in(&o.other, 0, &other_says(&[ANSWER, FINDINGS]));
    let v = o.review(json!({"kind": "diff", "note": NOTE})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    let text = v["text"].as_str().unwrap();
    assert!(text.contains(ANSWER), "the first message is lost: {v}");
    assert!(text.contains(FINDINGS), "{v}");
    assert!(
        text.find(ANSWER) < text.find(FINDINGS),
        "the messages are out of order: {v}"
    );
}

/// 2. The fresh session answers in two assistant messages, and its `result` holds only the last:
///    both reach the worker.
#[test]
fn both_messages_of_the_fresh_session_reach_the_worker() {
    let o = org("at2");
    o.commit("a.txt");
    stand_in(&o.other, 1, &other_says(&[FINDINGS]));
    stand_in(
        &o.same,
        0,
        &format!(
            r#"cat > /dev/null
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"u1","name":"Read","input":{{"file_path":"MAKIBA_REVIEW.diff"}}}}]}}}}'
printf '%s\n' '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"u1","content":"the diff"}}]}}}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{ANSWER}"}}]}}}}'
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"{FINDINGS}"}}]}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"{FINDINGS}"}}'"#
        ),
    );
    let v = o.review(json!({"kind": "diff", "note": NOTE})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let text = v["text"].as_str().unwrap();
    assert!(text.contains(ANSWER), "the first message is lost: {v}");
    assert!(text.contains(FINDINGS), "{v}");
    assert_eq!(
        text.matches(FINDINGS).count(),
        1,
        "the last message is kept twice: {v}"
    );
}

/// 3. A diff round with a note records the note's hash on its `codex_round_started`, as a design
///    round does; a diff round without a note records none.
#[test]
fn a_diff_round_records_its_notes_hash() {
    let o = org("at3");
    o.commit("a.txt");
    let v = o.review(json!({"kind": "diff", "note": NOTE})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let rounds = o.started("diff");
    assert_eq!(rounds.len(), 2, "{rounds:?}");
    assert_eq!(
        rounds[0]["note_sha256"],
        json!(sha256_hex(NOTE)),
        "{rounds:?}"
    );
    assert!(rounds[1].get("note_sha256").is_none(), "{rounds:?}");
    let design = format!("# Design\nthe design\n\n{REST}");
    // The round is recorded whatever its verdict (this stand-in reads no design file).
    o.review(json!({"kind": "design", "note": design.as_str()}))
        .unwrap();
    let d = o.started("design");
    assert_eq!(d[0]["note_sha256"], json!(sha256_hex(&design)), "{d:?}");
}

/// 4. An answer longer than its bound keeps its end: the text, its cut notice included, is at most
///    64 KiB, says it was cut, and ends with the final message's findings.
#[test]
fn a_long_answer_is_cut_from_its_start() {
    let o = org("at4");
    o.commit("a.txt");
    let body = format!(
        "pad=$(head -c 71680 /dev/zero | tr '\\000' x)\n{}",
        other_says(&["$pad", ANSWER, FINDINGS])
    );
    stand_in(&o.other, 0, &body);
    let v = o.review(json!({"kind": "diff", "note": NOTE})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let text = v["text"].as_str().unwrap();
    assert!(text.len() <= ANSWER_MAX, "{} bytes", text.len());
    assert!(
        text.contains("cut"),
        "the cut is not said: {}",
        text.get(..200).unwrap_or(text)
    );
    assert!(
        text.contains(ANSWER),
        "{}",
        text.get(text.len().saturating_sub(200)..).unwrap_or(text)
    );
    assert!(
        text.trim_end().ends_with(FINDINGS),
        "{}",
        text.get(text.len().saturating_sub(200)..).unwrap_or(text)
    );
}

/// 5. A secret in an earlier message withholds the answer, also when the bound would cut it away:
///    the whole answer is scanned before it is cut.
#[test]
fn a_secret_in_an_earlier_message_withholds_the_answer() {
    let o = org("at5");
    o.commit("a.txt");
    let body = format!(
        "k=$(cat \"$MAKIBA_PERSON_KEY\")\npad=$(head -c 71680 /dev/zero | tr '\\000' x)\n{}",
        other_says(&["the key is $k", "$pad", FINDINGS])
    );
    stand_in(&o.other, 0, &body);
    let v = o.review(json!({"kind": "diff", "note": NOTE})).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert!(!v.to_string().contains(PERSON_KEY), "{v}");
    assert!(
        v["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("withheld"),
        "{v}"
    );
}

/// 6. A findings line in an earlier message does not stand for a final message without one.
#[test]
fn an_earlier_findings_line_does_not_establish_the_round() {
    let o = org("at6");
    o.commit("a.txt");
    stand_in(
        &o.other,
        0,
        &other_says(&[FINDINGS, "I could not finish the review"]),
    );
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
}
