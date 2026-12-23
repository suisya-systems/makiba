//! Issue 2724: what `makibad` finds at its start and at a launch, with agents alive, at the link
//! their commands start through on macOS. A link that led to another program is put right, written
//! down and said to the secretary; one that was never made is made at the start with no anomaly.
//!
//! The link and the program are handed in, so this runs on every system.

mod common;

use makiba::agents::SandboxTrial;
use makiba::agents::agent_shell::{AgentShell, NAME, leads_to};
use makiba::base::stub::Stub;
use makiba::daemon::door::issue_key;
use makiba::daemon::hooks_program::{HooksProgram, RULE};
use makiba::daemon::launch::{Launch, add_launch};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A folder with a ledger that holds one live agent, `makibad`'s own program and another one.
struct Scene {
    w: StateWriter,
    own: PathBuf,
    other: PathBuf,
    link: PathBuf,
    _tmp: tempfile::TempDir,
}

fn scene() -> Scene {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let w = StateWriter::open(&root.join("state.db")).unwrap();
    let spawn = add_launch(&w, Role::Curator, &root, "b", None, "claude_code").unwrap();
    issue_key(&w, Role::Curator, "curator", None, Some(&spawn)).unwrap();
    let (own, other) = (root.join("makiba"), root.join("other"));
    for program in [&own, &other] {
        common::exe::write(program, "#!/bin/sh\nexit 0\n");
    }
    Scene {
        w,
        own,
        other,
        link: root.join(NAME),
        _tmp: tmp,
    }
}

impl Scene {
    /// `makibad` starts, and its pass looks once: the rule's events and the notices about it.
    fn start(&self) -> (Vec<String>, Vec<String>) {
        let wait = Duration::from_secs(10);
        let own = Some(self.own.clone());
        let mut pass = HooksProgram::new(self.link.clone(), own, wait).of_agent_shell();
        pass.at_start(&self.w);
        pass.look(&self.w, Instant::now()).unwrap();
        self.written()
    }

    /// The rule's events and the notices about it.
    fn written(&self) -> (Vec<String>, Vec<String>) {
        let all = |sql: &str| -> Vec<String> {
            let mut rows = self.w.conn().prepare(sql).unwrap();
            let rows = rows.query_map([RULE], |r| r.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        (
            all(
                "SELECT kind FROM events WHERE json_extract(payload_json, '$.rule') = ?1
                 ORDER BY id",
            ),
            all("SELECT body FROM messages WHERE kind = 'notice' AND instr(body, ?1) ORDER BY id"),
        )
    }

    fn is_right(&self) {
        assert_eq!(leads_to(&self.link, &self.own), Ok(()));
    }
}

#[test]
fn a_link_that_led_to_another_program_is_put_right_and_said() {
    let s = scene();
    symlink(&s.other, &s.link).unwrap();
    let (kinds, notices) = s.start();
    s.is_right();
    assert_eq!(kinds, ["anomaly_raised", "anomaly_cleared"]);
    let [said] = &notices[..] else {
        panic!("{notices:?}");
    };
    let names = |p: &Path| said.contains(&*p.to_string_lossy());
    assert!(names(&s.link), "{said}");
    assert!(said.contains("connection to launchd"), "{said}");
}

#[test]
fn a_launch_that_puts_the_link_right_says_it_while_another_agent_is_alive() {
    let s = scene();
    symlink(&s.other, &s.link).unwrap();
    let root = s.link.parent().unwrap();
    std::fs::create_dir_all(root.join("settings")).unwrap();
    // Not the secretary: its launch writes its skills into the share folder of whoever runs this.
    let spawn = add_launch(&s.w, Role::Curator, root, "b", None, "claude_code").unwrap();
    let ready = "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1";
    s.w.conn().execute(ready, [&spawn]).unwrap();
    let file = root.join(format!("settings/curator-{spawn}.json"));
    std::fs::write(file, "{}").unwrap();
    let shell = AgentShell::of(s.link.clone(), Some(s.own.clone()), root.join("managed"));
    let launch = Launch::new(root, "127.0.0.1:1".into())
        .with_agent_shell(Some(shell))
        .with_sandbox(SandboxTrial::of(Path::new(TRUE)));
    let sql = |text: &str| s.w.conn().execute_batch(text).unwrap();
    let stage = || -> String {
        let of = "SELECT stage FROM run_launch WHERE spawn_id = ?1";
        s.w.conn().query_row(of, [&spawn], |r| r.get(0)).unwrap()
    };

    // The link is put right and that cannot be written: the launch waits, and nothing is lost.
    sql(
        "CREATE TRIGGER no_anomaly BEFORE INSERT ON events WHEN NEW.kind = 'anomaly_raised'
         BEGIN SELECT RAISE(ABORT, 'the test fails this insert'); END",
    );
    launch.pass(&s.w, &Stub::new()).unwrap();
    s.is_right();
    assert_eq!(stage(), "settings_ready");
    assert_eq!(s.written(), (vec![], vec![]));

    // makibad's own look writes it, with no launch in between.
    sql("DROP TRIGGER no_anomaly");
    launch.watch_agent_shell(&s.w).unwrap();
    let (kinds, notices) = s.written();
    assert_eq!(kinds, ["anomaly_raised", "anomaly_cleared"]);
    assert_eq!(notices.len(), 1, "{notices:?}");

    // The launch goes on, and says it no second time.
    launch.pass(&s.w, &Stub::new()).unwrap();
    assert_ne!(stage(), "settings_ready");
    assert_eq!(s.written(), (kinds, notices));
}

/// A program that succeeds whatever it is given: a sandbox starts here.
#[cfg(target_os = "macos")]
const TRUE: &str = "/usr/bin/true";
#[cfg(not(target_os = "macos"))]
const TRUE: &str = "/bin/true";

#[test]
fn a_link_that_was_never_made_is_made_with_no_anomaly() {
    let s = scene();
    let written = s.start();
    s.is_right();
    assert_eq!(written, (vec![], vec![]));
}
