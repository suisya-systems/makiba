//! Issue 2616: on a Mac an agent whose sandbox cannot start goes on, so makiba starts none there.
//! makibad asks before each launch whether a sandbox starts, and fails the launch with the reason
//! when none does; `makiba up` refuses in the conversation language.
//!
//! A stand-in takes the place of `/usr/bin/sandbox-exec`, so all of it runs on every system.
//! Nothing here is a measurement of macOS.

mod common;

use makiba::agents::SandboxTrial;
use makiba::base::stub::Stub;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::launch::{Launch, add_launch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role, TAG_ORG, TAG_SPAWN, TAG_TASK_ID};
use makiba::up::sandbox_judged;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

const WORDS: &str = "stand-in: Operation not permitted";

/// An organization's folder and a stand-in that keeps the arguments of each run and ends with
/// `exit`.
struct Org {
    root: PathBuf,
    w: StateWriter,
    trial: SandboxTrial,
    _tmp: tempfile::TempDir,
}

fn org(exit: i32) -> Org {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (state, bin) = (root.join("state"), root.join("bin"));
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let program = bin.join("sandbox-exec");
    common::exe::write(
        &program,
        format!(
            "#!/bin/sh\nprintf '%s|' \"$@\" >> '{}'\necho >> '{0}'\n[ {exit} = 0 ] || echo '{WORDS}' >&2\nexit {exit}\n",
            root.join("runs").display()
        ),
    );
    Org {
        w: StateWriter::open(&state.join("state.db")).unwrap(),
        trial: SandboxTrial::of(&program),
        root,
        _tmp: tmp,
    }
}

impl Org {
    fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    /// The arguments of each run of the stand-in, each followed by `|`.
    fn runs(&self) -> Vec<String> {
        let kept = fs::read_to_string(self.root.join("runs")).unwrap_or_default();
        kept.lines().map(String::from).collect()
    }

    /// A launch of worker `task`, ready to start, with the spawn id given.
    fn worker(&self, task: &str, spawn: &str) {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                status: Some("queued"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'claude_code', 'b', ?3,
                         'settings_ready')",
                [task, spawn, &self.root.to_string_lossy()],
            )
            .unwrap();
    }

    /// A launch of `role` without a run, ready to start: its spawn id.
    fn without_run(&self, role: Role) -> String {
        let spawn = add_launch(&self.w, role, &self.root, "b", None, "claude_code").unwrap();
        self.w
            .conn()
            .execute(
                "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1",
                [&spawn],
            )
            .unwrap();
        spawn
    }

    fn pass(&self, base: &dyn Base) -> Vec<String> {
        Launch::new(&self.state(), "127.0.0.1:1".into())
            .with_sandbox(self.trial.clone())
            .pass(&self.w, base)
            .unwrap()
    }

    fn text(&self, sql: &str, key: &str) -> String {
        self.w
            .conn()
            .query_row(sql, [key], |r| r.get(0))
            .unwrap_or_else(|e| panic!("{sql} {key}: {e}"))
    }

    fn stage(&self, spawn: &str) -> String {
        self.text("SELECT stage FROM run_launch WHERE spawn_id = ?1", spawn)
    }

    fn reason(&self, spawn: &str) -> String {
        self.text(
            "SELECT COALESCE(failed_reason, '') FROM run_launch WHERE spawn_id = ?1",
            spawn,
        )
    }

    fn keys(&self, spawn: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM agents WHERE spawn_id = ?1",
                [spawn],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn terminal(&self, base: &Stub, name: &str, task: &str, spawn: &str) {
        let org = self.state().to_string_lossy().into_owned();
        let tags = [(TAG_ORG, &*org), (TAG_TASK_ID, task), (TAG_SPAWN, spawn)];
        base.launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: name.into(),
            tags: BTreeMap::from(tags.map(|(k, v)| (k.to_string(), v.to_string()))),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
    }
}

#[test]
fn the_trial_starts_a_sandbox_that_allows_everything_and_runs_nothing() {
    let o = org(0);
    assert_eq!(o.trial.refused(), None);
    assert_eq!(o.runs(), ["-p|(version 1)(allow default)|/usr/bin/true|"]);
    let program = o.root.join("bin/sandbox-exec");
    let line = format!(
        "{} -p '(version 1)(allow default)' /usr/bin/true",
        program.display()
    );
    assert_eq!(o.trial.line(), line);
}

#[test]
fn a_program_that_fails_or_is_missing_is_a_refusal_that_says_why() {
    let o = org(71);
    let why = o.trial.refused().expect("exit 71 is a refusal");
    assert!(why.contains(WORDS), "{why}");
    assert!(why.contains(&o.trial.line()), "{why}");
    let none = SandboxTrial::of(&o.root.join("none"));
    let why = none.refused().expect("a missing program is a refusal");
    assert!(why.contains("is not there"), "{why}");
}

#[test]
fn only_macos_is_asked() {
    assert_eq!(SandboxTrial::here().is_some(), cfg!(target_os = "macos"));
    if let Some(trial) = SandboxTrial::here() {
        let line = "/usr/bin/sandbox-exec -p '(version 1)(allow default)' /usr/bin/true";
        assert_eq!(trial.line(), line);
    }
}

#[test]
fn makibad_starts_no_agent_where_no_sandbox_starts_and_says_why() {
    let o = org(71);
    o.worker("t1", "s1");
    let secretary = o.without_run(Role::Secretary);
    let base = Stub::new();
    assert!(o.pass(&base).is_empty());
    assert!(base.list().unwrap().is_empty());
    for spawn in ["s1", &secretary] {
        assert_eq!(o.stage(spawn), "failed");
        assert!(o.reason(spawn).contains(WORDS), "{}", o.reason(spawn));
        assert_eq!(o.keys(spawn), 0, "no key is issued");
    }
    let run = o.text("SELECT status FROM runs WHERE task_id = ?1", "t1");
    assert_eq!(run, "failed");
    let told = o.text(
        "SELECT group_concat(body, char(10)) FROM messages WHERE body LIKE ?1",
        "Launch of %t1 failed%",
    );
    assert!(told.contains(WORDS), "{told}");
}

#[test]
fn each_launch_is_asked_for_and_started_where_a_sandbox_starts() {
    let o = org(0);
    o.worker("t1", "s1");
    o.worker("t2", "s2");
    let curator = o.without_run(Role::Curator);
    let base = Stub::new();
    assert_eq!(o.pass(&base).len(), 3);
    for spawn in ["s1", "s2", &curator] {
        assert_eq!(o.stage(spawn), "launched", "{}", o.reason(spawn));
    }
    assert_eq!(base.list().unwrap().len(), 3);
    assert_eq!(o.runs().len(), 3);
}

#[test]
fn a_terminal_that_already_runs_is_adopted_and_not_asked_for() {
    let o = org(71);
    o.worker("t1", "s1");
    let base = Stub::new();
    o.terminal(&base, "w-t1", "t1", "s1");
    assert_eq!(o.pass(&base).len(), 1);
    assert_eq!(o.stage("s1"), "launched");
    assert!(o.runs().is_empty());
}

#[test]
fn a_refused_relaunch_leaves_the_runs_earlier_terminal() {
    let o = org(71);
    o.worker("t1", "s0");
    o.w.conn()
        .execute("UPDATE run_launch SET stage = 'failed'", [])
        .unwrap();
    o.worker("t1", "s1");
    let base = Stub::new();
    o.terminal(&base, "w-t1", "t1", "s0");
    assert!(o.pass(&base).is_empty());
    assert_eq!(o.stage("s1"), "failed");
    let left = base.list().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].tags[TAG_SPAWN], "s0");
}

#[test]
fn up_refuses_in_the_conversation_language() {
    let refused = org(71);
    // The rows are read from the files: a missing one would be said in English or as its key.
    for lang in ["en", "ja"] {
        refused
            .w
            .conn()
            .execute(
                "INSERT INTO events (kind, actor, payload_json)
                 VALUES ('config_set', 'person',
                         json_object('project', '', 'key', 'conversation_language', 'value', ?1))",
                [lang],
            )
            .unwrap();
        let file = format!(
            "{}/roles/locale/doctor/{lang}.tsv",
            env!("CARGO_MANIFEST_DIR")
        );
        let table = fs::read_to_string(file).unwrap();
        let row = |key: &str| {
            table
                .lines()
                .find_map(|l| l.strip_prefix(&format!("{key}\t")))
                .unwrap_or_else(|| panic!("{lang}: no row {key}"))
        };
        let (kind, said) = sandbox_judged(Some(&refused.trial), &refused.state()).unwrap_err();
        assert_eq!(kind, ErrorKind::Denied);
        let fix = row("seatbelt.fix").replace("{x}", &refused.trial.line());
        for want in [row("seatbelt"), &fix, row("seatbelt_up")] {
            assert!(said.contains(want), "{lang}: {want}\n{said}");
        }
    }
    let starts = org(0);
    assert_eq!(sandbox_judged(Some(&starts.trial), &starts.state()), Ok(()));
    assert_eq!(sandbox_judged(None, &refused.state()), Ok(()));
}
