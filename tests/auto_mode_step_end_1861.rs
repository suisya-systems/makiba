//! Issue 1861: the question of a step auto mode refused, and the worker's message of the person's
//! yes that quotes it, show the step whole to the last character. A step that starts or ends in
//! whitespace is shown below the question with its end marked, so a trailing escaped space or a
//! final newline is seen; any other step is shown as before.
//!
//! As in `auto_mode_exact_step_1855.rs`: the refusal is given to the real `makiba hook
//! auto-refused`, the report and the answer go through a `Door` in this process, and the test
//! calls the pass.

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
    person: String,
    pass: AutoRefused,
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
        let person = key(Role::Person, "person", None);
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
            person,
            pass,
        }
    }

    /// Auto mode refused the Bash command `command`, as Claude Code gives it to the hook.
    fn refused(&self, command: &str) {
        let payload = json!({
            "session_id": "c1", "transcript_path": "/t.jsonl",
            "cwd": self.root.join("worktree"), "permission_mode": "auto",
            "hook_event_name": "PermissionDenied", "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_use_id": "toolu_1", "reason": "[Some Kind]",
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

    /// The worker's blocked report of `step` in a code fence, to the last character, then a pass.
    fn reported(&mut self, step: &str) {
        let said = format!("```bash\n{step}\n```\n\nThe work is kept.");
        let args = json!({"state": "blocked", "task": TASK,
                          "text": format!("Auto mode refused: {said}")});
        self.door
            .handle(Some(&self.worker), "report", args, None, true)
            .unwrap_or_else(|e| panic!("{:?}", e.kind));
        self.pass.pass(&self.w).unwrap();
    }

    /// The one entry that asks the person: its id and question.
    fn entry(&self) -> (i64, String) {
        self.w
            .conn()
            .query_row("SELECT id, question FROM pending", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
    }

    /// The person's yes to entry `id`, then what reached the worker.
    fn yes(&self, id: i64) -> Vec<String> {
        self.door
            .handle(
                Some(&self.person),
                "answer",
                json!({"id": id, "answer": "yes"}),
                None,
                true,
            )
            .unwrap_or_else(|e| panic!("{:?}", e.kind));
        let mut q = self
            .w
            .conn()
            .prepare("SELECT body FROM messages WHERE recipient = ?1 ORDER BY id")
            .unwrap();
        q.query_map([format!("w-{TASK}")], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

/// The question that the refused `step` asks, and the worker's message of the person's yes.
fn asked_and_told(step: &str) -> (String, Vec<String>) {
    let mut org = Org::new();
    org.refused(step);
    org.reported(step);
    let (id, question) = org.entry();
    let told = org.yes(id);
    let yes = format!("Answer to pending entry {id} ({question}): yes");
    assert_eq!(told, vec![yes], "{step:?}");
    (question, told)
}

const ASK: &str = "Should the worker try the same step once more?";

#[test]
fn a_trailing_space_or_newline_is_shown_with_the_end_of_the_step_marked() {
    let below = "Auto mode refused a step of task r1-5: Bash: the whole step is below, up to the mark [end of step].";
    for (step, shown) in [
        ("touch name\\ ", "touch name\\ [end of step]"),
        ("echo one\n", "echo one\n[end of step]"),
    ] {
        let (question, told) = asked_and_told(step);
        assert_eq!(question, format!("{below} {ASK}\n\n{shown}\n"), "{step:?}");
        assert!(told[0].contains(&format!("\n\n{shown}\n")), "{told:?}");
    }
}

#[test]
fn a_step_with_no_trailing_whitespace_is_shown_as_before() {
    let (question, _) = asked_and_told("echo one");
    assert_eq!(
        question,
        format!("Auto mode refused a step of task r1-5: Bash: echo one. {ASK}")
    );
    let (question, _) = asked_and_told("touch name\\");
    assert_eq!(
        question,
        format!("Auto mode refused a step of task r1-5: Bash: touch name\\. {ASK}")
    );
    let step = "echo one\necho two";
    let (question, _) = asked_and_told(step);
    assert_eq!(
        question,
        format!(
            "Auto mode refused a step of task r1-5: Bash: the whole step is below. {ASK}\n\n{step}\n"
        )
    );
}
