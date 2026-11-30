//! Issue 1018: the secretary keeps the organization's `conversation_language` in every reply to
//! the person, not only in the first one after a launch (Issue 770).
//!
//! The holder is a reminder hook on the secretary, `makiba hook conversation-language`, run on
//! `UserPromptSubmit` and on `PostToolUse` (every tool), so that it reaches the turns the person
//! types, the turns a makiba channel message starts and a reply that follows a run of tool calls
//! in the same turn. It reads the setting from the organization's `state.db`, which it finds by
//! the absolute `MAKIBA_STATE_DIR` the secretary's launch carries, and adds one line naming the
//! language to the secretary's context on every such turn. It adds nothing when the language is
//! null. It never refuses.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(60);
const NAME: &str = "hook conversation-language";

/// The environment is the process's: one test that sets it at a time.
static ENV: Mutex<()> = Mutex::new(());

fn read(rel: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

/// A state folder whose `state.db` exists; with `code`, the person set `conversation_language`.
fn state(root: &Path, code: Option<&str>) -> PathBuf {
    let dir = root.join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    if let Some(code) = code {
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(makiba::base::stub::Stub::new()), "fake".into());
        let args = json!({"action": "set", "key": "conversation_language", "value": code});
        let r = door.handle(Some(&person), "config", args, None, false);
        assert!(r.is_ok(), "config set conversation_language {code}: {r:?}");
    }
    dir
}

/// `makiba hook conversation-language` on `payload`, with the state folder `dir` and the locale
/// variables `locale`: its exit code and standard output.
fn hook(dir: &Path, locale: &str, payload: &Value) -> (i32, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "conversation-language"])
        .env("MAKIBA_STATE_DIR", dir)
        .env("LC_ALL", locale)
        .env("LC_MESSAGES", locale)
        .env("LANG", locale)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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

/// The payloads of turns after the first one: a tool call in a turn a channel message started,
/// a channel message itself, and a line the person typed.
fn later_turns() -> Vec<Value> {
    vec![
        json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__makiba__inbox",
               "tool_input": {}, "tool_response": "worker i9: done, commit abc, all checks pass"}),
        json!({"hook_event_name": "UserPromptSubmit",
               "prompt": "<channel source=\"makiba-channel\"><makiba from=\"i9\" kind=\"report\" id=\"7\">done</makiba></channel>"}),
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "what is next?"}),
    ]
}

#[test]
fn the_line_names_the_set_language_on_every_later_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = state(tmp.path(), Some("ja"));
    let sentence = read("roles/locale/conversation/ja.md");
    for payload in later_turns() {
        let event = payload["hook_event_name"].as_str().unwrap();
        let (code, out) = hook(&dir, "C", &payload);
        assert_eq!(code, 0, "{payload}");
        let v: Value = serde_json::from_str(out.trim())
            .unwrap_or_else(|e| panic!("not one JSON object ({e}): {out:?} for {payload}"));
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], event, "{v}");
        let line = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_else(|| panic!("no additionalContext: {v}"));
        assert!(line.contains("conversation_language"), "{line:?}");
        assert!(line.contains("ja"), "{line:?}");
        assert!(line.contains(sentence.trim()), "{line:?}");
    }
}

#[test]
fn the_line_is_absent_when_the_language_is_null() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = state(tmp.path(), None);
    for payload in later_turns() {
        assert_eq!(hook(&dir, "", &payload), (0, String::new()), "{payload}");
    }
    // No database at all, and a payload that is not JSON: nothing, and never a refusal.
    let none = tmp.path().join("none");
    assert_eq!(hook(&none, "", &later_turns()[0]), (0, String::new()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "conversation-language"])
        .env("MAKIBA_STATE_DIR", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(b"not json").unwrap();
    assert_eq!(c.wait_with_output().unwrap().status.code(), Some(0));
}

/// The commands of `role`'s settings for hook event `event`, each with its group's matcher.
fn commands(role: &str, event: &str) -> Vec<(Option<String>, String)> {
    let v: Value = serde_json::from_str(&read(&format!("roles/{role}/settings.json"))).unwrap();
    v["hooks"][event]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| {
            let matcher = g["matcher"].as_str().map(String::from);
            g["hooks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |h| h["command"].as_str().map(|c| (matcher.clone(), c.into())))
        })
        .collect()
}

#[test]
fn only_the_secretary_runs_it_on_every_prompt_and_after_every_tool() {
    let ours = |cs: &[(Option<String>, String)]| -> Vec<Option<String>> {
        cs.iter()
            .filter(|(_, c)| c.ends_with(NAME))
            .map(|(m, _)| m.clone())
            .collect()
    };
    let prompt = ours(&commands("secretary", "UserPromptSubmit"));
    assert_eq!(prompt.len(), 1, "UserPromptSubmit: {prompt:?}");
    let tool = ours(&commands("secretary", "PostToolUse"));
    assert_eq!(tool.len(), 1, "PostToolUse: {tool:?}");
    assert!(
        matches!(tool[0].as_deref(), None | Some("") | Some("*")),
        "PostToolUse must match every tool: {tool:?}"
    );
    for role in ["worker", "curator"] {
        for event in ["UserPromptSubmit", "PostToolUse"] {
            assert!(ours(&commands(role, event)).is_empty(), "{role} {event}");
        }
    }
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

#[test]
fn the_secretary_launch_names_the_absolute_state_folder_the_hook_reads() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let dir = state(&root, Some("ja"));
    let steps = root.join("steps.json");
    std::fs::write(&steps, json!(["working", "idle", "hang"]).to_string()).unwrap();
    let agent = json!([AGENT, "record", format!("steps:{}", steps.display())]).to_string();
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    // SAFETY: the lock above is held for the whole test; the other tests of this file set the
    // variables they read on their child processes only.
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
        std::env::set_var("LC_ALL", "C");
        std::env::set_var("LANG", "C");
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
        if let Some(s) = found {
            break Some(s);
        }
        if Instant::now() > until || daemon.is_finished() {
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    for t in base.list().unwrap_or_default() {
        let _ = base.end(&t.id);
    }
    let spec = spec.expect("no secretary launch");
    let named = spec.env.get("MAKIBA_STATE_DIR").unwrap_or_else(|| {
        panic!(
            "the secretary's launch names no state folder: {:?}",
            spec.env
        )
    });
    let named = Path::new(named);
    assert!(named.is_absolute(), "{named:?}");
    assert_eq!(std::fs::canonicalize(named).unwrap(), dir);
    // The hook, run with the launch's folder, finds the organization's setting.
    let (code, out) = hook(named, "C", &later_turns()[0]);
    assert_eq!(code, 0);
    assert!(out.contains("ja"), "{out:?}");
}
