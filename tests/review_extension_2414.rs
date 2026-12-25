//! Issue 2414 (slice A): a diff round makibad grants by itself past the task's allowance, on a
//! head no round has read, is an extension: it is recorded (`review_round_extended`), and when the
//! last round left Blockers or Majors its reader is told them by name, given the diff of the
//! worker's proposed fix (`MAKIBA_FIX.diff`), and asked a `FIX <name>:` verdict on each, which the
//! answer carries.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the reader is a stand-in script this test writes, which answers
//! what the test put in its reply file, keeps its last prompt, and copies out the fix file when
//! the round's folder holds one (the same shape as tests/review_cap_1394.rs). Each test has its
//! own run, worktree and state folder; nothing waits on a clock.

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

const PERSON_KEY: &str = "6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f";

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

/// The "other" stand-in: it keeps its last argument (the prompt), copies out the round's fix file
/// when there is one (else removes the copy), and prints the reply the test wrote.
const OTHER: &str = r#"for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
if [ -f MAKIBA_FIX.diff ]; then cp MAKIBA_FIX.diff "$0.fix"; else rm -f "$0.fix"; fi
cat "$0.reply""#;

/// The "same" stand-in, which no round here should reach.
const SAME: &str = r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

fn stand_in(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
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
    stand_in(&other, OTHER);
    stand_in(&same, SAME);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    let o = Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
    };
    o.reply("FINDINGS: blocker=0 major=0 minor=0", true);
    o
}

const MAJOR: &str = "[Major] file.txt:1 - a finding - a fix";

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

    /// What the reader answers next: `text` as its final message, after a read of the diff when
    /// `reads` (else it opened no file of the change, and the round is not established).
    fn reply(&self, text: &str, reads: bool) {
        let mut out = String::new();
        if reads {
            out.push_str(
                &json!({"type": "item.completed", "item": {"type": "command_execution",
                        "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0,
                        "status": "completed"}})
                .to_string(),
            );
            out.push('\n');
        }
        out.push_str(
            &json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}})
                .to_string(),
        );
        out.push('\n');
        std::fs::write(self.other.with_extension("reply"), out).unwrap();
    }

    fn diff(&self) -> Response {
        self.call(&self.worker, "review", json!({"kind": "diff"}))
    }

    /// A diff round that must run; its answer.
    fn round(&self) -> Value {
        self.diff()
            .unwrap_or_else(|e| panic!("round refused: {e:?}"))
    }

    /// The prompt of the reader's last round.
    fn prompt(&self) -> String {
        std::fs::read_to_string(self.other.with_extension("prompt")).unwrap()
    }

    /// The fix file the reader's last round found in its folder, if any.
    fn fix(&self) -> Option<String> {
        std::fs::read_to_string(self.other.with_extension("fix")).ok()
    }

    /// A commit in the worktree changing `name`; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    fn head(&self) -> String {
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

    fn extended(&self) -> Vec<Value> {
        self.events("review_round_extended")
    }

    /// Three rounds within the allowance, on the first commit; the last answers `last`.
    fn spend_allowance(&self, last: &str) -> String {
        let h = self.commit("a.txt");
        for _ in 0..2 {
            self.round();
        }
        self.reply(last, true);
        let r = self.round();
        assert_eq!(r["round"], 3, "{r}");
        h
    }
}

#[test]
fn an_extension_after_a_major_carries_it_by_name_with_the_fix_diff() {
    let o = org("rx1");
    let h3 = o.spend_allowance(&format!(
        "Something first.\n- `{MAJOR}`\n[Minor] a.txt:1 - small - leave\nFINDINGS: blocker=0 major=1 minor=1"
    ));
    assert!(o.extended().is_empty(), "{:?}", o.extended());
    let h4 = o.commit("fix.txt");
    o.reply(
        "FIX F1: answered\nFINDINGS: blocker=0 major=0 minor=0",
        true,
    );
    let r = o.round();
    assert_eq!(r["round"], 4, "{r}");
    assert_eq!(r["verdict"], "passed", "{r}");

    let e = o.extended();
    assert_eq!(e.len(), 1, "{e:?}");
    let e = &e[0];
    assert_eq!(e["round"], 4, "{e}");
    assert_eq!(e["form"], "carried-findings", "{e}");
    assert_eq!(
        e["carried"],
        json!([{"name": "F1", "finding": MAJOR}]),
        "{e}"
    );
    assert_eq!(e["fix"]["from"], json!(h3), "{e}");
    assert_eq!(e["fix"]["to"], json!(h4), "{e}");

    let p = o.prompt();
    assert!(p.contains("FIX F1:"), "{p}");
    assert!(p.contains("MAKIBA_FIX.diff"), "{p}");
    assert!(p.contains(MAJOR), "{p}");
    let fix = o.fix().expect("the round's folder held MAKIBA_FIX.diff");
    assert!(fix.contains("+fix.txt"), "{fix}");
    assert!(
        !fix.contains("a.txt"),
        "the fix diff is only the new commits: {fix}"
    );

    assert_eq!(r["extension"]["form"], "carried-findings", "{r}");
    assert_eq!(
        r["extension"]["carried"],
        json!([{"name": "F1", "finding": MAJOR, "verdict": "answered"}]),
        "{r}"
    );
}

#[test]
fn a_finding_the_reader_gives_no_verdict_on_is_none_and_open_is_open() {
    let o = org("rx2");
    o.spend_allowance(&format!(
        "{MAJOR}\n[Blocker] a.txt:1 - worse - mend\nFINDINGS: blocker=1 major=1 minor=0"
    ));
    o.commit("fix.txt");
    o.reply(
        "FIX F2: open - still wrong\nFINDINGS: blocker=1 major=0 minor=0",
        true,
    );
    let r = o.round();
    let carried = &r["extension"]["carried"];
    assert_eq!(carried[0]["name"], "F1", "{r}");
    assert_eq!(carried[0]["verdict"], "none", "{r}");
    assert_eq!(carried[1]["name"], "F2", "{r}");
    assert_eq!(
        carried[1]["finding"], "[Blocker] a.txt:1 - worse - mend",
        "{r}"
    );
    assert_eq!(carried[1]["verdict"], "open", "{r}");
}

#[test]
fn an_extension_after_a_clean_round_is_an_unread_head_one_with_no_form() {
    let o = org("rx3");
    o.spend_allowance("[Minor] a.txt:1 - small - leave\nFINDINGS: blocker=0 major=0 minor=1");
    let h3 = o.head();
    o.commit("more.txt");
    let r = o.round();
    assert_eq!(r["round"], 4, "{r}");
    let e = o.extended();
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["form"], "unread-head", "{e:?}");
    assert_eq!(e[0]["carried"], json!([]), "{e:?}");
    assert_eq!(e[0]["fix"]["from"], json!(h3), "{e:?}");
    assert!(!o.prompt().contains("FIX "), "{}", o.prompt());
    assert!(o.fix().is_none());
    assert_eq!(r["extension"]["form"], "unread-head", "{r}");
    assert_eq!(r["extension"]["carried"], json!([]), "{r}");
}

#[test]
fn rounds_within_the_allowance_are_no_extension_and_the_cap_still_refuses() {
    let o = org("rx4");
    let h = o.commit("a.txt");
    assert!(!h.is_empty());
    for n in 1..=3 {
        let r = o.round();
        assert_eq!(r["round"], n, "{r}");
        assert!(r.get("extension").is_none(), "{r}");
    }
    assert!(o.extended().is_empty(), "{:?}", o.extended());
    o.commit("b.txt");
    o.round();
    o.commit("c.txt");
    o.round();
    assert_eq!(o.extended().len(), 2, "{:?}", o.extended());
    o.commit("d.txt");
    match o.diff() {
        Err(e) if e.kind == ErrorKind::Conflict => {
            assert!(e.message.contains("REVIEW_ROUND_DENIED"), "{}", e.message)
        }
        other => panic!("expected REVIEW_ROUND_DENIED, got {other:?}"),
    }
    assert_eq!(o.extended().len(), 2, "{:?}", o.extended());
}

#[test]
fn an_older_finding_is_carried_past_a_round_with_no_passed_answer() {
    let o = org("rx5");
    let h = o.commit("a.txt");
    assert!(!h.is_empty());
    o.round();
    o.reply(
        &format!("{MAJOR}\nFINDINGS: blocker=0 major=1 minor=0"),
        true,
    );
    o.round();
    // Round 3 opens no file of the change: counted, not established.
    o.reply("FINDINGS: blocker=0 major=0 minor=0", false);
    let r3 = o.round();
    assert_eq!(r3["round"], 3, "{r3}");
    assert_eq!(r3["verdict"], "not-established", "{r3}");
    assert!(r3.get("counted").is_none(), "{r3}");
    let h3 = o.head();
    o.reply("FINDINGS: blocker=0 major=0 minor=0", true);
    o.commit("b.txt");
    let r = o.round();
    assert_eq!(r["round"], 4, "{r}");
    let e = o.extended();
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["form"], "carried-findings", "{e:?}");
    assert_eq!(
        e[0]["carried"],
        json!([{"name": "F1", "finding": MAJOR}]),
        "{e:?}"
    );
    assert_eq!(e[0]["fix"]["from"], json!(h3), "{e:?}");
    assert!(o.prompt().contains("FIX F1:"), "{}", o.prompt());
}

#[test]
fn a_fix_off_the_last_rounds_head_gets_no_fix_diff() {
    let o = org("rx6");
    o.spend_allowance(&format!("{MAJOR}\nFINDINGS: blocker=0 major=1 minor=0"));
    // The branch moves to a commit that does not follow the reviewed head.
    git(&o.worktree, &["reset", "-q", "--hard", "HEAD~1"]);
    o.commit("other.txt");
    let r = o.round();
    assert_eq!(r["extension"]["form"], "carried-findings", "{r}");
    assert!(o.fix().is_none(), "{:?}", o.fix());
    let p = o.prompt();
    assert!(p.contains("FIX F1:"), "{p}");
    assert!(p.contains("no separate diff"), "{p}");
    assert!(p.contains("do not follow the last round's head"), "{p}");
}

#[test]
fn a_fix_that_changes_nothing_gets_no_fix_diff_and_says_so() {
    let o = org("rx7");
    o.spend_allowance(&format!("{MAJOR}\nFINDINGS: blocker=0 major=1 minor=0"));
    git(
        &o.worktree,
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    );
    let r = o.round();
    assert_eq!(r["extension"]["form"], "carried-findings", "{r}");
    assert!(o.fix().is_none(), "{:?}", o.fix());
    let p = o.prompt();
    assert!(p.contains("FIX F1:"), "{p}");
    assert!(p.contains("change nothing"), "{p}");
}

#[test]
fn with_no_allowance_the_first_round_is_an_extension_from_nowhere() {
    let o = org("rx8");
    let w = StateWriter::open(&o.state.join("state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    o.call(
        &secretary,
        "review",
        json!({"task": o.task, "kind": "diff", "allowed": 0, "reason": "every round by rule"}),
    )
    .unwrap();
    o.commit("a.txt");
    let r = o.round();
    assert_eq!(r["round"], 1, "{r}");
    let e = o.extended();
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["form"], "unread-head", "{e:?}");
    assert_eq!(e[0]["carried"], json!([]), "{e:?}");
    assert_eq!(e[0]["fix"]["from"], Value::Null, "{e:?}");
    assert_eq!(e[0]["fix"]["to"], json!(o.head()), "{e:?}");
}
