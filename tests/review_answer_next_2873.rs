//! Issue 2873: an answer of `review` that asks for another step than the usual one says that step
//! itself, in `next` (a refusal in its message), so that the worker's rules need not tell every
//! worker at its start:
//!
//! - `not-established`: not called again at once; the reason reported, and the secretary waited for;
//! - `unavailable`: called once more, later in the turn; after that, reported blocked;
//! - `REVIEW_ROUND_DENIED`: reported blocked, with the findings and a judgment (a design call: with
//!   the design too);
//! - `fix-unread`: the task goes on, and the person's approval is still waited for;
//! - the last design round with Majors only: the form of `Fixes:` and one more call, while a way is
//!   open; with a Blocker, or with no way left: reported blocked.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the reader is a stand-in script this test writes, which answers
//! what the test put in its reply file (the shape of tests/design_fix_unread_2417.rs). The waits
//! between attempts are cut to a few milliseconds; nothing else waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The person key's content.
const PERSON_KEY: &str = "2873287328732873287328732873287328732873287328732873287328732873";

/// The rule that stays in the worker's rules comes before the call `next` proposes.
const STOP_FIRST: &str = "if the same finding stayed through three rounds, or a fix would undo \
    the last round's fix, report blocked instead";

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

/// The reader. While `<self>.down` is there it fails as codex does at capacity; else it prints the
/// reply the test wrote.
const READER: &str = r#"if [ -e "$0.down" ]; then
  printf '%s\n' '{"type":"turn.started"}'
  printf '%s\n' '{"type":"error","message":"Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)"}'
  exit 1
fi
cat "$0.reply""#;

/// The body every design note here starts with: long enough to be a design.
const BODY: &str = "# Design\nAdd plain source files that answer the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\n";

/// A design on a trust path: no extra round (Issue 1760) applies to it.
const GUARDED: &str = "src/guard.rs";
/// A design on a plain file.
const PLAIN: &str = "src/plain.rs";

/// A design note on `file`, with `fixes` fixes stated in the form `next` gives.
fn note(file: &str, fixes: usize) -> String {
    let mut n = BODY.to_string();
    if fixes > 0 {
        n.push_str("Fixes:\n");
        for i in 1..=fixes {
            n.push_str(&format!("- Major {i}: the test adds that case\n"));
        }
        n.push('\n');
    }
    n.push_str(&format!("Files:\n- {file}\n"));
    n
}

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

struct Org {
    task: String,
    worktree: PathBuf,
    door: Door,
    worker: String,
    secretary: String,
    reader: PathBuf,
}

/// An `in_use` code run of `task` with its own repository, one commit and a clean reader, which is
/// there only when `with_reader`.
fn org(task: &str, with_reader: bool) -> Org {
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
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    let reader = bin.join("other/codex");
    if with_reader {
        common::exe::write(
            &reader,
            format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{READER}\n"),
        );
    }
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(reader.clone(), bin.join("nowhere/claude"))
    .with_review_boundary(pass_through(&state))
    .with_review_waits(vec![Duration::from_millis(5); 3]);
    let o = Org {
        task: task.into(),
        worktree,
        door,
        worker,
        secretary,
        reader,
    };
    std::fs::write(o.worktree.join("a.txt"), "a\n").unwrap();
    git(&o.worktree, &["add", "a.txt"]);
    git(&o.worktree, &["commit", "-q", "-m", "a"]);
    o.findings(0, 0);
    o
}

/// The answer's next step; empty when it says none.
fn next(v: &Value) -> &str {
    v["next"].as_str().unwrap_or_default()
}

/// `said` holds each of `phrases`.
fn says(said: &str, phrases: &[&str]) {
    for p in phrases {
        assert!(said.contains(p), "{p:?} is missing: {said:?}");
    }
}

impl Org {
    /// What the reader answers next, after reads of the diff and the design note when `reads`
    /// (else it opened no file, and the round is not established).
    fn reply(&self, text: &str, reads: bool) {
        let mut out = String::new();
        for file in ["MAKIBA_REVIEW.diff", "MAKIBA_DESIGN.md"] {
            if reads {
                let read = json!({"type": "item.completed", "item": {"type": "command_execution",
                    "command": format!("cat {file}"), "exit_code": 0, "status": "completed"}});
                out.push_str(&format!("{read}\n"));
            }
        }
        let said =
            json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}});
        out.push_str(&format!("{said}\n"));
        std::fs::write(self.reader.with_extension("reply"), out).unwrap();
    }

    fn findings(&self, blocker: u32, major: u32) {
        self.reply(
            &format!("FINDINGS: blocker={blocker} major={major} minor=0"),
            true,
        );
    }

    /// Whether the reader's model is at capacity from now on.
    fn down(&self, down: bool) {
        let mark = self.reader.with_extension("down");
        if down {
            std::fs::write(mark, "").unwrap();
        } else {
            std::fs::remove_file(mark).unwrap();
        }
    }

    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    fn diff(&self) -> Response {
        self.review(json!({"kind": "diff"}))
    }

    fn design(&self, note: &str) -> Response {
        self.review(json!({"kind": "design", "note": note}))
    }

    /// A design round of `note`, which passed as round `round`.
    fn round(&self, note: &str, round: i64) -> Value {
        let v = self.design(note).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["round"], round, "{v}");
        v
    }

    /// The secretary's design allowance for the task.
    fn allow(&self, allowed: i64) {
        self.door
            .handle(
                Some(&self.secretary),
                "review",
                json!({"task": self.task, "kind": "design", "allowed": allowed, "reason": "r"}),
                None,
                true,
            )
            .unwrap();
    }
}

/// The message of a call refused as past its allowance.
fn denied(r: Response) -> String {
    match r {
        Err(e) if e.kind == ErrorKind::Conflict => {
            says(&e.message, &["REVIEW_ROUND_DENIED"]);
            e.message
        }
        other => panic!("expected a refused round, got {other:?}"),
    }
}

/// What a refused call says to do.
const DENIED: [&str; 4] = [
    "do not call review again",
    "report blocked with",
    "the remaining findings and your judgment",
    "a design problem, or separate issues surfacing one after another",
];

#[test]
fn a_round_not_established_says_to_report_the_reason_and_wait() {
    let step = [
        "Do not call review again at once",
        "report the reason",
        "wait for the secretary",
    ];
    let o = org("n1", true);
    o.reply("FINDINGS: blocker=0 major=0 minor=0", false);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    says(next(&v), &step);

    let o = org("n2", false);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["reader"], "none", "{v}");
    says(next(&v), &step);
}

#[test]
fn an_unavailable_round_says_one_more_call_and_then_blocked() {
    let step = [
        "This round was not counted.",
        "If this call was itself the one more call after an unavailable answer, report blocked \
         with the reason.",
        "Else call review once more, later in the turn",
    ];
    let o = org("u1", true);
    o.down(true);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "unavailable", "{v}");
    says(next(&v), &step);
    // A retry that passes says no step, and a later unavailable answer is a first one again.
    o.down(false);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(next(&v), "", "{v}");
    o.down(true);
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "unavailable", "{v}");
    says(next(&v), &step);
}

#[test]
fn a_refused_call_says_what_to_report_blocked_with() {
    let o = org("d1", true);
    let finding = "[Major] a.txt:1 - a case is missing - add it";
    o.reply(
        &format!("{finding}\nFINDINGS: blocker=0 major=1 minor=0"),
        true,
    );
    for _ in 1..=3 {
        o.diff().unwrap();
    }
    let m = denied(o.diff());
    says(&m, &DENIED);
    says(&m, &[finding]);
    assert!(!m.contains("your design"), "{m}");

    // A design call, at the maximum and with an allowance below it: the design too.
    for (task, allowed) in [("d2", 3), ("d3", 2)] {
        let o = org(task, true);
        o.allow(allowed);
        o.findings(1, 0);
        for round in 1..=allowed {
            o.round(&note(PLAIN, 0), round);
        }
        let m = denied(o.design(&note(PLAIN, 0)));
        says(&m, &DENIED);
        says(&m, &["report blocked with your design,"]);
    }
}

#[test]
fn a_last_design_round_with_majors_says_the_form_of_the_fixes_and_one_more_call() {
    let form = [
        "In the whole design, in place of any earlier `Fixes:` part, write a line `Fixes:` alone, \
         then one line `- <fix>` per Major",
        "no tab or other control character, at most 20 lines of at most 400 bytes",
        "then a blank line, and call review once more",
        "one extra round or answers fix-unread",
        STOP_FIRST,
    ];
    let o = org("m1", true);
    o.findings(0, 1);
    for round in 1..=2 {
        let v = o.round(&note(PLAIN, 0), round);
        assert_eq!(next(&v), "", "before the last round: {v}");
    }
    let v = o.round(&note(PLAIN, 0), 3);
    says(next(&v), &form);
    // The note in that form gets the extra round, which says the same.
    let v = o.round(&note(PLAIN, 1), 4);
    assert!(v["extra"].is_string(), "{v}");
    says(next(&v), &form);
    // Its fixes replaced, the next call goes on without a round.
    let v = o.design(&note(PLAIN, 2)).unwrap();
    assert_eq!(v["verdict"], "fix-unread", "{v}");
    says(
        next(&v),
        &[
            "Go on as after a round with neither Blocker nor Major",
            "report the design with this answer",
            "A design that touches a trust boundary still waits for the person's approval.",
        ],
    );
    says(
        v["text"].as_str().unwrap_or_default(),
        &[
            "No round ran.",
            "Each full diff round asks its reader a FIX D<n> verdict on each fix until one \
             answers it",
            "a short round on words or comments alone does not",
        ],
    );
}

/// `next` when only the extra round is open: no bound of `fix-unread` is named.
fn only_the_extra_round(v: &Value) {
    says(
        next(v),
        &[
            "If the design's `Files:` touch no trust boundary and no existing test",
            "in place of any earlier `Fixes:` part, a line `Fixes:` alone, then one line \
             `- <fix>` per Major, then a blank line, and call review once more",
            "Else report blocked with the design and the findings.",
            STOP_FIRST,
        ],
    );
    assert!(!next(v).contains("at most"), "{v}");
    assert!(!next(v).contains("fix-unread"), "{v}");
}

/// `next` when no design round can run without `who`.
fn no_way_left(v: &Value, who: &str) {
    says(
        next(v),
        &["Report blocked with the design and the findings", who],
    );
    assert!(!next(v).contains("Fixes:"), "{v}");
}

const THE_PERSON: &str = "no further design round runs without the person's yes";
const THE_SECRETARY: &str = "only the secretary raises the allowance";

#[test]
fn more_majors_than_fix_unread_takes_leave_only_the_extra_round() {
    let o = org("m2", true);
    o.findings(0, 21);
    for round in 1..=2 {
        o.round(&note(PLAIN, 0), round);
    }
    only_the_extra_round(&o.round(&note(PLAIN, 0), 3));
    let v = o.round(&note(PLAIN, 21), 4);
    assert!(v["extra"].is_string(), "{v}");
    no_way_left(&v, THE_PERSON);
    denied(o.design(&note(PLAIN, 21)));
}

#[test]
fn a_spent_fix_unread_leaves_only_the_extra_round() {
    let o = org("m3", true);
    o.allow(2);
    o.findings(0, 1);
    for round in 1..=2 {
        o.round(&note(GUARDED, 0), round);
    }
    let v = o.design(&note(GUARDED, 1)).unwrap();
    assert_eq!(v["verdict"], "fix-unread", "{v}");
    o.allow(3);
    only_the_extra_round(&o.round(&note(PLAIN, 0), 3));
    let v = o.round(&note(PLAIN, 1), 4);
    assert!(v["extra"].is_string(), "{v}");
    no_way_left(&v, THE_PERSON);
    denied(o.design(&note(PLAIN, 1)));
}

#[test]
fn a_last_design_round_with_a_blocker_says_to_report_blocked() {
    for (task, allowed, who) in [("b1", 3, THE_PERSON), ("b2", 2, THE_SECRETARY)] {
        let o = org(task, true);
        o.allow(allowed);
        o.findings(1, 1);
        for round in 1..allowed {
            let v = o.round(&note(PLAIN, 0), round);
            assert_eq!(next(&v), "", "before the last round: {v}");
        }
        no_way_left(&o.round(&note(PLAIN, 0), allowed), who);
    }
}

#[test]
fn a_clean_round_says_no_step() {
    let o = org("c1", true);
    o.allow(1);
    let v = o.round(&note(PLAIN, 0), 1);
    assert_eq!(next(&v), "", "{v}");
    let v = o.diff().unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(next(&v), "", "{v}");
}
