//! Issue 1634: which version of the rules a task ran under. A launch records in its
//! `worker_spawned`, as `rules`, one SHA-256 over the rules as placed: the three roles'
//! `rules.md` in the share folder, every file under the placed skills folder (one that stays
//! placed included) and the three roles' `settings.json`; each file as `path NUL length NUL
//! bytes`, in byte order of its path. A terminal adopted later keeps the version it was started
//! with. `makiba holder-cost` counts the blocked reports, the review rounds and the fixes of a
//! span per version, each by the launch of its task in force at the event.
//!
//! No `makibad` runs here: the launch step is driven on the stand-in base, and the ledger of the
//! report is written with `StateWriter`.

use makiba::agents::{Role, rules_for};
use makiba::base::stub::Stub;
use makiba::daemon::launch::Launch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const ROLES: [&str; 3] = ["curator", "secretary", "worker"];

/// Every file below `dir`, as (`prefix`/path below it, bytes).
fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = format!("{prefix}/{}", entry.file_name().to_str().unwrap());
        if entry.path().is_dir() {
            walk(&entry.path(), &name, out);
        } else {
            out.insert(name, std::fs::read(entry.path()).unwrap());
        }
    }
}

/// The repository's own files of the version.
fn repository_files() -> BTreeMap<String, Vec<u8>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    for role in ROLES {
        for name in ["rules.md", "settings.json"] {
            let path = format!("roles/{role}/{name}");
            files.insert(path.clone(), std::fs::read(root.join(path)).unwrap());
        }
    }
    walk(&root.join("skills"), "skills", &mut files);
    // On macOS a worker is given one more line than the repository's file holds (Issue 2652), and
    // the version is of what is given.
    if cfg!(target_os = "macos") {
        let given = rules_for(Role::Worker, true).unwrap().into_owned();
        files.insert("roles/worker/rules.md".into(), given.into_bytes());
    }
    files
}

fn version(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut h = Sha256::new();
    for (path, bytes) in files {
        h.update(path.as_bytes());
        h.update([0]);
        h.update(bytes.len().to_string().as_bytes());
        h.update([0]);
        h.update(bytes);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn place(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn run(w: &StateWriter, task: &str) {
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
}

/// The launch of `task` waits at `settings_ready` (again).
fn queue(w: &StateWriter, root: &Path, task: &str) {
    run(w, task);
    let work = root.join(task);
    std::fs::create_dir_all(&work).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'spawn-' || ?1, 'document',
                     'fake', 'Do it.', ?2, 'settings_ready')",
            rusqlite::params![task, work.to_string_lossy()],
        )
        .unwrap();
}

/// As after a `makibad` that died before its record: the terminal is there, the row waits.
fn unrecord(w: &StateWriter, task: &str) {
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'settings_ready' WHERE spawn_id = 'spawn-' || ?1",
            [task],
        )
        .unwrap();
}

/// The payload of the newest `worker_spawned` of `task`.
fn spawned(w: &StateWriter, task: &str) -> Value {
    let p: String = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'worker_spawned'
               AND json_extract(payload_json, '$.task_id') = ?1 ORDER BY id DESC LIMIT 1",
            [task],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&p).unwrap()
}

fn launches_record_the_version_of_the_rules_as_placed(root: &Path, share: &Path) {
    let state = root.join("state");
    std::fs::create_dir_all(state.join("settings")).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, Some("https://github.com/acme/widget"))
        .unwrap();
    let base = Stub::new();
    // A new `Launch` is a new `makibad` process.
    let pass = || {
        Launch::new(&state, "127.0.0.1:1".into())
            .pass(&w, &base)
            .unwrap()
    };

    // Nothing placed yet: what the binary would place, which is the repository's files.
    let mut files = repository_files();
    queue(&w, root, "a");
    assert_eq!(pass(), ["w-a"]);
    let first = version(&files);
    assert_eq!(spawned(&w, "a")["rules"], json!(first));

    // A rules file as placed, and a skill that stays placed after it was removed.
    place(&share.join("roles/worker/rules.md"), b"other rules\n");
    files.insert("roles/worker/rules.md".into(), b"other rules\n".to_vec());
    let removed = "skills/removed/SKILL.md";
    place(&share.join("plugins/makiba").join(removed), b"gone\n");
    files.insert(removed.into(), b"gone\n".to_vec());
    queue(&w, root, "b");
    assert_eq!(pass(), ["w-b"]);
    let second = version(&files);
    assert_ne!(first, second);
    assert_eq!(spawned(&w, "b")["rules"], json!(second));

    // An adopted terminal keeps the version it was started with.
    unrecord(&w, "a");
    assert_eq!(pass(), ["w-a"]);
    assert_eq!(spawned(&w, "a")["rules"], json!(first));

    // One whose start recorded none (an older binary's) has none.
    std::fs::remove_file(state.join("settings/b.rules")).unwrap();
    unrecord(&w, "b");
    assert_eq!(pass(), ["w-b"]);
    assert_eq!(spawned(&w, "b").get("rules"), None);
}

fn event(w: &StateWriter, task: &str, kind: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

fn launched(w: &StateWriter, task: &str, rules: Option<&str>) -> i64 {
    let mut p = json!({"task_id": task, "spawn_id": "s", "prompt": "brief"});
    if let Some(r) = rules {
        p["rules"] = json!(r);
    }
    event(w, task, "worker_spawned", p)
}

fn pushed(w: &StateWriter, task: &str, head: &str, base_merge: bool) {
    let mut p = json!({"repo": "acme/widget", "pr": 1, "head_oid": head});
    if base_merge {
        p["base_merge"] = json!(true);
    }
    event(w, task, "fix_pushed", p);
}

fn report(w: &StateWriter, task: &str, state: &str) {
    event(
        w,
        task,
        "worker_reported",
        json!({"task": task, "state": state}),
    );
}

fn round(w: &StateWriter, task: &str) {
    event(
        w,
        task,
        "codex_round_started",
        json!({"task": task, "mode": "diff"}),
    );
}

fn holder_cost(state: &Path, from: i64, extra: &[&str]) -> String {
    let out = Command::new(MAKIBA)
        .args([
            "holder-cost",
            "--from",
            &from.to_string(),
            "--to",
            "1000000",
        ])
        .args(extra)
        .env("MAKIBA_STATE_DIR", state)
        .env("MAKIBA_PERSON_KEY", state.join("person.key"))
        .env("MAKIBA_GATE_KEY", state.join("gate.key"))
        .env("MAKIBA_APPROVAL_KEY", state.join("approval.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_BASE", "stub")
        .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn holder_cost_counts_per_version(root: &Path) {
    let state = root.join("report");
    std::fs::create_dir_all(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, Some("https://github.com/acme/widget"))
        .unwrap();
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    run(&w, "t1");
    run(&w, "t2");
    // Before the span: t1's launch, a fix head and a base merge.
    launched(&w, "t1", Some(&a));
    pushed(&w, "t1", "old", false);
    pushed(&w, "t1", "merge", true);
    // The span: under version a.
    let from = event(&w, "t1", "run_taken", json!({"task_id": "t1"}));
    report(&w, "t1", "blocked");
    report(&w, "t1", "done");
    round(&w, "t1");
    pushed(&w, "t1", "fix", false);
    pushed(&w, "t1", "fix", false);
    // Relaunched under version b: heads seen before are no new fix, nor is a marked merge.
    launched(&w, "t1", Some(&b));
    round(&w, "t1");
    pushed(&w, "t1", "old", false);
    pushed(&w, "t1", "fix", false);
    pushed(&w, "t1", "merge", false);
    pushed(&w, "t1", "merge2", true);
    // A launch recorded before this change.
    launched(&w, "t2", None);
    round(&w, "t2");

    let r: Value = serde_json::from_str(&holder_cost(&state, from, &["--json"])).unwrap();
    assert_eq!(
        r["by_rules"],
        json!([
            {"rules": a, "tasks": ["t1"], "questions": 1, "review_rounds": 1, "fixes": 1},
            {"rules": b, "tasks": ["t1"], "questions": 0, "review_rounds": 1, "fixes": 0},
            {"rules": null, "tasks": ["t2"], "questions": 0, "review_rounds": 1, "fixes": 0},
        ]),
        "{r}"
    );
    let text = holder_cost(&state, from, &[]);
    for line in [
        "by rules version:\n".to_string(),
        "  aaaaaaaaaaaa (1 tasks): blocked reports 1, review rounds 1, fixes 1\n".to_string(),
        "  bbbbbbbbbbbb (1 tasks): blocked reports 0, review rounds 1, fixes 0\n".to_string(),
        "  not recorded (1 tasks): blocked reports 0, review rounds 1, fixes 0\n".to_string(),
    ] {
        assert!(text.contains(&line), "no {line:?} in {text}");
    }
}

#[test]
fn a_task_records_its_version_of_the_rules_and_holder_cost_counts_by_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root: PathBuf = std::fs::canonicalize(tmp.path()).unwrap();
    let share = root.join("share");
    // SAFETY: the only test of this binary, and no thread of it has started yet.
    unsafe {
        std::env::set_var("MAKIBA_SHARE_DIR", &share);
        // The stand-in base starts no program.
        std::env::set_var("MAKIBA_FAKE_AGENT", r#"["/nonexistent", "record"]"#);
    }
    launches_record_the_version_of_the_rules_as_placed(&root, &share);
    holder_cost_counts_per_version(&root);
}
