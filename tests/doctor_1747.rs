//! Issue 1747: `makiba doctor` says what is wrong on this machine and how to mend it, in the
//! person's conversation language, also with no `makibad`, and changes nothing. `PATH` is one
//! folder of the test's own and the base is a stand-in core, so the host decides nothing.

mod common;

use common::stand_in;
use makiba::base::version::PINNED;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a machine where nothing is wrong has on its `PATH`, besides `claude` and `git`.
const PROGRAMS: [&str; 10] = [
    "gh",
    "curl",
    "tar",
    "bash",
    "python3",
    "ssh-keygen",
    "sha256sum",
    "bwrap",
    "socat",
    "hc",
];

struct Host {
    root: tempfile::TempDir,
    runtime: bool,
}

impl Host {
    /// A machine where nothing is wrong but that nothing was started.
    fn new() -> Host {
        let h = Host {
            root: tempfile::tempdir().unwrap(),
            runtime: true,
        };
        for d in ["bin", "home", "config", "state/makiba", "run/herdr-core"] {
            fs::create_dir_all(h.path(d)).unwrap();
        }
        fs::set_permissions(h.path("run"), fs::Permissions::from_mode(0o700)).unwrap(); // not an executable: a folder
        for p in PROGRAMS {
            h.program(p, "exit 0");
        }
        let (a, b, c) = makiba::agents::version::LOWEST;
        h.program("claude", &format!("echo '{a}.{b}.{c} (Claude Code)'"));
        h.program("git", "echo 'git version 2.38.0'");
        h
    }

    /// One where everything runs.
    fn running() -> (Host, StateWriter) {
        let h = Host::new();
        h.core(PINNED);
        let w = h.ledger("verified");
        (h, w)
    }

    fn path(&self, p: &str) -> PathBuf {
        self.root.path().join(p)
    }

    fn program(&self, name: &str, script: &str) {
        let body = format!("#!/bin/sh\n{script}\n");
        common::exe::write(&self.path("bin").join(name), body);
    }

    fn without(&self, name: &str) {
        fs::remove_file(self.path("bin").join(name)).unwrap();
    }

    /// The base's core, answering `version`.
    fn core(&self, version: &str) {
        let listener = stand_in::listen(&self.path("run/herdr-core/makiba.sock"));
        let version = version.to_string();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let s = s.unwrap();
                let mut out = s.try_clone().unwrap();
                for line in BufReader::new(s).lines() {
                    let Ok(r) = line.map(|l| serde_json::from_str::<Value>(&l).unwrap()) else {
                        break;
                    };
                    let reply = json!({"jsonrpc": "2.0", "id": r["id"],
                                       "result": {"version": version}});
                    let _ = writeln!(out, "{reply}");
                }
            }
        });
    }

    /// A ledger whose `makibad` runs, with a task `t1` and the secretary's launch at `stage`.
    fn ledger(&self, stage: &str) -> StateWriter {
        let w = StateWriter::open(&self.path("state/makiba/state.db")).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, subscribed)
                 VALUES (1, 1, strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                         strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 hour'), 1);",
            )
            .unwrap();
        if !stage.is_empty() {
            w.conn()
                .execute(
                    "INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage)
                     VALUES ('secretary', 's1', 'claude_code', 'b', '/w', ?1)",
                    [stage],
                )
                .unwrap();
        }
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "acme",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w
    }

    /// `makiba doctor` with the language of the environment `lang`: what it prints and whether it
    /// found nothing wrong.
    fn doctor_in(&self, lang: &str) -> (String, bool) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"));
        c.arg("doctor")
            .env_clear()
            .env(stand_in::ENV.0, stand_in::ENV.1)
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("LANG", lang)
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .current_dir(self.root.path());
        if self.runtime {
            c.env("XDG_RUNTIME_DIR", self.path("run"));
        }
        let out = c.output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(matches!(out.status.code(), Some(0 | 1)), "{said}{err}");
        assert!(err.is_empty(), "{said}{err}");
        (said, out.status.success())
    }

    fn doctor(&self) -> (String, bool) {
        self.doctor_in("C")
    }

    /// The problems said, each with its mending.
    fn problems(&self) -> Vec<(String, String)> {
        let (said, fine) = self.doctor();
        let lines: Vec<&str> = said.lines().collect();
        let found: Vec<(String, String)> = lines
            .windows(2)
            .filter_map(|l| {
                let what = l[0].strip_prefix("- ")?;
                Some((what.to_string(), l[1].strip_prefix("  -> ")?.to_string()))
            })
            .collect();
        assert_eq!(fine, found.is_empty(), "{said}");
        let head = match found.len() {
            0 => "No problem was found on this machine.".to_string(),
            n => format!("Problems found on this machine: {n}"),
        };
        assert_eq!(lines[0], head, "{said}");
        found
    }

    /// The only problem is `what`, mended as `fix`.
    #[track_caller]
    fn only(&self, what: &str, fix: &str) {
        assert_eq!(self.problems(), [(what.to_string(), fix.to_string())]);
    }

    /// As `only`, for a problem that an install line mends: on a Mac the Homebrew problem of the
    /// machine's own folders comes first (Issue 2573), and nowhere else.
    #[track_caller]
    fn only_with_brew(&self, what: &str, fix: &str) {
        let mut want = brew_problem();
        want.push((what.to_string(), fix.to_string()));
        assert_eq!(self.problems(), want);
    }
}

/// What `makiba doctor` says of Homebrew where `PATH` has no `brew`, as the machine's own
/// `/opt/homebrew` and `/usr/local` decide: nothing off macOS. In the order of Homebrew's
/// prefixes, the first with an executable `bin/brew` is where it is installed.
fn brew_problem() -> Vec<(String, String)> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let found = ["/opt/homebrew", "/usr/local"].into_iter().find(|p| {
        fs::metadata(format!("{p}/bin/brew"))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    });
    vec![match found {
        Some(p) => (
            format!("Homebrew is installed at {p} but is not on your PATH."),
            format!(
                "Add this line to ~/.zprofile, open a new terminal, then run makiba up: eval \"$({p}/bin/brew shellenv)\""
            ),
        ),
        None => (
            "Homebrew (the command brew) was not found, and the install lines of makiba up need it."
                .to_string(),
            "Install it as https://brew.sh says (it installs to /opt/homebrew on Apple silicon and to /usr/local on Intel), open a new terminal, then run: makiba up".to_string(),
        ),
    }]
}

/// The words in `lang`, read from the file itself, so that a missing row is no silent English.
fn words(lang: &str) -> BTreeMap<String, String> {
    let file = format!("roles/locale/doctor/{lang}.tsv");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
    let text = fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(k, t)| (k.to_string(), t.to_string()))
        .collect()
}

#[test]
fn each_word_is_there_in_both_languages() {
    let (en, ja) = (words("en"), words("ja"));
    assert!(en.keys().eq(ja.keys()));
    for (k, t) in &ja {
        assert!(*t != en[k], "{k}");
        // The same values are filled in.
        let slots = |t: &str| -> BTreeSet<String> {
            t.split('{')
                .skip(1)
                .map(|s| s.split('}').next().unwrap().to_string())
                .collect()
        };
        assert_eq!(slots(t), slots(&en[k]), "{k}");
    }
}

/// Every file and folder under `dir`, with the files' content.
fn tree(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        out.push((p.clone(), fs::read(&p).unwrap_or_default()));
        if p.is_dir() {
            tree(&p, out);
        }
    }
}

#[test]
fn with_nothing_wrong_it_says_so_and_what_runs() {
    let (h, _w) = Host::running();
    let (said, fine) = h.doctor();
    assert!(fine, "{said}");
    for line in [
        "No problem was found on this machine.",
        &format!("Base: running, version {PINNED}"),
        "makibad: running",
        "Secretary: running",
        "- Any other task: the model its request or its Issue names, else Claude Code's default",
        "Not checked: whether Claude Code is logged in. To see it, run: claude auth status",
    ] {
        assert!(said.lines().any(|l| l == line), "no {line:?}:\n{said}");
    }
}

#[test]
fn a_machine_where_nothing_is_installed_is_answered_in_the_shells_language() {
    let mut h = Host::new();
    for p in PROGRAMS.iter().chain(&["claude", "git"]) {
        h.without(p);
    }
    h.runtime = false;
    fs::remove_dir_all(h.path("state/makiba")).unwrap();
    for lang in ["en", "ja"] {
        let (said, fine) = h.doctor_in(&format!("{lang}_XX.UTF-8"));
        assert!(!fine, "{said}");
        let w = words(lang);
        for key in [
            "claude_missing",
            "claude_missing.fix",
            "gh_missing",
            "gh_missing.fix",
            "runtime",
            "base_missing",
            "base_stopped",
            "never",
            "up.fix",
            "model_other",
        ] {
            let word = &w[key];
            assert!(said.contains(word.as_str()), "{lang} {key}: {word}\n{said}");
        }
        for p in ["curl", "tar", "bash", "python3", "ssh-keygen", "sha256sum"] {
            assert!(said.contains(p), "{p}: {said}");
        }
        assert_eq!(said.contains("socat"), cfg!(target_os = "linux"), "{said}");
    }
}

#[test]
fn the_conversation_language_set_wins_over_the_shells() {
    let (h, w) = Host::running();
    w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": "", "key": "conversation_language", "value": "ja"})),
        ..Default::default()
    })
    .unwrap();
    let (said, _) = h.doctor();
    let head = &words("ja")["none"];
    assert_eq!(said.lines().next(), Some(head.as_str()), "{said}");
}

#[test]
fn each_requirement_of_the_start_page_is_said() {
    let (h, _w) = Host::running();
    h.program("claude", "echo '2.1.0 (Claude Code)'");
    h.only(
        "Claude Code's version cannot be used: 2.1.0 (Claude Code). makiba needs >=2.1.326.",
        "Run: claude update",
    );

    let (h, _w) = Host::running();
    h.program("git", "echo 'git version 2.37.9'");
    h.only_with_brew(
        "git 2.38 or newer is needed. Found: git version 2.37.9",
        "Install a newer git.",
    );

    let (h, _w) = Host::running();
    h.program("gh", "exit 1");
    h.only(
        "The GitHub CLI is not logged in, or GitHub cannot be reached.",
        "If your network works, run: gh auth login",
    );

    let (h, _w) = Host::running();
    h.without("ssh-keygen");
    h.only_with_brew("Programs not found: ssh-keygen", "Install them.");

    // `shasum` stands for `sha256sum`.
    let (h, _w) = Host::running();
    h.without("sha256sum");
    h.program("shasum", "exit 0");
    assert_eq!(h.problems(), []);

    let (h, _w) = Host::running();
    fs::set_permissions(h.path("run"), fs::Permissions::from_mode(0o755)).unwrap(); // not an executable: a folder
    let found = h.problems();
    assert_eq!(found.len(), 1, "{found:?}");
    let what = "XDG_RUNTIME_DIR is not a folder that only you can read: ";
    assert!(found[0].0.starts_with(what), "{found:?}");
}

#[test]
#[cfg(target_os = "linux")]
fn the_sandboxs_programs_are_said() {
    let (h, _w) = Host::running();
    h.without("socat");
    h.only(
        "Programs not found: socat. The secretary and the workers may not start without them.",
        "Install them, then run: makiba up",
    );

    let (h, _w) = Host::running();
    h.program("bwrap", "exit 1");
    h.only(
        "bubblewrap cannot make a sandbox here, so the secretary and the workers cannot start.",
        "Let it make namespaces. This must succeed: \
         bwrap --ro-bind / / --proc /proc --dev /dev --unshare-pid -- true",
    );
}

#[test]
fn a_base_that_is_stopped_or_of_another_version_is_said() {
    let h = Host::new();
    let _w = h.ledger("verified");
    h.only("The base is not running.", "Run: makiba up");

    for (version, fix) in [
        ("0.0.1", "Run: makiba base upgrade"),
        (
            "99.0.0",
            "This makiba is older than its base. Run: makiba upgrade",
        ),
    ] {
        let h = Host::new();
        h.core(version);
        let _w = h.ledger("verified");
        h.only(
            &format!("The base runs version {version}. This makiba needs {PINNED}."),
            fix,
        );
    }
}

/// `makibad` is dead: said, with the questions its ledger holds, and nothing on disk is changed.
#[test]
fn with_makibad_down_it_still_answers_and_changes_nothing() {
    let (h, w) = Host::running();
    w.conn()
        .execute(
            "UPDATE dispatcher SET heartbeat_at = '2026-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    blocked_report(&w);
    w.conn()
        .execute("UPDATE runs SET status = 'suspended'", [])
        .unwrap();
    drop(w);
    let (mut before, mut after) = (Vec::new(), Vec::new());
    tree(h.root.path(), &mut before);
    let (said, _) = h.doctor();
    tree(h.root.path(), &mut after);
    assert!(before == after, "a file was changed");
    assert!(
        said.contains("Secretary: not known while makibad is not running"),
        "{said}"
    );
    let found = h.problems();
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[0].0, "makibad is not running.");
    assert_eq!(found[0].1, "Run: makiba up");
    assert!(found[1].0.starts_with("The worker of task t1 has waited"));
}

#[test]
fn a_ledger_that_cannot_be_read_is_said() {
    let h = Host::new();
    h.core(PINNED);
    fs::write(
        h.path("state/makiba/state.db"),
        "not a database, of any kind",
    )
    .unwrap();
    let found = h.problems();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].0.starts_with("makiba's records cannot be read: "));
}

#[test]
fn makibad_without_its_base_is_said() {
    let (h, w) = Host::running();
    w.conn()
        .execute("UPDATE dispatcher SET subscribed = 0", [])
        .unwrap();
    let found = h.problems();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].0,
        "makibad is running but not connected to the base."
    );
}

#[test]
fn the_state_of_the_secretary_is_said() {
    let with = |stage: &str| {
        let h = Host::new();
        h.core(PINNED);
        let w = h.ledger(stage);
        (h, w)
    };
    let (h, _w) = with("");
    h.only("The secretary has not been started.", "Run: makiba up");

    let (h, _w) = with("launched");
    let (said, fine) = h.doctor();
    assert!(fine && said.contains("Secretary: starting"), "{said}");

    let (h, w) = with("failed");
    h.only(
        "The secretary is gone. makibad is starting it again.",
        "Wait a minute and run makiba doctor again.",
    );
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json, status, received_at)
             VALUES ('makibad', 'renew', '{}', 'rejected',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 second'))",
            [],
        )
        .unwrap();
    h.only(
        "The secretary is gone, and makibad has stopped starting it again.",
        "Run: makiba up",
    );

    let (h, w) = with("verified");
    anomaly(&w, json!({"rule": "secretary_still"}));
    let found = h.problems();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].0,
        "Something has waited for the secretary, and it has not moved for 10 minutes."
    );
    assert!(found[0].1.starts_with("Open its terminal: "), "{found:?}");
}

fn anomaly(w: &StateWriter, payload: Value) {
    w.append_event(&NewEvent {
        kind: "anomaly_raised",
        actor: Some("makibad"),
        payload: Some(&payload),
        ..Default::default()
    })
    .unwrap();
}

fn message(w: &StateWriter, from: &str, to: &str, kind: &str) {
    let event = w
        .append_event(&NewEvent {
            kind: "message_sent",
            actor: Some(from),
            payload: Some(&json!({})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (?1, ?2, ?3, ?4, (SELECT id FROM runs WHERE task_id = 't1'), 'b')",
            params![event, from, to, kind],
        )
        .unwrap();
}

fn blocked_report(w: &StateWriter) {
    message(w, "w-t1", "secretary", "report_blocked");
}

#[test]
fn a_question_of_a_worker_nobody_answered_is_said() {
    // An entry, and none once it is answered; a merge is no question.
    let (h, w) = Host::running();
    w.conn()
        .execute_batch(
            "INSERT INTO pending (run_id, kind, question)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'question', 'Blue or red?
more'), ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', 'Merge it?')",
        )
        .unwrap();
    h.only(
        "A question of task t1 has no answer yet: Blue or red?",
        "Read it with makiba status, then run: makiba answer 1 yes (or no)",
    );
    w.conn()
        .execute("UPDATE pending SET status = 'answered', answer = 'yes'", [])
        .unwrap();
    assert_eq!(h.problems(), []);

    // A blocked report, until a message goes to its worker.
    let (h, w) = Host::running();
    blocked_report(&w);
    let found = h.problems();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0]
            .0
            .starts_with("The worker of task t1 has waited for an answer since 20"),
        "{found:?}"
    );
    assert_eq!(found[0].1, "Ask the secretary about it.");
    message(&w, "secretary", "w-t1", "message");
    assert_eq!(h.problems(), []);

    // A prompt it has stopped at.
    let (h, w) = Host::running();
    anomaly(&w, json!({"rule": "blocked_question", "task_id": "t1"}));
    anomaly(&w, json!({"rule": "no_status", "task_id": "t1"}));
    h.only(
        "The worker of task t1 has stopped at a prompt.",
        "Ask the secretary about it.",
    );
}

#[test]
fn the_model_of_the_workers_and_where_it_comes_from_is_said() {
    let (h, w) = Host::running();
    for status in ["active", "active", "ended"] {
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approved_by, approved_at)
                 VALUES ((SELECT project_id FROM runs WHERE task_id = 't1'), '[]', 1, 5, 'h',
                         'secretary', ?1, 'person', strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [status],
            )
            .unwrap();
    }
    w.append_event(&NewEvent {
        kind: "range_proposed",
        actor: Some("secretary"),
        payload: Some(&json!({"range_id": 1, "model": "opus"})),
        ..Default::default()
    })
    .unwrap();
    for (issue, body, admitted) in [
        (7, "Model: sonnet", 1),
        (8, "no line", 1),
        (9, "Model: sonnet", 0),
    ] {
        w.conn()
            .execute(
                "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
                                               admitted)
                 VALUES (1, 1, ?1, ?1, 'x', ?2, ?3)",
                params![issue, body, admitted],
            )
            .unwrap();
    }
    let (said, _) = h.doctor();
    let from = said
        .lines()
        .position(|l| l == "The model the workers will run on:")
        .unwrap_or_else(|| panic!("{said}"));
    let models: Vec<&str> = said
        .lines()
        .skip(from + 1)
        .map_while(|l| l.strip_prefix("- "))
        .collect();
    assert_eq!(
        models,
        [
            "Range 1 (acme): opus, named by the range",
            "Issue #7 in range 1: sonnet, named by the Issue's Model: line",
            "Range 2 (acme): Claude Code's default, as the range names none",
            "Any other task: the model its request or its Issue names, else Claude Code's default",
        ]
    );
}
