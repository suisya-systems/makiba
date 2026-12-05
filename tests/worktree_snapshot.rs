//! Issue 1100: makibad keeps a snapshot of each open code run's worktree, in a store outside the
//! worker's write surface, so that a worker's own uncommitted work lost by a command the
//! text-reading hooks do not read (`bash -c 'git checkout -- .'`, a recursive delete inside
//! `bash -c`) can be given back (lines L-K3 and L-K6 of docs/design/lines.md, the holder that does
//! not read the command; docs/design/text-hook-refusals.md section 5.3).
//!
//! The snapshot of one run is `makiba::daemon::snapshot::take`, a round over the ledger is
//! `round`, and makibad runs rounds on a thread of its own every `MAKIBA_SNAPSHOT_INTERVAL_MS`. A
//! snapshot is given back by a read that writes nothing in the store: `read-tree` into an index
//! of the reader's own, then `checkout-index`.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::base::{Base, BaseDenies, LaunchSpec};
use makiba::daemon::prepare::{Places, Prepare};
use makiba::daemon::snapshot;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below is for a mark, never for a time.
const WAIT: Duration = Duration::from_secs(60);

/// The interval makibad is started with in this process.
const INTERVAL_MS: &str = "200";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// git on a store, with no configuration of the person's and no identity: the read a worker, the
/// secretary or the person makes.
fn store_git(store: &Path) -> Command {
    let mut c = Command::new("git");
    c.env("GIT_DIR", store)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null());
    c
}

fn run(mut c: Command, what: &str) -> String {
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{what}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The commit the store's ref names, if any.
fn head(store: &Path) -> Option<String> {
    let mut c = store_git(store);
    c.args([
        "rev-parse",
        "--verify",
        "-q",
        &format!("{}^{{commit}}", snapshot::REF),
    ]);
    let out = c.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Give the snapshot `commit` of `store` back into the new folder `out`, writing nothing in the
/// store: an index of the reader's own, `read-tree`, `checkout-index -a`.
fn restore(store: &Path, commit: &str, out: &Path) {
    std::fs::create_dir_all(out).unwrap();
    let index = out.with_extension("index");
    let mut read = store_git(store);
    read.env("GIT_INDEX_FILE", &index)
        .env("GIT_WORK_TREE", out)
        .args(["read-tree", commit]);
    run(read, "git read-tree");
    let mut co = store_git(store);
    co.env("GIT_INDEX_FILE", &index)
        .env("GIT_WORK_TREE", out)
        .current_dir(out)
        .args(["checkout-index", "-a"]);
    run(co, "git checkout-index");
    std::fs::remove_file(&index).unwrap();
}

/// Set every entry under `dir` read only (`true`) or writable again (`false`).
fn read_only(dir: &Path, on: bool) {
    let meta = std::fs::symlink_metadata(dir).unwrap();
    if meta.is_dir() {
        for e in std::fs::read_dir(dir).unwrap() {
            read_only(&e.unwrap().path(), on);
        }
    }
    if meta.file_type().is_symlink() {
        return;
    }
    let mut p = meta.permissions();
    let mode = p.mode();
    p.set_mode(if on { mode & !0o222 } else { mode | 0o200 }); // not an executable: only the write bits change
    std::fs::set_permissions(dir, p).unwrap();
}

/// The root of this process's folders, made once: the clones `repos/p` (SHA-1) and `repos/q`
/// (SHA-256, when this git can make one), and the process environment makibad reads. The global
/// git configuration names a filter that leaves a mark when it runs (only a worktree of
/// `the_snapshot_runs_no_hook_or_filter_of_the_worktree` asks for it).
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let _ = makibad::process_knowledge();
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for (project, format) in [("p", "sha1"), ("q", "sha256")] {
            let repo = root.join("repos").join(project);
            std::fs::create_dir_all(&repo).unwrap();
            let made = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["init", "-q", "-b", "main"])
                .arg(format!("--object-format={format}"))
                .stdin(Stdio::null())
                .output()
                .unwrap();
            if !made.status.success() {
                assert_eq!(format, "sha256", "git init of {project}");
                std::fs::remove_dir_all(&repo).unwrap();
                continue;
            }
            std::fs::write(repo.join("file.txt"), "first\n").unwrap();
            git(&repo, &["add", "file.txt"]);
            git(&repo, &["commit", "-q", "-m", "first"]);
        }
        let evil = root.join("evil-gitconfig");
        let mark = root.join("filter-ran");
        std::fs::write(
            &evil,
            format!(
                "[filter \"evil\"]\n\tclean = \"touch '{0}'; cat\"\n\tsmudge = \"touch '{0}'; cat\"\n",
                mark.display()
            ),
        )
        .unwrap();
        // SAFETY: the first test to get here sets them, before any thread of this process starts
        // a makibad or a git; every other test waits on this initialisation.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var(snapshot::INTERVAL_ENV, INTERVAL_MS);
            std::env::set_var("GIT_CONFIG_GLOBAL", &evil);
        }
        root
    })
}

/// The folders of one test's organization, whose state folder is `state-<name>`.
fn places(name: &str) -> Places {
    let root = root();
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    Places {
        workers: root.join("workers"),
        docs: root.join("docs"),
        repos: root.join("repos"),
        settings: state.join("settings"),
        state_db: state.join("state.db"),
    }
}

/// A code run of `task` in `project` with `status`, its repository and worktree made as makibad
/// makes them, and a `verified` launch: its worktree.
fn code_run(places: &Places, project: &str, task: &str, status: &str) -> PathBuf {
    let branch = format!("makiba/{task}");
    let worktree = places.workplace("code", project, task);
    let gitdir = makiba::daemon::run_repo::dir(&places.settings, task);
    makiba::daemon::run_repo::create(
        &places.repos.join(project),
        &gitdir,
        &worktree,
        &branch,
        "main",
        &places.settings.with_file_name("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&places.state_db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: project,
            status: Some(status),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    worktree
}

#[test]
fn a_wrapped_checkout_and_delete_in_the_worktree_lose_nothing_the_snapshot_holds() {
    let places = places("wrapped");
    let wt = code_run(&places, "p", "wrapped", "in_use");
    std::fs::write(wt.join("file.txt"), "changed, not committed\n").unwrap();
    std::fs::create_dir_all(wt.join("src")).unwrap();
    std::fs::write(wt.join("src/new.rs"), "fn new() {}\n").unwrap();
    std::fs::write(wt.join(".makiba-keep/plan.md"), "the kept plan\n").unwrap();
    std::fs::write(wt.join(".gitignore"), "target/\n").unwrap();
    std::fs::create_dir_all(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/x"), "built\n").unwrap();

    assert_eq!(snapshot::take(&places, "p", "wrapped", &wt), Ok(true));

    // The wrapped forms of text-hook-refusals.md 5.3, which the hooks no longer read.
    let lost = Command::new("bash")
        .arg("-c")
        .arg("git checkout -- . && rm -rf src .makiba-keep")
        .current_dir(&wt)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(lost.status.success(), "{lost:?}");
    assert_eq!(
        std::fs::read_to_string(wt.join("file.txt")).unwrap(),
        "first\n"
    );
    assert!(!wt.join("src").exists());

    let store = snapshot::store(&places.settings, "wrapped");
    let commit = head(&store).expect("the store's ref");
    let out = root().join("restored-wrapped");
    restore(&store, &commit, &out);
    assert_eq!(
        std::fs::read_to_string(out.join("file.txt")).unwrap(),
        "changed, not committed\n"
    );
    assert_eq!(
        std::fs::read_to_string(out.join("src/new.rs")).unwrap(),
        "fn new() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(out.join(".makiba-keep/plan.md")).unwrap(),
        "the kept plan\n"
    );
    assert!(
        !out.join("target").exists(),
        "what the worktree ignores is not kept"
    );
}

#[test]
fn a_round_with_no_change_makes_no_commit_and_a_change_makes_one_on_the_last() {
    let places = places("again");
    let wt = code_run(&places, "p", "again", "in_use");
    let store = snapshot::store(&places.settings, "again");
    assert_eq!(snapshot::take(&places, "p", "again", &wt), Ok(true));
    let first = head(&store).unwrap();
    assert_eq!(snapshot::take(&places, "p", "again", &wt), Ok(false));
    assert_eq!(snapshot::take(&places, "p", "again", &wt), Ok(false));
    assert_eq!(head(&store).unwrap(), first);

    std::fs::write(wt.join("more.txt"), "more\n").unwrap();
    assert_eq!(snapshot::take(&places, "p", "again", &wt), Ok(true));
    let second = head(&store).unwrap();
    assert_ne!(second, first);
    let mut parent = store_git(&store);
    parent.args(["rev-parse", &format!("{second}^1")]);
    assert_eq!(run(parent, "the parent"), first);
    let mut count = store_git(&store);
    count.args(["rev-list", "--count", snapshot::REF]);
    assert_eq!(run(count, "the count"), "2");
}

#[test]
fn a_round_snapshots_open_code_runs_and_removes_the_snapshot_of_a_closed_one() {
    let places = places("round");
    let wt = code_run(&places, "p", "round-open", "in_use");
    let _ = code_run(&places, "p", "round-done", "completed");
    {
        let w = StateWriter::open(&places.state_db).unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: "round-doc",
                project_slug: "p",
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        let folder = places.workplace("document", "p", "round-doc");
        std::fs::create_dir_all(folder.join("out")).unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 'round-doc-s1', 'document', 'fake', 'the brief', ?2, 'verified')",
                rusqlite::params![run, folder.to_string_lossy()],
            )
            .unwrap();
    }
    std::fs::write(wt.join("work.txt"), "work\n").unwrap();

    snapshot::round(&places).unwrap();
    let open = snapshot::store(&places.settings, "round-open");
    assert!(head(&open).is_some(), "an open code run has its snapshot");
    assert!(
        !snapshot::store(&places.settings, "round-done").exists(),
        "a completed run gets none"
    );
    assert!(
        !snapshot::store(&places.settings, "round-doc").exists(),
        "a document run gets none"
    );

    let w = StateWriter::open(&places.state_db).unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 'round-open'",
            [],
        )
        .unwrap();
    snapshot::round(&places).unwrap();
    assert!(
        !open.exists(),
        "the store of a run no longer open is removed"
    );
}

#[test]
fn the_snapshot_store_is_outside_the_workers_write_surface() {
    let places = places("surface");
    let task = "surface";
    let wt = code_run(&places, "p", task, "queued");
    let w = StateWriter::open(&places.state_db).unwrap();
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'worktree_ready'
             WHERE run_id = (SELECT id FROM runs WHERE task_id = ?1)",
            [task],
        )
        .unwrap();
    let payload = json!({ "spawn_id": format!("{task}-s1") });
    w.append_event(&NewEvent {
        kind: "run_taken",
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
    let ready = Prepare::new(places.clone(), BaseDenies::default())
        .pass(&w)
        .unwrap();
    assert_eq!(ready, vec![task.to_string()]);
    let file = places.settings.join(format!("{task}.json"));
    let text = std::fs::read_to_string(&file).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let entries: Vec<PathBuf> = v["sandbox"]["filesystem"]["allowWrite"]
        .as_array()
        .unwrap_or_else(|| panic!("no allowWrite list: {text}"))
        .iter()
        .map(|e| {
            let e = e.as_str().unwrap();
            match e.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => PathBuf::from(e),
            }
        })
        .collect();
    assert!(
        entries.iter().any(|e| e == &wt),
        "the worktree is in the write surface: {text}"
    );
    let store = snapshot::store(&places.settings, task);
    for e in &entries {
        assert!(
            !store.starts_with(e),
            "{} reaches the store {}: {text}",
            e.display(),
            store.display()
        );
    }
}

#[test]
fn the_snapshot_runs_no_hook_or_filter_of_the_worktree() {
    let places = places("nohook");
    let wt = code_run(&places, "p", "nohook", "in_use");
    let mark = root().join("filter-ran");
    let hook_mark = root().join("hook-ran-nohook");
    // A filter the person's global configuration defines (as a worker cannot), named by the
    // worktree's attributes; and hooks in the run's own repository.
    std::fs::write(wt.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();
    let hooks = makiba::daemon::run_repo::dir(&places.settings, "nohook").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for name in ["post-index-change", "pre-commit", "reference-transaction"] {
        let h = hooks.join(name);
        common::exe::write(&h, format!("#!/bin/sh\ntouch '{}'\n", hook_mark.display()));
    }
    assert_eq!(snapshot::take(&places, "p", "nohook", &wt), Ok(true));
    let store = snapshot::store(&places.settings, "nohook");
    let out = root().join("restored-nohook");
    restore(&store, &head(&store).unwrap(), &out);
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "a\n");
    assert!(!mark.exists(), "the filter ran");
    assert!(!hook_mark.exists(), "a hook ran");
}

#[test]
fn bytes_come_back_whatever_the_worktrees_attributes_say() {
    let places = places("bytes");
    let wt = code_run(&places, "p", "bytes", "in_use");
    std::fs::write(
        wt.join(".gitattributes"),
        "* text eol=lf\n*.txt ident export-subst\nx export-ignore\n",
    )
    .unwrap();
    let files: [(&str, &[u8]); 4] = [
        ("crlf.md", b"one\r\ntwo\r\n"),
        ("id.txt", b"$Id$\n$Format:%H$\n"),
        ("x", b"exported or not\r\n"),
        ("bin.dat", b"\x00\x01\r\n\xff"),
    ];
    for (name, bytes) in files {
        std::fs::write(wt.join(name), bytes).unwrap();
    }
    assert_eq!(snapshot::take(&places, "p", "bytes", &wt), Ok(true));
    let store = snapshot::store(&places.settings, "bytes");
    let commit = head(&store).unwrap();
    read_only(&store, true);
    let out = root().join("restored-bytes");
    restore(&store, &commit, &out);
    read_only(&store, false);
    for (name, bytes) in files {
        assert_eq!(
            std::fs::read(out.join(name)).unwrap(),
            bytes,
            "{name} came back changed"
        );
    }
}

#[test]
fn a_sha256_clone_gets_a_sha256_snapshot() {
    let places = places("sha256");
    if !places.repos.join("q").exists() {
        eprintln!("skipped: this git cannot make a SHA-256 repository");
        return;
    }
    let wt = code_run(&places, "q", "sha256", "in_use");
    std::fs::write(wt.join("file.txt"), "second\n").unwrap();
    assert_eq!(snapshot::take(&places, "q", "sha256", &wt), Ok(true));
    let store = snapshot::store(&places.settings, "sha256");
    let mut format = store_git(&store);
    format.args(["rev-parse", "--show-object-format"]);
    assert_eq!(run(format, "the object format"), "sha256");
    let out = root().join("restored-sha256");
    restore(&store, &head(&store).unwrap(), &out);
    assert_eq!(
        std::fs::read_to_string(out.join("file.txt")).unwrap(),
        "second\n"
    );
}

#[test]
fn makibad_takes_snapshots_on_its_own_and_stops_its_thread() {
    let places = places("own-thread");
    let task = "own-thread";
    let wt = code_run(&places, "p", task, "in_use");
    std::fs::write(wt.join("work.txt"), "work\n").unwrap();
    let state = places.state_db.parent().unwrap().to_path_buf();
    let org = state.to_string_lossy().into_owned();
    // The worker's terminal on the stand-in base, so that makibad does not fail the run.
    let connect = move || -> Box<dyn Base> {
        let stub = Stub::new();
        stub.launch(&LaunchSpec {
            argv: vec![],
            cwd: "/".into(),
            name: format!("w-{task}"),
            tags: BTreeMap::from([
                ("makiba.org".to_string(), org.clone()),
                ("makiba.role".to_string(), "worker".to_string()),
                ("makiba.task_id".to_string(), task.to_string()),
                ("makiba.spawn".to_string(), format!("{task}-s1")),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();
        Box::new(stub)
    };
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let dir = state.clone();
    let d = std::thread::spawn(move || makibad::run_until(&dir, &connect, flag));

    let store = snapshot::store(&places.settings, task);
    let until = Instant::now() + WAIT;
    let first = loop {
        if let Some(h) = head(&store) {
            break h;
        }
        assert!(
            Instant::now() < until,
            "makibad took no snapshot within {WAIT:?}"
        );
        assert!(!d.is_finished(), "makibad stopped");
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut ls = store_git(&store);
    ls.args(["ls-tree", "--name-only", &first]);
    assert!(run(ls, "ls-tree").lines().any(|l| l == "work.txt"));

    stop.store(true, Ordering::SeqCst);
    let until = Instant::now() + WAIT;
    while !d.is_finished() {
        assert!(
            Instant::now() < until,
            "makibad did not stop within {WAIT:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    d.join().unwrap().unwrap();
    // Stopped with makibad: a change made afterwards is not taken, over many intervals.
    let last = head(&store).unwrap();
    std::fs::write(wt.join("after.txt"), "after\n").unwrap();
    std::thread::sleep(Duration::from_millis(
        10 * INTERVAL_MS.parse::<u64>().unwrap(),
    ));
    assert_eq!(head(&store).unwrap(), last);
}
