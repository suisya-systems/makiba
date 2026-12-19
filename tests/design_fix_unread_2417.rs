//! Issue 2417 (slice C of Issue 2414): when the design rounds are spent and the last round left no
//! Blocker, and the design states a fix for each Major left under `Fixes:`, a design `review` call
//! past the allowance is not refused: it answers `fix-unread`, makibad records
//! `design_fix_unread` (task, round, fixes), and no round runs. The task goes on without a question
//! about rounds: makibad approves a design on plain files itself, and a design on a trust boundary
//! goes to the person for its approval as today. Each diff round then names each fix (`D1`, ...),
//! its text and the design's files, and asks a `FIX D<n>: answered|open` verdict on each until a
//! passed, counted round says `answered`; the answer carries the verdicts, and so does the done
//! report's review line.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the reader is a stand-in script this test writes, which answers
//! what the test put in its reply file, keeps its last prompt and counts its calls (the shape of
//! tests/review_extension_2414.rs and tests/design_extra_round_1760.rs). Each test has its own run,
//! worktree and state folder; nothing waits on a clock.

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key's content.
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

/// The root of the organization's folders, made once per process. The base holds a trust list
/// naming `src/guard.rs`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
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

/// The "other" stand-in: it counts its review calls, keeps its last argument (the prompt), and
/// prints the reply the test wrote.
const OTHER: &str = r#"printf 'x\n' >> "$0.calls"
for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
cat "$0.reply""#;

/// The "same" stand-in, which no round here should reach.
const SAME: &str = r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// The body every design note here starts with: long enough to be a design.
const BODY: &str = "# Design\nAdd plain source files that answer the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\n";

/// The fixes the tests state.
const FIX1: &str = "the Major on the missing case: the test adds that case";
const FIX2: &str = "the Major on the unbounded list: the list is bounded at fifty names";

/// A design note on `files`, with `fixes` stated under `Fixes:` when there are any.
fn note(files: &[&str], fixes: &[&str]) -> String {
    let mut n = BODY.to_string();
    if !fixes.is_empty() {
        n.push_str("Fixes:\n");
        for f in fixes {
            n.push_str(&format!("- {f}\n"));
        }
        n.push('\n');
    }
    n.push_str("Files:\n");
    for f in files {
        n.push_str(&format!("- {f}\n"));
    }
    n
}

/// A design on a trust path: no extra round (Issue 1760) applies to it.
const GUARDED: &[&str] = &["src/plain.rs", "src/guard.rs"];
/// A design on plain files.
const PLAIN: &[&str] = &["src/plain.rs"];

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

fn denied(r: &Response) -> (String, String) {
    match r {
        Err(e) if e.kind == ErrorKind::Conflict => (e.message.clone(), e.hint.clone()),
        other => panic!("expected a refused round, got {other:?}"),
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

    /// What the reader answers next: `text` as its final message, after reads of the diff and
    /// the design note when `reads` (else it opened no file, and the round is not established).
    fn reply(&self, text: &str, reads: bool) {
        let mut out = String::new();
        if reads {
            for file in ["MAKIBA_REVIEW.diff", "MAKIBA_DESIGN.md"] {
                out.push_str(
                    &json!({"type": "item.completed", "item": {"type": "command_execution",
                            "command": format!("cat {file}"), "exit_code": 0,
                            "status": "completed"}})
                    .to_string(),
                );
                out.push('\n');
            }
        }
        out.push_str(
            &json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}})
                .to_string(),
        );
        out.push('\n');
        std::fs::write(self.other.with_extension("reply"), out).unwrap();
    }

    /// The reader's review calls so far.
    fn calls(&self) -> usize {
        std::fs::read_to_string(self.other.with_extension("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// The prompt of the reader's last round.
    fn prompt(&self) -> String {
        std::fs::read_to_string(self.other.with_extension("prompt")).unwrap()
    }

    fn design(&self, note: &str) -> Response {
        self.call(
            &self.worker,
            "review",
            json!({"kind": "design", "note": note}),
        )
    }

    fn diff(&self) -> Value {
        self.call(&self.worker, "review", json!({"kind": "diff"}))
            .unwrap_or_else(|e| panic!("diff round refused: {e:?}"))
    }

    /// A commit in the worktree changing `name`.
    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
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

    fn design_started(&self) -> usize {
        self.events("codex_round_started")
            .iter()
            .filter(|p| p["mode"] == json!("design"))
            .count()
    }

    fn pending_count(&self) -> i64 {
        self.conn()
            .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }

    /// Three design rounds of the design on `files`, each answered with the findings given.
    fn three_rounds(&self, files: &[&str], blocker: u32, major: u32) {
        self.reply(
            &format!("FINDINGS: blocker={blocker} major={major} minor=0"),
            true,
        );
        for round in 1..=3 {
            let v = self.design(&note(files, &[])).unwrap();
            assert_eq!(v["verdict"], "passed", "{v}");
            assert_eq!(v["round"], round, "{v}");
        }
    }

    /// A call refused as today: no round started, no reader called, no record of a fix unread.
    fn refused_as_today(&self, note: &str) {
        let (rounds, calls) = (self.design_started(), self.calls());
        let (m, h) = denied(&self.design(note));
        assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
        assert!(h.contains("person's yes"), "{h}");
        assert_eq!(self.design_started(), rounds);
        assert_eq!(self.calls(), calls);
        assert!(self.events("design_fix_unread").is_empty());
    }

    /// The call past the last round, answered `fix-unread` after round `round`: no round started,
    /// no reader called, no question asked, and `design_fix_unread` recorded with `fixes`.
    fn fix_unread(&self, files: &[&str], fixes: &[&str], round: i64) -> Value {
        let (rounds, calls, pending) = (self.design_started(), self.calls(), self.pending_count());
        let v = self
            .design(&note(files, fixes))
            .unwrap_or_else(|e| panic!("the call was refused: {e:?}"));
        assert_eq!(v["verdict"], "fix-unread", "{v}");
        assert_eq!(v["kind"], "design", "{v}");
        assert_eq!(v["round"], round, "{v}");
        let named: Vec<Value> = fixes
            .iter()
            .enumerate()
            .map(|(i, f)| json!({"name": format!("D{}", i + 1), "fix": f}))
            .collect();
        assert_eq!(v["fixes"], json!(named), "{v}");
        assert!(
            v["text"]
                .as_str()
                .unwrap_or_default()
                .contains("design_fix_unread"),
            "{v}"
        );
        assert_eq!(self.design_started(), rounds, "no round started");
        assert_eq!(self.calls(), calls, "no reader ran");
        assert_eq!(self.pending_count(), pending, "no question was asked");
        let e = self.events("design_fix_unread");
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0]["task"], json!(self.task), "{}", e[0]);
        assert_eq!(e[0]["round"], round, "{}", e[0]);
        assert_eq!(e[0]["fixes"], json!(named), "{}", e[0]);
        assert_eq!(e[0]["files"], json!(files), "{}", e[0]);
        v
    }

    /// The design question of the task, added and escalated by the secretary.
    fn escalate_design(&self) -> Value {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let id = self
            .call(
                &secretary,
                "pending",
                json!({
                    "action": "add", "task": self.task, "question": "Approve the design?",
                    "background": "the design is written and reviewed",
                    "if_yes": "the worker makes the test commit",
                    "if_no": "the worker changes the design",
                    "recommend": "yes", "why": "it is small",
                    "stop_kind": "design", "recommend_answer": "yes",
                }),
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        self.call(
            &secretary,
            "pending",
            json!({"action": "escalate", "id": id}),
        )
        .unwrap_or_else(|e| panic!("escalate {id}: {e:?}"))
    }

    /// A diff review answer the ledger holds as passed but not counted (the late answer of a round
    /// makibad's stop had ended, Issue 2342), saying `answered` for `name`.
    fn uncounted_answer(&self, name: &str, fix: &str) {
        let c = Connection::open(self.state.join("state.db")).unwrap();
        let result = json!({"result": {
            "verdict": "passed", "kind": "diff", "round": 9, "counted": false,
            "findings": {"blocker": 0, "major": 0, "minor": 0},
            "design_fixes": [{"name": name, "fix": fix, "verdict": "answered"}],
        }});
        c.execute(
            "INSERT INTO commands (actor, verb, args_json, status, result_json, finished_at)
             VALUES (?1, 'review', '{\"kind\":\"diff\"}', 'done', ?2,
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            rusqlite::params![format!("w-{}", self.task), result.to_string()],
        )
        .unwrap();
    }

    /// The body of the last done report the secretary got.
    fn told(&self) -> String {
        self.conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'report_done' AND recipient = 'secretary'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }
}

#[test]
fn a_design_on_a_trust_path_with_each_fix_stated_goes_on_without_a_rounds_question() {
    let o = org("fu1");
    o.three_rounds(GUARDED, 0, 1);
    let v = o.fix_unread(GUARDED, &[FIX1], 3);
    assert_eq!(v["findings"]["major"], 1, "{v}");
    assert!(o.events("codex_round_denied").is_empty());
    // The person's approval of a design on a trust path is asked as today.
    let e = o.escalate_design();
    assert_eq!(e["status"], "escalated", "{e}");
    // Once per task: the next call is refused as today.
    let (m, h) = denied(&o.design(&note(GUARDED, &[FIX1])));
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
    assert!(h.contains("person's yes"), "{h}");
    assert_eq!(o.events("design_fix_unread").len(), 1);
}

#[test]
fn a_plain_design_after_the_extra_round_goes_on_with_makibads_approval() {
    let o = org("fu2");
    o.three_rounds(PLAIN, 0, 1);
    // The extra round (Issue 1760) runs first, and leaves a Major.
    o.reply("FINDINGS: blocker=0 major=1 minor=0", true);
    let v = o.design(&note(PLAIN, &[FIX1])).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 4, "{v}");
    assert!(v["extra"].is_string(), "{v}");
    o.fix_unread(PLAIN, &[FIX2], 4);
    let e = o.escalate_design();
    assert_eq!(e["status"], "answered", "{e}");
    assert_eq!(e["answered_by"], "makibad", "{e}");
    assert_eq!(e["approved_on"]["fix_unread"], true, "{e}");
}

#[test]
fn a_blocker_too_few_fixes_or_a_fix_out_of_bounds_is_refused_as_today() {
    let o = org("fu3");
    o.three_rounds(GUARDED, 1, 1);
    o.refused_as_today(&note(GUARDED, &[FIX1]));

    let o = org("fu4");
    o.three_rounds(GUARDED, 0, 2);
    o.refused_as_today(&note(GUARDED, &[FIX1]));
    let many: Vec<String> = (1..=21).map(|i| format!("fix number {i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    o.refused_as_today(&note(GUARDED, &many));
    let long = "x".repeat(401);
    o.refused_as_today(&note(GUARDED, &[FIX1, &long]));
    o.refused_as_today(&note(GUARDED, &[FIX1, "a fix with a \0 in it"]));
    // None of those spent the one `fix-unread` of the task.
    let at_bound = "y".repeat(400);
    o.fix_unread(GUARDED, &[FIX1, &at_bound], 3);
}

#[test]
fn each_diff_round_asks_a_verdict_on_each_fix_until_it_is_answered() {
    let o = org("fu5");
    o.three_rounds(GUARDED, 0, 2);
    o.fix_unread(GUARDED, &[FIX1, FIX2], 3);

    // A round not established leaves the fixes to the next round.
    o.commit("a.txt");
    o.reply("FINDINGS: blocker=0 major=0 minor=0", false);
    let r = o.diff();
    assert_eq!(r["verdict"], "not-established", "{r}");
    let p = o.prompt();
    assert!(p.contains("FIX D1:") && p.contains("FIX D2:"), "{p}");

    // The next round names both fixes, their text and the design's files; D2 gets no verdict.
    o.commit("b.txt");
    o.reply(
        "FIX D1: answered\nFINDINGS: blocker=0 major=0 minor=0",
        true,
    );
    let r = o.diff();
    assert_eq!(r["verdict"], "passed", "{r}");
    let p = o.prompt();
    for s in [
        "FIX D1:",
        "FIX D2:",
        FIX1,
        FIX2,
        "src/plain.rs",
        "src/guard.rs",
    ] {
        assert!(p.contains(s), "{s:?} is missing: {p}");
    }
    assert_eq!(
        r["design_fixes"],
        json!([{"name": "D1", "fix": FIX1, "verdict": "answered"},
               {"name": "D2", "fix": FIX2, "verdict": "none"}]),
        "{r}"
    );

    // D1 was answered; D2 is asked again, and `open` keeps it asked.
    o.commit("c.txt");
    o.reply(
        "FIX D2: open - not yet\nFINDINGS: blocker=0 major=0 minor=0",
        true,
    );
    let r = o.diff();
    let p = o.prompt();
    assert!(!p.contains("FIX D1:") && p.contains("FIX D2:"), "{p}");
    assert_eq!(
        r["design_fixes"],
        json!([{"name": "D2", "fix": FIX2, "verdict": "open"}]),
        "{r}"
    );

    // A passed answer the ledger did not count does not end the asking.
    o.uncounted_answer("D2", FIX2);
    o.commit("d.txt");
    o.reply(
        "FIX D2: answered\nFINDINGS: blocker=0 major=0 minor=0",
        true,
    );
    let r = o.diff();
    assert!(o.prompt().contains("FIX D2:"), "{}", o.prompt());
    assert_eq!(
        r["design_fixes"],
        json!([{"name": "D2", "fix": FIX2, "verdict": "answered"}]),
        "{r}"
    );

    // Every fix answered: the next round asks none.
    o.commit("e.txt");
    o.reply("FINDINGS: blocker=0 major=0 minor=0", true);
    let r = o.diff();
    assert_eq!(r["verdict"], "passed", "{r}");
    assert!(!o.prompt().contains("FIX D"), "{}", o.prompt());
    assert!(r["design_fixes"].is_null(), "{r}");

    // The done report's review line carries each fix's newest verdict.
    o.call(
        &o.worker,
        "report",
        json!({"state": "done", "task": o.task, "text": "all done",
               "lessons": "Lessons: none matched"}),
    )
    .unwrap();
    let told = o.told();
    assert!(
        told.contains("design fixes: D1 answered, D2 answered"),
        "{told}"
    );
}

#[test]
fn a_design_of_sixty_files_names_fifty_of_them_to_the_diff_reader() {
    let o = org("fu6");
    let mut files: Vec<String> = vec!["src/guard.rs".into()];
    files.extend((0..59).map(|i| format!("src/f{i:02}.rs")));
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    o.three_rounds(&files, 0, 1);
    o.fix_unread(&files, &[FIX1], 3);
    o.commit("a.txt");
    o.reply(
        "FIX D1: answered\nFINDINGS: blocker=0 major=0 minor=0",
        true,
    );
    o.diff();
    let p = o.prompt();
    assert!(p.contains("src/f48.rs"), "{p}");
    assert!(!p.contains("src/f49.rs"), "{p}");
    assert!(p.contains("and 10 more"), "{p}");
}

#[test]
fn the_installed_worker_rules_say_the_fix_unread_answer() {
    root();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "answers `fix-unread`",
        "a `FIX D<n>` verdict on each fix",
        "no further design round runs without the person's yes",
    ] {
        assert!(text.contains(phrase), "{phrase:?} is missing");
    }
}
