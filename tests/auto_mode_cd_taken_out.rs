//! Issue 1724: Claude Code takes `cd <folder> && ` out of a Bash command when the session is in
//! that folder, before the hook is given it, and the worker reports what it typed. Such a report
//! names the refusal, and the person is asked.
//!
//! As in `auto_mode_whole_step.rs`: the real hook, a `Door` in this process, and the pass called
//! by the test. No daemon, no GitHub, and no assertion waits on time.

use makiba::base::stub::Stub;
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

const TASK: &str = "r1-5";
/// One long line as the hook is given it: several commands, pipes, an awk program, backslashes.
const STEP: &str = r#"printf 'a 1\nb 2\n' | sort -r > list.txt; wc -l < list.txt && awk '{t+=$2} END{if(NR) printf "%d rows, total %.1f\n", NR, t}' list.txt; sed -n 's/^\(a\|b\) .*/\1/p' list.txt | uniq"#;
const NONE_NAMED: &str = "Auto mode refused a step of task r1-5 and its worker reported blocked. Keep the task and its work as they are; do not retry it and do not type. The step it reports matches no one refusal makibad recorded, so the person was not asked: have the worker report it again, whole and word for word in a code fence (a tool other than Bash: its name and its input as JSON), without running it.";

/// One organization: an active range and its run `TASK`.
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

/// `text` in a code fence, as a worker reports it.
fn fenced(text: &str) -> String {
    format!("\n\n````\n{text}\n````\n\n(Bash; nothing of it ran.)")
}

impl Org {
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
        let hooks = hooks.to_str().unwrap();
        git(&["-C", wt, "config", "core.hooksPath", hooks]);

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
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 SELECT id, 's1', 'claude', 'b', ?1, 'verified' FROM runs",
                [wt],
            )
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

    /// The refusal of `command`, as Claude Code gives it to the hook.
    fn refused(&mut self, command: &str) {
        self.calls += 1;
        let payload = json!({
            "session_id": "c1", "transcript_path": "/t.jsonl",
            "cwd": self.root.join("worktree"), "permission_mode": "auto",
            "hook_event_name": "PermissionDenied", "tool_name": "Bash", "tool_input": {"command": command},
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

    /// The worker's blocked report of `step`, then a pass.
    fn reported(&mut self, step: &str) {
        let args = json!({"state": "blocked", "task": TASK,
                          "text": format!("Auto mode refused: {step}")});
        self.door
            .handle(Some(&self.worker), "report", args, None, true)
            .unwrap_or_else(|e| panic!("{:?}", e.kind));
        self.pass.pass(&self.w).unwrap();
    }

    fn strings(&self, sql: &str) -> Vec<String> {
        let mut q = self.w.conn().prepare(sql).unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The questions to the person, oldest first.
    fn questions(&self) -> Vec<String> {
        self.strings("SELECT question FROM pending ORDER BY id")
    }

    /// The notices to the secretary that no refusal is named.
    fn none_named(&self) -> usize {
        self.strings("SELECT body FROM messages WHERE kind = 'notice' AND recipient = 'secretary'")
            .iter()
            .filter(|b| *b == NONE_NAMED)
            .count()
    }
}

/// The question of a one-line step.
fn asked(step: &str) -> String {
    format!(
        "Auto mode refused a step of task r1-5: Bash: {step}. Should the worker try the same step once more?"
    )
}

/// `STEP` as the worker typed it, from the folder `dir`.
fn typed(dir: &Path) -> String {
    format!("cd {} && {STEP}", dir.display())
}

#[test]
fn a_step_typed_with_a_cd_to_the_worktree_asks_the_person() {
    for prefix in ["", "Bash:"] {
        let mut org = Org::new();
        let said = typed(&org.root.join("worktree"));
        org.refused("ls before");
        org.refused(STEP);
        org.refused("ls later");
        org.reported(&format!("{prefix}{}", fenced(&said)));
        assert_eq!(org.questions(), [asked(STEP)], "{prefix:?}");
        assert_eq!(org.none_named(), 0, "{prefix:?}");
    }
}

#[test]
fn the_step_recorded_with_its_cd_is_taken_before_the_one_without() {
    let mut org = Org::new();
    let said = typed(&org.root.join("worktree"));
    org.refused(&said);
    org.refused(STEP);
    org.reported(&fenced(&said));
    assert_eq!(org.questions(), [asked(&said)]);
    assert_eq!(org.none_named(), 0);
}

#[test]
fn a_cd_elsewhere_or_another_step_after_the_cd_names_nothing() {
    for case in 0..4 {
        let mut org = Org::new();
        let home = org.root.join("worktree");
        let said = match case {
            0 => typed(&org.root),
            1 => typed(&home.join("sub")),
            2 => format!("{} --more", typed(&home)),
            _ => format!("cd {} ; {STEP}", home.display()),
        };
        org.refused(STEP);
        org.reported(&fenced(&said));
        assert!(org.questions().is_empty(), "{said}: {:?}", org.questions());
        assert_eq!(org.none_named(), 1, "{said}");
    }
}
