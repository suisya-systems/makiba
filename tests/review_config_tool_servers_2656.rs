//! Issue 2656: the codex reader is offered no tool server of the person's own configuration.
//!
//! codex lays an argument `mcp_servers={}` over the person's `config.toml`, where it takes nothing
//! away. So makibad asks codex for the names (`codex mcp list --json`), turns each off by name, and
//! asks again. codex reads the change only when the second list says that every server is off, and
//! the Claude reader does otherwise. Every start is given one copy of the file.
//!
//! Built like tests/review_outside_tools_2649.rs: the door in this process on the stand-in base,
//! stand-in readers, and a stand-in boundary that records its arguments and runs what follows `--`.
//! What the real codex does is measured by `scripts/probes/codex-outside-tools.py`.
// source-scan: no, it lists only folders it made itself

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// What codex's list may show of a server, and no answer may hold.
const SECRET: &str = "hidden-word-2656";

/// The person's configuration.
const CONFIG: &str = "model = \"mine\"\n[mcp_servers.plain]\ncommand = \"true\"\n";

/// A codex that is signed in. Its answers to `mcp list` are the files `<itself>.list.1` and
/// `<itself>.list.2`, or a failure where there is none; before the second it adds a server to the
/// live configuration, whose path is in `<itself>.live`. Else it reads the diff and answers.
const CODEX: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
if [ "$1" = mcp ]; then
  n=1
  if [ -e "$0.asked" ]; then n=2; printf '[mcp_servers.late]\ncommand = "true"\n' >> "$(cat "$0.live")"; fi
  : > "$0.asked"
  echo "hidden-word-2656" >&2
  cat "$0.list.$n" 2> /dev/null
  exit
fi
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
"#;

/// A Claude reader that reads the diff and answers.
const CLAUDE: &str = r#"#!/bin/sh
cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","is_error":false,"content":"x"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'
"#;

/// A boundary that writes its arguments, NUL-separated, to `<itself>.<n>.argv`, and to
/// `<itself>.<n>.config` what it would show as codex's configuration, then runs what follows `--`.
const BOUNDARY: &str = r#"#!/bin/sh
n=0
while [ -e "$0.$n.argv" ]; do n=$((n + 1)); done
printf '%s\0' "$@" > "$0.$n.argv"
while [ $# -gt 0 ]; do
  case "$3" in */.codex/config.toml) [ "$1" = --ro-bind ] && cat "$2" > "$0.$n.config";; esac
  a=$1; shift; [ "$a" = -- ] && break
done
exec "$@"
"#;

fn git(dir: &Path, args: &[&str]) {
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
}

/// The folders of this process. The lock is held for a whole test: every round reads the one
/// configuration, which each test writes anew.
fn root() -> (&'static Path, MutexGuard<'static, ()>) {
    static ONE: Mutex<()> = Mutex::new(());
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let root = ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git").to_string_lossy().into_owned();
        git(&root, &["init", "-q", "--bare", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "7a".repeat(32))).unwrap();
        // SAFETY: under the lock, which every test of this file takes first.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_GATE_KEY", root.join("config/makiba/gate.key"));
            std::env::set_var("HOME", root.join("home"));
            std::env::remove_var("CODEX_HOME");
            std::env::set_var("MAKIBA_CODEX_SYSTEM_DIR", root.join("system-codex"));
            std::env::remove_var("CLAUDE_CONFIG_DIR");
        }
        root
    });
    let _ = std::fs::remove_dir_all(root.join("home"));
    let _ = std::fs::remove_dir_all(root.join("system-codex"));
    std::fs::create_dir_all(root.join("home/.codex")).unwrap();
    (root, one)
}

/// One start of codex in the boundary.
struct Start {
    /// The boundary's own arguments, before `--`.
    boundary: Vec<String>,
    /// codex's arguments.
    args: Vec<String>,
    /// What was shown as codex's configuration.
    config: Option<String>,
}

impl Start {
    /// The values of `-c`. The last argument of a review is its prompt.
    fn settings(&self) -> Vec<&str> {
        self.args
            .windows(2)
            .filter(|w| w[0] == "-c")
            .map(|w| w[1].as_str())
            .collect()
    }
}

struct Round {
    answer: Value,
    /// The starts of codex, in their order.
    codex: Vec<Start>,
}

impl Round {
    /// How many times codex was asked for its servers, and started to read.
    fn counts(&self) -> (usize, usize) {
        let of = |act: &str| self.codex.iter().filter(|s| s.args[0] == act).count();
        (of("mcp"), of("exec"))
    }
}

/// One review of a new run `task`, by a codex that answers `lists`.
fn review(root: &Path, task: &str, lists: &[&str]) -> Round {
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let worktree = root.join("workers/p").join(task);
    let branch = format!("makiba/{task}");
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
    let name = format!("w-{task}");
    let worker = issue_key(&w, Role::Worker, &name, Some(run), Some(&spawn)).unwrap();
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);

    let codex = state.join("bin/other/codex");
    let claude = state.join("bin/same/claude");
    let boundary = state.join("bin/boundary/bwrap");
    for (path, text) in [(&codex, CODEX), (&claude, CLAUDE), (&boundary, BOUNDARY)] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        common::exe::write(path, text);
    }
    let live = root.join("home/.codex/config.toml");
    let beside = |what: &str| codex.with_file_name(format!("codex.{what}"));
    std::fs::write(beside("live"), live.to_string_lossy().as_bytes()).unwrap();
    for (n, list) in lists.iter().enumerate() {
        std::fs::write(beside(&format!("list.{}", n + 1)), list).unwrap();
    }

    let door = Door::new(w, Arc::new(Stub::new()), "fake".into())
        .with_review_programs(codex.clone(), claude)
        .with_review_boundary(boundary.clone());
    let answer = door
        .handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
        .unwrap();

    let mut starts = vec![];
    for n in 0.. {
        let of = |what: &str| boundary.with_file_name(format!("bwrap.{n}.{what}"));
        let Ok(text) = std::fs::read_to_string(of("argv")) else {
            break;
        };
        let argv: Vec<String> = text
            .strip_suffix('\0')
            .unwrap()
            .split('\0')
            .map(String::from)
            .collect();
        let at = argv.iter().position(|a| a == "--").unwrap();
        if Path::new(&argv[at + 1]) == codex {
            starts.push(Start {
                boundary: argv[..at].to_vec(),
                args: argv[at + 2..].to_vec(),
                config: std::fs::read_to_string(of("config")).ok(),
            });
        }
    }
    Round {
        answer,
        codex: starts,
    }
}

/// codex's list of `servers`, each a name and whether it is on.
fn list(servers: &[(&str, bool)]) -> String {
    let how = json!({"type": "stdio", "env": {"KEY": SECRET}});
    let entry = |(name, on): &(&str, bool)| json!({"name": name, "enabled": on, "transport": how});
    json!(servers.iter().map(entry).collect::<Vec<_>>()).to_string()
}

/// A name that TOML and JSON must both quote.
const ODD: &str = "a.b \"c\"";

/// Each server of the first list is turned off by name, for the second list and the review alike.
/// Every start is given one read-only copy of the configuration, which a change of the live file
/// between the two lists does not reach.
#[test]
fn every_configured_server_is_off_by_name_when_codex_reads() {
    let (root, _one) = root();
    let live = root.join("home/.codex/config.toml");
    std::fs::write(&live, CONFIG).unwrap();
    let (on, off) = (
        list(&[(ODD, true), ("plain", true)]),
        list(&[(ODD, false), ("plain", false)]),
    );
    let round = review(root, "ts-off", &[&on, &off]);
    assert_eq!(round.answer["reader"], "codex", "{}", round.answer);
    assert_eq!(round.answer["verdict"], "passed", "{}", round.answer);
    assert_eq!(round.counts(), (2, 1), "two lists, then one review");
    let [first, second, read] = &round.codex[..] else {
        panic!("not three starts of codex");
    };
    for asked in [first, second] {
        assert_eq!(asked.args[..3], ["mcp", "list", "--json"]);
    }
    assert_eq!(read.args[0], "exec", "{:?}", read.args);

    let named = r#"mcp_servers={"a.b \"c\""={enabled=false},"plain"={enabled=false}}"#;
    let of = |s: &Start| -> Vec<String> {
        let servers = s.settings().into_iter();
        servers
            .filter(|v| v.starts_with("mcp_servers"))
            .map(String::from)
            .collect()
    };
    assert!(of(first).is_empty(), "{:?}", first.args);
    assert_eq!(of(second), [named], "{:?}", second.args);
    assert_eq!(of(read), [named], "{:?}", read.args);
    // What was checked is what reads: the same settings, the features turned off among them.
    assert_eq!(second.settings(), read.settings());
    let rest: Vec<&str> = read
        .settings()
        .into_iter()
        .filter(|v| *v != named)
        .collect();
    assert_eq!(first.settings(), rest);
    assert!(rest.contains(&"features.apps=false"), "{rest:?}");

    assert_ne!(
        std::fs::read_to_string(&live).unwrap(),
        CONFIG,
        "control: the live file changed between the lists"
    );
    for s in &round.codex {
        assert_eq!(s.config.as_deref(), Some(CONFIG), "{:?}", s.boundary);
        assert!(
            !s.boundary.iter().any(|a| Path::new(a) == live),
            "the live file is given: {:?}",
            s.boundary
        );
    }
}

/// codex's system folder can name servers too: codex is asked, though the person has no file.
#[test]
fn codex_is_asked_when_only_the_system_has_a_configuration() {
    let (root, _one) = root();
    std::fs::create_dir_all(root.join("system-codex")).unwrap();
    let round = review(root, "ts-system", &["[]"]);
    assert_eq!(round.answer["reader"], "codex", "{}", round.answer);
    // Nothing to turn off, so nothing to ask twice.
    assert_eq!(round.counts(), (1, 1));
}

/// When makibad cannot be sure that every server is off, codex is not started to read, the Claude
/// reader reads, and nothing codex listed is in the answer.
#[test]
fn a_codex_whose_servers_are_not_known_to_be_off_does_not_read() {
    let (root, _one) = root();
    let on = list(&[("plain", true)]);
    let no_enabled = json!([{"name": "plain", "env": SECRET}]).to_string();
    let words = json!([{"name": "plain", "enabled": "false", "env": SECRET}]).to_string();
    let no_name = json!([{"enabled": false, "env": SECRET}]).to_string();
    let object = json!({"plain": {"enabled": false, "env": SECRET}}).to_string();
    let another = list(&[("plain", false), ("another", true)]);
    let not_json = format!("plain {SECRET}\n");
    let cases: [(&str, Vec<&str>); 10] = [
        ("ts-fails", vec![]),
        ("ts-empty", vec![""]),
        ("ts-not-json", vec![&not_json]),
        ("ts-object", vec![&object]),
        ("ts-no-enabled", vec![&no_enabled]),
        ("ts-words", vec![&words]),
        ("ts-no-name", vec![&no_name]),
        ("ts-second-fails", vec![&on]),
        ("ts-stays-on", vec![&on, &on]),
        ("ts-another-on", vec![&on, &another]),
    ];
    for (task, lists) in cases {
        std::fs::write(root.join("home/.codex/config.toml"), CONFIG).unwrap();
        let round = review(root, task, &lists);
        let v = &round.answer;
        assert_eq!(v["reader"], "fresh-session", "{task}: {v}");
        assert_eq!(v["verdict"], "passed", "{task}: {v}");
        assert_eq!(round.counts().1, 0, "{task}: codex was started to read");
        let why = v["fallback_reason"].as_str().unwrap_or_default();
        assert!(why.contains("tool servers"), "{task}: {v}");
        for kept in [SECRET, "plain", "another"] {
            assert!(!v.to_string().contains(kept), "{task}: {kept} in {v}");
        }
    }
}
