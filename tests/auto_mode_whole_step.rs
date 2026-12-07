//! Issue 1496: the stop on a step auto mode refused is of the step the worker reported and no
//! other, and the person reads the whole of it.
//!
//! As in `auto_mode_refused.rs`: the refusal is given to the real `makiba hook auto-refused`, the
//! reports and answers go through a `Door` in this process, and the test calls the pass. No
//! daemon, no GitHub, and no assertion waits on time.

use makiba::base::stub::Stub;
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const TASK: &str = "r1-5";
const STEP: &str = "git commit -q -F .makiba-keep/msg.txt";
const NONE_NAMED: &str = "Auto mode refused a step of task r1-5 and its worker reported blocked. Keep the task and its work as they are; do not retry it and do not type. The step it reports matches no one refusal makibad recorded, so the person was not asked: have the worker report it again, whole and word for word in a code fence (a tool other than Bash: its name and its input as JSON), without running it.";

/// One organization: an active range and its run `TASK`.
struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
    door: Door,
    worker: String,
    person: String,
    pass: AutoRefused,
    calls: u32,
}

fn git(args: &[&str]) {
    let out = Command::new("git").args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// `text` in a code fence.
fn fenced(text: &str) -> String {
    format!("```bash\n{text}\n```\n\nThe work is kept.")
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
            calls: 0,
        }
    }

    /// The refusal of a call of `tool` with `input`, as Claude Code gives it to the hook.
    fn refused_tool(&mut self, tool: &str, input: &Value) {
        self.calls += 1;
        let payload = json!({
            "session_id": "c1", "transcript_path": "/t.jsonl",
            "cwd": self.root.join("worktree"), "permission_mode": "auto",
            "hook_event_name": "PermissionDenied", "tool_name": tool, "tool_input": input,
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

    fn refused(&mut self, command: &str) {
        self.refused_tool("Bash", &json!({"command": command}));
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

    fn told(&self) -> Vec<String> {
        self.strings("SELECT body FROM messages WHERE recipient = 'w-r1-5' ORDER BY id")
    }

    /// The text of `makiba status`.
    fn status(&self) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .arg("status")
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

/// The question of a one-line step.
fn one_line(tool: &str, step: &str) -> String {
    format!(
        "Auto mode refused a step of task r1-5: {tool}: {step}. Should the worker try the same step once more?"
    )
}

/// The question of a Bash step of several lines.
fn below(step: &str) -> String {
    format!("{}\n\n{step}", one_line("Bash", "the whole step is below"))
}

#[test]
fn a_report_of_another_step_asks_nothing_and_an_exact_one_then_asks() {
    let mut org = Org::new();
    org.refused("rm -rf build");
    org.reported(&format!("`{STEP}`"));
    org.pass.pass(&org.w).unwrap();
    AutoRefused::new(&org.root.join("state"))
        .pass(&org.w)
        .unwrap();
    assert!(org.questions().is_empty(), "{:?}", org.questions());
    assert_eq!(org.none_named(), 1);
    assert!(org.told().is_empty(), "{:?}", org.told());

    org.reported("`rm -rf build`\n\nThat one.");
    assert_eq!(org.questions(), [one_line("Bash", "rm -rf build")]);
    assert_eq!(org.none_named(), 1);
}

#[test]
fn a_part_of_a_command_or_more_than_it_names_nothing() {
    let more = format!("{STEP} --amend");
    let said = [
        "git",
        "`git commit`",
        "",
        "```\ngit commit\n```",
        &more,
        "`not closed",
    ];
    for said in said {
        let mut org = Org::new();
        org.refused(STEP);
        org.reported(said);
        assert!(
            org.questions().is_empty(),
            "{said:?}: {:?}",
            org.questions()
        );
        assert_eq!(org.none_named(), 1, "{said:?}");
    }
}

#[test]
fn a_whole_step_is_named_in_every_form() {
    let forms = [
        STEP.to_string(),
        format!("`{STEP}` and more words"),
        format!("\n```\n{STEP}\n```"),
        fenced(STEP),
        format!("Bash: {STEP}"),
        format!("Bash: `{STEP}`"),
    ];
    for said in forms {
        let mut org = Org::new();
        org.refused(STEP);
        org.refused("ls later");
        org.reported(&said);
        assert_eq!(org.questions(), [one_line("Bash", STEP)], "{said:?}");
        assert_eq!(org.none_named(), 0, "{said:?}");
    }
}

#[test]
fn of_steps_that_begin_alike_the_one_reported_is_asked() {
    let steps = [
        "cd work",
        "cd work\n\nrm -rf build",
        "cd work\nrm -rf one",
        "cd work\nrm -rf `two`",
    ];
    for (i, step) in steps.iter().enumerate() {
        let mut org = Org::new();
        for s in steps {
            org.refused(s);
        }
        org.reported(&fenced(step));
        let want = if i == 0 {
            one_line("Bash", step)
        } else {
            below(step)
        };
        let got = org.questions();
        assert_eq!(got.len(), 1, "{step:?}: {got:?}");
        assert_eq!(got[0].trim_end(), want);
    }
    // Without its fence, a step is not taken for the one it begins with.
    let mut org = Org::new();
    org.refused(steps[0]);
    org.reported(steps[1]);
    assert!(org.questions().is_empty(), "{:?}", org.questions());
}

#[test]
fn the_whole_step_is_in_the_question_and_in_the_yes() {
    let long = format!("echo {}end", "word ".repeat(600));
    let lines: String = (0..200)
        .map(|i| format!("echo line number {i}\n"))
        .collect();
    for (step, want) in [
        (long.as_str(), one_line("Bash", &long)),
        (lines.trim_end(), below(lines.trim_end())),
    ] {
        assert!(step.len() > 2000);
        let mut org = Org::new();
        org.refused(step);
        org.reported(&fenced(step));
        let got = org.questions();
        assert_eq!(got.len(), 1);
        assert!(got[0].trim_end() == want, "{}", got[0]);
        let id: i64 = org
            .w
            .conn()
            .query_row("SELECT id FROM pending", [], |r| r.get(0))
            .unwrap();
        let yes = json!({"id": id, "answer": "yes"});
        org.door
            .handle(Some(&org.person), "answer", yes, None, true)
            .unwrap_or_else(|e| panic!("{:?}", e.kind));
        let told = org.told();
        assert_eq!(told.len(), 1);
        assert!(
            told[0].contains(step) && told[0].ends_with(": yes"),
            "{}",
            told[0]
        );
    }
}

#[test]
fn status_prints_every_line_of_the_step_and_hides_none() {
    let mut org = Org::new();
    let step = "cat <<EOF\nrm -rf build\rls\n\tlast line\nEOF";
    org.refused(step);
    org.reported(&fenced(step));
    let text = org.status();
    for line in [
        "    cat <<EOF\n",
        "    rm -rf build\\rls\n",
        "    \tlast line\n",
        "    EOF\n",
    ] {
        assert!(text.contains(line), "{line:?} in:\n{text}");
    }
    assert!(!text.contains('\r'), "{text:?}");
}

#[test]
fn a_tool_other_than_bash_is_named_by_one_value_or_its_whole_input() {
    let path = "/w/a.txt";
    let one = json!({"file_path": path, "content": "one\ntwo"});
    let two = json!({"file_path": path, "content": "three"});
    let mut org = Org::new();
    org.refused_tool("Write", &one);
    org.refused("ls later");
    org.reported(&format!("`Write {path}`"));
    let question = |input: &Value| one_line("Write", &input.to_string());
    assert_eq!(org.questions(), [question(&one)]);

    // Two that fit: none, until the input says which.
    let mut org = Org::new();
    org.refused_tool("Write", &one);
    org.refused_tool("Write", &two);
    org.reported(&format!("Write {path}"));
    assert!(org.questions().is_empty(), "{:?}", org.questions());
    assert_eq!(org.none_named(), 1);
    org.reported(&format!(
        "Write\n{}",
        fenced(&serde_json::to_string_pretty(&one).unwrap())
    ));
    assert_eq!(org.questions(), [question(&one)]);

    // A field named `command` is not the whole input.
    let input = json!({"command": "start", "target": "the other host"});
    let mut org = Org::new();
    org.refused_tool("mcp__x__run", &input);
    org.reported("mcp__x__run: start");
    assert_eq!(
        org.questions(),
        [one_line("mcp__x__run", &input.to_string())]
    );
}
