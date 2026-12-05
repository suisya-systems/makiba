//! Issue 527: a design review spends its one round only on a note the reader can use. The reader
//! sees the run's committed head plus the note and nothing else, so the door's verb `review` with
//! kind design refuses, as usage and before a round is counted or a reader runs, a note shorter
//! than a floor and a note that names a file which is under the worktree but not in the committed
//! head; the refusal says the whole design text must be the note. A full note is then reviewed in
//! the round the refused calls did not use. The worker rules say the same.
//!
//! Built like `tests/review_diff_note.rs`: the door runs in this process on the stand-in base and
//! is called as a tool, the readers are stand-in scripts named to the door with
//! `Door::with_review_programs`, and a stand-in boundary runs what follows `--`.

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

/// A design note the reader can use: the whole design, naming only committed files and files the
/// design will create.
const FULL: &str = "# Design\n\nChange file.txt and a.txt: each gets a second line. Add the new file \
docs/design/new-plan.md with the reasons. Nothing else changes; the tests read file.txt.\n";

/// Issue 909: the rest of a design note, so that a short one clears the floor of 200 bytes; it
/// names no file (no slash, no dot), so the door's path check finds nothing in it.
const REST: &str = "The reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it";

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
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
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

/// What the "other" stand-in does when asked to review: it reads the diff and the design note
/// and answers with the findings line.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#;

/// What the "same" stand-in does: it keeps its stdin (the prompt), reads once, and answers.
const SAME_OK: &str = r#"cat > "$0.stdin"
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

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

/// The review calls (not `login status`) a stand-in received: each its list of arguments.
fn reviews(path: &Path) -> Vec<Vec<String>> {
    let bytes = std::fs::read(path.with_extension("args")).unwrap_or_default();
    bytes
        .split(|b| *b == 0x1e)
        .filter(|c| !c.is_empty())
        .map(|c| {
            c.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
        })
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
    stand_in(&other, 0, OTHER_OK);
    stand_in(&same, 0, SAME_OK);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
    }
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

    fn started(&self, mode: &str) -> usize {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.query_row(
            "SELECT count(*) FROM events WHERE kind = 'codex_round_started'
             AND json_extract(payload_json, '$.task') = ?1
             AND json_extract(payload_json, '$.mode') = ?2",
            [&self.task, mode],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as usize
    }
}

/// The refusal of a note the reader cannot use: usage, saying what the reader sees.
fn refused(r: Response, what: &str) -> String {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Usage, "{what}: {e:?}");
            assert!(
                e.message.contains("committed head"),
                "{what}: {}",
                e.message
            );
            assert!(e.message.contains("note"), "{what}: {}", e.message);
            e.message
        }
        Ok(v) => panic!("{what}: the note was reviewed: {v}"),
    }
}

/// 1. A design note that names a file under the worktree which is not committed (the r13-272 and
///    r13-343 cases: a summary pointing at an untracked docs/design file), in any of the ways a
///    note names a path, is refused as usage without a round or a reader; then the full note is
///    reviewed in round 1.
#[test]
fn a_note_naming_an_untracked_file_is_refused_without_the_round() {
    let o = org("dz1");
    o.commit("a.txt");
    let plan = o.worktree.join("docs/design/plan.md");
    std::fs::create_dir_all(plan.parent().unwrap()).unwrap();
    std::fs::write(&plan, "# The full design\nthat the reader never sees\n").unwrap();
    let abs = plan.to_string_lossy().into_owned();
    for note in [
        "Summary of the design; the full design is in docs/design/plan.md.".to_string(),
        format!("Summary of the design; the full design is in {abs}"),
        "Summary of the design; read `docs/design/plan.md` for the rest.".to_string(),
        "Summary of the design; see [the plan](docs/design/plan.md).".to_string(),
        "Summary of the design; see **docs/design/plan.md** for the rest.".to_string(),
        "Summary of the design; see ./docs/design/plan.md:12 for the rest.".to_string(),
    ] {
        let note = format!("{note}\n\n{REST}");
        let m = refused(o.review(json!({"kind": "design", "note": note})), &note);
        assert!(
            m.contains("docs/design/plan.md"),
            "the path is not named: {m}"
        );
    }
    assert_eq!(o.started("design"), 0, "a refused note used the round");
    assert!(reviews(&o.other).is_empty(), "a reader ran");
    let v = o
        .review(json!({"kind": "design", "note": format!("{FULL}\n{REST}")}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(o.started("design"), 1);
    assert_eq!(reviews(&o.other).len(), 1);
}

/// 2. A placeholder note shorter than the floor (the r13-300 case, "SEE_BELOW") is refused as
///    usage without a round or a reader.
#[test]
fn a_placeholder_note_is_refused_without_the_round() {
    let o = org("dz2");
    o.commit("a.txt");
    for note in ["SEE_BELOW", "TBD", "  see design \n"] {
        refused(o.review(json!({"kind": "design", "note": note})), note);
    }
    assert_eq!(o.started("design"), 0, "a refused note used the round");
    assert!(reviews(&o.other).is_empty(), "a reader ran");
}

/// 3. A worktree file named like the snapshot's own design file, but untracked, is not seen by
///    the reader either: a note pointing at it is refused. Committed files (with a line
///    reference) and files the design will create are not refused.
#[test]
fn only_files_outside_the_committed_head_are_refused() {
    let o = org("dz3");
    o.commit("a.txt");
    std::fs::write(o.worktree.join("MAKIBA_DESIGN.md"), "the whole design\n").unwrap();
    refused(
        o.review(json!({"kind": "design", "note": format!("The complete design is in MAKIBA_DESIGN.md, read it.\n\n{REST}")})),
        "MAKIBA_DESIGN.md",
    );
    assert_eq!(o.started("design"), 0, "a refused note used the round");
    let v = o
        .review(json!({"kind": "design", "note": format!("# Design\nChange `a.txt` (see a.txt:1) and file.txt; add docs/design/new-plan.md.\n\n{REST}")}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(o.started("design"), 1);
}

/// 4. The worker rules say that the reader sees only the committed head plus the note.
#[test]
fn the_worker_rules_say_the_note_is_the_whole_design() {
    let rules = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/worker/rules.md"),
    )
    .unwrap();
    assert!(
        rules.contains("sees only your committed head plus the note"),
        "the worker rules do not carry the design note rule"
    );
}
