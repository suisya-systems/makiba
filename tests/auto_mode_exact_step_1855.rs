//! Issue 1855: a report names a Bash step auto mode refused only when it is that step to the last
//! character. A step that differs from the recorded one only in a trailing escaped space or a
//! final newline names nothing, so the person's yes to one step never covers another.
//!
//! As in `auto_mode_whole_step.rs`: the refusal is given to the real `makiba hook auto-refused`,
//! the reports go through a `Door` in this process, and the test calls the pass.

use makiba::base::stub::Stub;
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const TASK: &str = "r1-5";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
    door: Door,
    worker: String,
    pass: AutoRefused,
    calls: u32,
}

fn git(args: &[&str]) {
    let out = Command::new("git").args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

impl Org {
    /// An active range and its run `TASK`, whose worktree's hooks write the refusal records.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let state = root.join("state");
        let worktree = root.join("worktree");
        std::fs::create_dir_all(state.join("git")).unwrap();
        let (dir, wt) = (state.join("git").join(TASK), worktree.to_str().unwrap());
        git(&[
            "init",
            "-q",
            "--separate-git-dir",
            dir.to_str().unwrap(),
            wt,
        ]);
        let hooks = state.join("git-hooks");
        git(&[
            "-C",
            wt,
            "config",
            "core.hooksPath",
            hooks.to_str().unwrap(),
        ]);

        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                     brief_head, proposed_by, status, approved_by, approved_at)
                 VALUES (1, ?1, '[5]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [project],
            )
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1", [])
            .unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs", [], |r| r.get(0))
            .unwrap();
        let key = |role, id: &str, run| issue_key(&w, role, id, run, None).unwrap();
        let worker = key(Role::Worker, &format!("w-{TASK}"), Some(run));
        key(Role::Secretary, "secretary", None);
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let pass = AutoRefused::new(&state);
        Org {
            _tmp: tmp,
            root,
            w,
            door,
            worker,
            pass,
            calls: 0,
        }
    }

    /// Auto mode refused the Bash command `command`, as Claude Code gives it to the hook.
    fn refused(&mut self, command: &str) {
        self.calls += 1;
        let payload = json!({
            "session_id": "c1", "transcript_path": "/t.jsonl",
            "cwd": self.root.join("worktree"), "permission_mode": "auto",
            "hook_event_name": "PermissionDenied", "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_use_id": format!("toolu_{}", self.calls), "reason": "[Some Kind]",
        });
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "auto-refused"])
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    }

    /// The worker's blocked report, `said` after its first words, then a pass.
    fn reported(&mut self, said: &str) {
        let args = json!({"state": "blocked", "task": TASK,
                          "text": format!("Auto mode refused: {said}")});
        self.door
            .handle(Some(&self.worker), "report", args, None, true)
            .unwrap_or_else(|e| panic!("{:?}", e.kind));
        self.pass.pass(&self.w).unwrap();
    }

    /// How many entries ask the person.
    fn asked(&self) -> i64 {
        self.w
            .conn()
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }
}

/// `step` in a code fence, to the last character.
fn fenced(step: &str) -> String {
    format!("```bash\n{step}\n```\n\nThe work is kept.")
}

#[test]
fn a_trailing_escaped_space_or_a_final_newline_names_another_step() {
    // (the step refused, what the worker reports)
    let cases = [
        // The recorded step ends in an escaped space; the report has the backslash alone.
        ("touch name\\ ", fenced("touch name\\")),
        ("touch name\\ ", "touch name\\".to_string()),
        ("touch name\\ ", "Bash: touch name\\".to_string()),
        ("touch name\\ ", "`touch name\\`".to_string()),
        // The report adds an escaped space that the recorded step does not have.
        ("touch name\\", fenced("touch name\\ ")),
        ("touch name\\", "touch name\\ ".to_string()),
        ("touch name\\", "Bash: touch name\\ ".to_string()),
        ("touch name\\", "`touch name\\ `".to_string()),
        // The recorded step ends in a newline; the report does not, and the other way round.
        ("echo one\n", fenced("echo one")),
        ("echo one\n", "echo one".to_string()),
        ("echo one\n", "`echo one`".to_string()),
        ("echo one", fenced("echo one\n")),
    ];
    for (step, said) in &cases {
        let mut org = Org::new();
        org.refused(step);
        org.reported(said);
        assert_eq!(org.asked(), 0, "refused {step:?}, reported {said:?}");
    }
}

#[test]
fn the_same_step_to_the_last_character_still_asks() {
    for step in ["touch name\\ ", "touch name\\", "echo one\n", "echo one"] {
        let mut org = Org::new();
        org.refused(step);
        org.reported(&fenced(step));
        assert_eq!(org.asked(), 1, "{step:?}");
    }
}
