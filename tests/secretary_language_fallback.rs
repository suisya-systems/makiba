//! Issue 1018, the fallback: with no `conversation_language` set, `status` gives `makibad`'s
//! environment language. The secretary's conversation-language hook gives the same one, which
//! the secretary's launch carries in `MAKIBA_CONVERSATION_LANGUAGE_FALLBACK`, and not the locale
//! of the secretary's terminal, which inherits the base's environment and can differ.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::db::writer::StateWriter;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(60);
const FALLBACK: &str = "MAKIBA_CONVERSATION_LANGUAGE_FALLBACK";

/// The environment is the process's: one test that sets it at a time.
static ENV: Mutex<()> = Mutex::new(());

/// A state folder whose `state.db` exists, with no language set.
fn state(root: &Path) -> PathBuf {
    let dir = root.join("state");
    std::fs::create_dir_all(&dir).unwrap();
    StateWriter::open(&dir.join("state.db")).unwrap();
    dir
}

/// `makiba hook conversation-language` on a later turn's tool call, with the state folder `dir`,
/// the terminal's locale `locale` and the launch's fallback `fallback`: exit code and stdout.
fn hook(dir: &Path, locale: &str, fallback: Option<&str>) -> (i32, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makiba"));
    cmd.args(["hook", "conversation-language"])
        .env("MAKIBA_STATE_DIR", dir)
        .env("LC_ALL", locale)
        .env("LC_MESSAGES", locale)
        .env("LANG", locale)
        .env_remove(FALLBACK);
    if let Some(f) = fallback {
        cmd.env(FALLBACK, f);
    }
    let mut c = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__makiba__inbox",
                         "tool_input": {}, "tool_response": "done"});
    c.stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = c.wait_with_output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn the_hook_falls_back_to_makibads_language_not_the_terminals_locale() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = state(tmp.path());
    // The terminal says Japanese, makibad named none: status is null, and so is the hook.
    assert_eq!(hook(&dir, "ja_JP.UTF-8", None), (0, String::new()));
    // makibad's language is Japanese, the terminal's English: the hook names Japanese.
    let (code, out) = hook(&dir, "C", Some("ja"));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let line = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(line.starts_with("CONVERSATION_LANGUAGE=ja: "), "{line:?}");
}

/// `Local`, keeping every launch spec.
#[derive(Clone)]
struct Rec {
    local: Local,
    specs: Arc<Mutex<Vec<LaunchSpec>>>,
}

impl Base for Rec {
    fn name(&self) -> &'static str {
        self.local.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.local.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.specs.lock().unwrap().push(spec.clone());
        self.local.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.local.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.local.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.local.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.local.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.local.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.local.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.local.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.local.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.local.worker_denies()
    }
}

/// The first secretary launch of a makibad whose locale is `locale`.
fn secretary_launch(locale: &str) -> LaunchSpec {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = state(&root);
    let steps = root.join("steps.json");
    std::fs::write(&steps, json!(["working", "idle", "hang"]).to_string()).unwrap();
    let agent = json!([AGENT, "record", format!("steps:{}", steps.display())]).to_string();
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the caller holds ENV for the whole test; the other test of this file sets the
    // variables it reads on its child processes only.
    unsafe {
        std::env::set_var("MAKIBA_FAKE_AGENT", agent);
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::set_var("MAKIBA_SECRETARY", "1");
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "60000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("config/person.key"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_CURATOR_TIMEOUT_MS", "600000");
        std::env::remove_var("MAKIBA_SECRETARY_REMOTE_CONTROL");
        std::env::set_var("LC_ALL", locale);
        std::env::set_var("LANG", locale);
        std::env::remove_var("LC_MESSAGES");
    }
    let base = Rec {
        local: Local::new(),
        specs: Arc::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, base, flag) = (dir.clone(), base.clone(), Arc::clone(&stop));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag))
    };
    let until = Instant::now() + WAIT;
    let spec = loop {
        let found = base
            .specs
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.name == "secretary")
            .cloned();
        if found.is_some() || Instant::now() > until || daemon.is_finished() {
            break found;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    for t in base.list().unwrap_or_default() {
        let _ = base.end(&t.id);
    }
    spec.expect("no secretary launch")
}

#[test]
fn the_secretary_launch_carries_makibads_language_or_unsets_it() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let ja = secretary_launch("ja_JP.UTF-8");
    assert_eq!(
        ja.env.get(FALLBACK).map(String::as_str),
        Some("ja"),
        "{:?}",
        ja.env
    );
    let none = secretary_launch("");
    assert_eq!(none.env.get(FALLBACK), None, "{:?}", none.env);
    assert!(none.unset.iter().any(|v| v == FALLBACK), "{:?}", none.unset);
}
