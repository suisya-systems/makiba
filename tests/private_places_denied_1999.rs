//! Issue 1999: every agent is denied `/mnt` (on WSL, the Windows drives, a Windows home among
//! them) and the home's `.ssh`, `.aws` and `.docker`, read and write, in the sandbox's lists and by
//! `Read` / `Edit` deny rules for the tools that run outside it.
//!
//! makibad adds them in the launch step, for every role, whenever the launch was prepared: also a
//! launch an older makibad left at `settings_ready`. The secretary keeps the person's own settings,
//! so a person's grant above those places leaves the denies in place, and a `allowRead` of the
//! person's that names one of them or a path inside one (which Claude Code reads as re-allowing
//! it inside a `denyRead`) stops the secretary's launch.
//!
//! The daemon runs in this process on a stand-in base that keeps every launch spec, with the `fake`
//! agent, as in `tests/secretary_person_grants.rs`. This pins the written settings; what Claude
//! Code does with them is its own.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{
    Base, BaseDenies, BaseError, BaseInfo, EventStream, LaunchSpec, Terminal, TerminalRef,
};
use makiba::daemon::launch::add_launch;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where this system mounts other disks, a path inside it, and its two deny rules (macOS: Issue
/// 2617). Spelled here, not taken from the code.
const MOUNT: [&str; 4] = if cfg!(target_os = "macos") {
    [
        "/Volumes",
        "/Volumes/c/Users/x",
        "Read(//Volumes/**)",
        "Edit(//Volumes/**)",
    ]
} else {
    ["/mnt", "/mnt/c/Users/x", "Read(//mnt/**)", "Edit(//mnt/**)"]
};

/// The places every agent is denied, as its settings name them.
const PLACES: [&str; 4] = [MOUNT[0], "~/.ssh", "~/.aws", "~/.docker"];

/// The deny rules for those places.
const RULES: [&str; 8] = [
    MOUNT[2],
    MOUNT[3],
    "Read(~/.ssh/**)",
    "Edit(~/.ssh/**)",
    "Read(~/.aws/**)",
    "Edit(~/.aws/**)",
    "Read(~/.docker/**)",
    "Edit(~/.docker/**)",
];

/// The stand-in, keeping every launch spec.
#[derive(Default)]
struct Recording {
    stub: Stub,
    launched: Mutex<Vec<LaunchSpec>>,
}

#[derive(Clone)]
struct Shared(Arc<Recording>);

impl Base for Shared {
    fn name(&self) -> &'static str {
        self.0.stub.name()
    }
    fn hello(&self) -> Result<BaseInfo, BaseError> {
        self.0.stub.hello()
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<TerminalRef, BaseError> {
        self.0.launched.lock().unwrap().push(spec.clone());
        self.0.stub.launch(spec)
    }
    fn list(&self) -> Result<Vec<Terminal>, BaseError> {
        self.0.stub.list()
    }
    fn get(&self, t: &TerminalRef) -> Result<Terminal, BaseError> {
        self.0.stub.get(t)
    }
    fn read(&self, t: &TerminalRef, lines: usize) -> Result<Vec<String>, BaseError> {
        self.0.stub.read(t, lines)
    }
    fn keys(&self, t: &TerminalRef, keys: &[&str]) -> Result<(), BaseError> {
        self.0.stub.keys(t, keys)
    }
    fn send(&self, t: &TerminalRef, text: &str, only_if_idle: bool) -> Result<(), BaseError> {
        self.0.stub.send(t, text, only_if_idle)
    }
    fn end(&self, t: &TerminalRef) -> Result<(), BaseError> {
        self.0.stub.end(t)
    }
    fn events(&self) -> Result<EventStream, BaseError> {
        self.0.stub.events()
    }
    fn start(&self) -> Result<(), BaseError> {
        self.0.stub.start()
    }
    fn worker_denies(&self) -> BaseDenies {
        self.0.stub.worker_denies()
    }
}

/// A hang watchdog, never the condition waited for.
const WAIT: Duration = Duration::from_secs(30);

/// A scratch root with the folders of one organization.
fn scratch() -> PathBuf {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    for f in [
        "state/settings",
        "tmp",
        "secretary",
        "curator",
        "claude",
        "home/.claude",
        "knowledge",
    ] {
        std::fs::create_dir_all(root.join(f)).unwrap();
    }
    root
}

/// What one pass of launches gave: the worker's and the curator's settings, and the secretary's
/// launch, or the reason its launch failed.
struct Launched {
    worker: Value,
    curator: Value,
    secretary: Result<Value, String>,
}

/// `makibad`, with `<root>/claude` as its `CLAUDE_CONFIG_DIR` holding `person` as the person's
/// settings, and `<root>/home` as its `HOME`, launches a worker, the curator and a secretary.
/// With `prepared`, the curator's launch already stands at `settings_ready` with that settings
/// text, as an older `makibad` that stopped there left it.
fn launch(root: &Path, person: &Value, prepared: Option<&Value>) -> Launched {
    let state = root.join("state");
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    std::fs::write(root.join("claude/settings.json"), person.to_string()).unwrap();
    // SAFETY: the only test of this binary, and no daemon of it runs while the environment changes.
    unsafe {
        std::env::set_var("MAKIBA_DOOR", "none");
        std::env::set_var(
            "MAKIBA_FAKE_AGENT",
            json!(["true", root.join("record")]).to_string(),
        );
        std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
        std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("TMPDIR", root.join("tmp"));
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
    }
    let (curator, secretary) = {
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("p", None, None).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("queued"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'spawn-t1', 'document',
                         'fake', 'the brief', ?1)",
                [root.join("docs/t1").to_string_lossy()],
            )
            .unwrap();
        let curator =
            add_launch(&w, Role::Curator, &root.join("curator"), "b", None, "fake").unwrap();
        if let Some(p) = prepared {
            let file = state.join(format!("settings/curator-{curator}.json"));
            std::fs::write(file, p.to_string()).unwrap();
            w.conn()
                .execute(
                    "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = ?1",
                    [&curator],
                )
                .unwrap();
        }
        let secretary = add_launch(
            &w,
            Role::Secretary,
            &root.join("secretary"),
            "b",
            None,
            "fake",
        )
        .unwrap();
        (curator, secretary)
    };
    let base = Shared(Arc::new(Recording::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, base, stop) = (state.clone(), base.clone(), Arc::clone(&stop));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), stop))
    };
    let until = Instant::now() + WAIT;
    let launched = |spawn: &str| {
        let all = base.0.launched.lock().unwrap();
        all.iter()
            .any(|s| s.tags.get("makiba.spawn").map(String::as_str) == Some(spawn))
    };
    let failed = |spawn: &str| -> Option<String> {
        let c = rusqlite::Connection::open_with_flags(
            state.join("state.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()?;
        c.query_row(
            "SELECT failed_reason FROM run_launch WHERE spawn_id = ?1 AND stage = 'failed'",
            [spawn],
            |r| r.get::<_, Option<String>>(0),
        )
        .ok()
        .flatten()
    };
    let secretary_end = loop {
        let others = launched("spawn-t1") && launched(&curator);
        if others && launched(&secretary) {
            break Some(Ok(()));
        }
        if others && let Some(why) = failed(&secretary) {
            break Some(Err(why));
        }
        if Instant::now() > until {
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    let secretary_end =
        secretary_end.expect("the worker, the curator and the secretary did not end");
    let read = |name: String| -> Value {
        let text = std::fs::read_to_string(state.join("settings").join(&name))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        serde_json::from_str(&text).unwrap()
    };
    Launched {
        worker: read("t1.json".to_string()),
        curator: read(format!("curator-{curator}.json")),
        secretary: secretary_end.map(|()| read(format!("secretary-{secretary}.json"))),
    }
}

fn strings(v: &Value, pointer: &str) -> Vec<String> {
    v.pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

/// The settings `v` of `who` deny every place, in both sandbox lists and by every rule.
fn assert_denied(who: &str, v: &Value) {
    for list in ["denyRead", "denyWrite"] {
        let named = strings(v, &format!("/sandbox/filesystem/{list}"));
        for p in PLACES {
            assert!(named.iter().any(|n| n == p), "{who}: {list} lacks {p}: {v}");
        }
    }
    let deny = strings(v, "/permissions/deny");
    for r in RULES {
        assert!(deny.iter().any(|d| d == r), "{who}: no {r}: {v}");
    }
}

/// 1. A worker, the curator and the secretary are each launched with the denies.
fn every_launched_agents_settings_deny_mnt_and_the_homes_ssh_aws_docker() {
    let root = scratch();
    let got = launch(&root, &json!({}), None);
    assert_denied("worker", &got.worker);
    assert_denied("curator", &got.curator);
    let secretary = got.secretary.expect("the secretary was not launched");
    assert_denied("secretary", &secretary);
}

/// 2. A launch prepared before this change, left at `settings_ready`, gets them at launch.
fn a_launch_prepared_before_the_change_gets_them_at_launch() {
    let root = scratch();
    let role = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("roles/curator/settings.json"),
    )
    .unwrap();
    let mut old: Value = serde_json::from_str(&role).unwrap();
    old["sandbox"]["filesystem"]["allowWrite"] = json!([root.join("curator")]);
    for p in PLACES {
        assert!(
            !old.to_string().contains(&format!("\"{p}\"")),
            "the old settings already name {p}"
        );
    }
    let got = launch(&root, &json!({}), Some(&old));
    assert_denied("curator prepared before", &got.curator);
}

/// 3. The person's settings grant folders above the places in every way they can: the secretary
///    launches, and its settings keep every deny.
fn the_secretarys_settings_keep_them_under_a_persons_grant_above_them() {
    let root = scratch();
    let person = json!({
        "sandbox": {"filesystem": {
            "allowWrite": ["/", "~", MOUNT[0]],
            "allowRead": ["/", "~"],
        }},
        "permissions": {
            "additionalDirectories": ["/", MOUNT[0]],
            "allow": ["Read(//**)", MOUNT[2], "Edit(~/**)"],
        },
    });
    let got = launch(&root, &person, None);
    let secretary = got
        .secretary
        .unwrap_or_else(|why| panic!("the secretary's launch failed: {why}"));
    assert_denied("secretary under the person's grants", &secretary);
}

/// 4. A read grant of the person's that names a place or a path inside one stops the secretary's
///    launch, naming the entry; one beside them does not.
fn a_persons_read_grant_inside_a_private_place_stops_the_secretarys_launch() {
    for entry in [MOUNT[0], MOUNT[1], "~/.aws/sub"] {
        let root = scratch();
        let person = json!({"sandbox": {"filesystem": {"allowRead": [entry]}}});
        let got = launch(&root, &person, None);
        match got.secretary {
            Ok(v) => panic!("{entry}: the secretary was launched: {v}"),
            Err(why) => {
                assert!(why.contains(entry), "{entry}: {why}");
                assert!(why.contains("Issue 1999"), "{entry}: {why}");
            }
        }
        assert_denied(&format!("worker beside {entry}"), &got.worker);
    }
    let root = scratch();
    let person = json!({"sandbox": {"filesystem": {"allowRead": ["~/projects"]}}});
    let got = launch(&root, &person, None);
    let secretary = got
        .secretary
        .unwrap_or_else(|why| panic!("~/projects: the secretary's launch failed: {why}"));
    assert_denied("secretary beside ~/projects", &secretary);
}

// One test: each part changes this process's environment.
#[test]
fn every_agent_is_denied_mnt_and_the_homes_ssh_aws_docker() {
    every_launched_agents_settings_deny_mnt_and_the_homes_ssh_aws_docker();
    a_launch_prepared_before_the_change_gets_them_at_launch();
    the_secretarys_settings_keep_them_under_a_persons_grant_above_them();
    a_persons_read_grant_inside_a_private_place_stops_the_secretarys_launch();
}
