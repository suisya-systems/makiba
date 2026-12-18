//! Issue 2028: what is read or written about a pushed branch goes where the push goes (origin's
//! push URL), never to the URL origin is fetched from.
//!
//! The behaviour: origin's fetch URL and push URL are two bare repositories. `update` must read the
//! task's branch from the second and the base from the first, also when another fetch of the
//! project's clone moves `refs/remotes/origin/<branch>` meanwhile (a `git` wrapper on makibad's
//! `PATH` does that after each fetch that names the push URL).
//!
//! The scan: outside the module of push.rs that names the destinations, the sources name origin and
//! the commands that read a remote only in the statements listed here. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

const TASK: &str = "t";
const BRANCH: &str = "makiba/t";

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_in(dir: &Path, message: &str, file: &str) -> String {
    std::fs::write(dir.join(file), message).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// The `git` of this process's `PATH`.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("git"))
        .find(|p| p.is_file())
        .expect("git on PATH")
}

#[test]
fn update_reads_the_branch_where_the_push_goes() {
    let dir = common::exe::private_folder("push-destination");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["repos/p", "workers/p", "docs", "state", "key", "bin"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let gh = root.join("gh");
    common::exe::write(&gh, "#!/bin/sh\necho '[]'\n");
    let clone = root.join("repos/p");
    let (fetched, pushed) = (root.join("fetched.git"), root.join("pushed.git"));
    for bare in [&fetched, &pushed] {
        git(&root, &["init", "-q", "--bare", &bare.to_string_lossy()]);
    }
    let (fetched_url, pushed_url) = (
        fetched.to_string_lossy().into_owned(),
        pushed.to_string_lossy().into_owned(),
    );
    git(&clone, &["init", "-q", "-b", "main"]);
    let first = commit_in(&clone, "first", "file.txt");
    git(&clone, &["remote", "add", "origin", &fetched_url]);
    git(&clone, &["push", "-q", &fetched_url, "main"]);
    git(&clone, &["push", "-q", &pushed_url, "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    git(&clone, &["config", "remote.origin.pushurl", &pushed_url]);
    let state = root.join("state");
    let worktree = root.join("workers/p").join(TASK);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), TASK),
        &worktree,
        BRANCH,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();

    // The branch at the push URL is the worktree's head; the one of that name at the fetch URL is
    // another commit; the base has moved at the fetch URL only.
    let head = commit_in(&worktree, "One change", "work.txt");
    let to = format!("HEAD:refs/heads/{BRANCH}");
    git(&worktree, &["push", "-q", &pushed_url, &to]);
    let tree = format!("{first}^{{tree}}");
    let other = |message: &str| git(&clone, &["commit-tree", &tree, "-p", &first, "-m", message]);
    let foreign = other("A branch of the same name");
    let moved = other("The base moves");
    let branch_ref = format!("refs/heads/{BRANCH}");
    git(
        &clone,
        &[
            "push",
            "-q",
            &fetched_url,
            &format!("{foreign}:{branch_ref}"),
            &format!("{moved}:refs/heads/main"),
        ],
    );

    let fired = root.join("moved-the-tracking-ref");
    let real = real_git();
    common::exe::write(
        &root.join("bin/git"),
        format!(
            "#!/bin/sh\n'{real}' \"$@\"\ncode=$?\ncase \" $* \" in\n*' fetch '*'{pushed_url}'*)\n  \
             '{real}' -C '{clone}' update-ref refs/remotes/origin/{BRANCH} {foreign} && : > \
             '{fired}'\n  ;;\nesac\nexit $code\n",
            real = real.display(),
            clone = clone.display(),
            fired = fired.display(),
        ),
    );
    let mut path = vec![root.join("bin")];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));

    let state_db = state.join("state.db");
    let w = StateWriter::open(&state_db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(BRANCH),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let _makibad = Process(
        makibad::daemon(&root)
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("MAKIBA_STATE_DIR", &state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_GH", &gh)
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let read = |sql: &str| -> Option<String> {
        Connection::open_with_flags(&state_db, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).optional())
            .unwrap_or(None)
    };
    let until = |what: &str, sql: &str| -> String {
        let end = Instant::now() + WAIT;
        loop {
            if let Some(v) = read(sql) {
                return v;
            }
            assert!(Instant::now() < end, "{what} is not there after {WAIT:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    // `base_resynced` is written last, so the door's writes cannot race makibad's start.
    until(
        "makibad's first Resync",
        "SELECT 'yes' FROM events WHERE kind = 'base_resynced' LIMIT 1",
    );
    let update = |base: &str| -> (String, String) {
        let r = door.handle(
            Some(&secretary),
            "update",
            json!({"task": TASK, "base": base}),
            None,
            true,
        );
        assert!(r.is_ok(), "update: {r:?}");
        let status = until(
            "the update's end",
            "SELECT status FROM commands WHERE id =
               (SELECT max(id) FROM commands WHERE verb = 'update') AND status != 'accepted'",
        );
        let notice = read(
            "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
               AND recipient = 'secretary' ORDER BY id DESC LIMIT 1",
        );
        (status, notice.unwrap_or_default())
    };

    let (status, notice) = update("main");
    assert_eq!(status, "done", "{notice}");
    assert!(fired.exists(), "no fetch named the push URL");
    let merged = git(&pushed, &["rev-parse", &branch_ref]);
    assert_eq!(
        git(&pushed, &["rev-list", "--parents", "-n", "1", &merged]),
        format!("{merged} {head} {moved}"),
        "the merge of the head and the base of the fetch URL"
    );
    assert_eq!(git(&fetched, &["rev-parse", &branch_ref]), foreign);
    assert_eq!(git(&fetched, &["rev-parse", "refs/heads/main"]), moved);

    let (status, notice) = update(BRANCH);
    assert_eq!(status, "failed", "{notice}");
    assert!(notice.contains("task's own branch"), "{notice}");
    assert_eq!(git(&pushed, &["rev-parse", &branch_ref]), merged);
}

/// What the scan looks for outside the statements of `ALLOWED`.
const WORDS: [&str; 5] = [
    "\"origin\"",
    "\"fetch\"",
    "\"ls-remote\"",
    "\"get-url\"",
    "\"remote.origin.url\"",
];

/// The statements outside `push::destination` that may name them, whitespace collapsed, each
/// with its file and how often it is there. None reads or writes a branch where a push would have
/// to go: they read a base branch, a pull request's own repository (its record names it, and the
/// gate requires the fetch URL to name it), the project's clone or a worker's repository.
const ALLOWED: &[(&str, usize, &str)] = &[
    // The base branch, for the builds behind it.
    (
        "src/daemon/behind.rs",
        1,
        r#"git(&[ "fetch", "--no-tags", "--quiet", "--refmap=", "--no-write-fetch-head", "origin", &format!("+refs/heads/{branch}:{own}"), ]);"#,
    ),
    // The base branch after a merge.
    (
        "src/daemon/belt.rs",
        1,
        r#"git(&[ "fetch", "--no-tags", "--quiet", "origin", &format!("+refs/heads/{branch}:{tracking}"), ])?;"#,
    ),
    // The gate: the pull request's repository, and the check that origin names it.
    (
        "src/daemon/gate.rs",
        1,
        r#""fetch", "--no-tags", "--quiet", "--refmap=", "origin", &format!("+refs/pull/{pr}/head:{r}/head"), &format!("+refs/heads/{base_branch}:{r}/base"),"#,
    ),
    // The gate: the pull request's head branch at its own repository, when GitHub's pull ref lags
    // behind the head (Issue 2351).
    (
        "src/daemon/gate.rs",
        1,
        r#""fetch", "--no-tags", "--quiet", "--refmap=", "origin", &format!("+refs/heads/{head_branch}:{r}"),"#,
    ),
    (
        "src/daemon/gate.rs",
        1,
        r#"git(clone, &["config", "--get-all", "remote.origin.url"])"#,
    ),
    // A folder on this machine that a run fetches from.
    (
        "src/daemon/prepare.rs",
        1,
        r#"&["config", "--get", "remote.origin.url"],"#,
    ),
    // The project's clone itself, and the word for what was done.
    (
        "src/daemon/project.rs",
        1,
        r#"git.run(Some(&dest), &["remote", "get-url", "origin"])?;"#,
    ),
    (
        "src/daemon/project.rs",
        1,
        r#"&["fetch", "--no-recurse-submodules", "--prune", "origin"],"#,
    ),
    (
        "src/daemon/project.rs",
        1,
        r#"git.run(Some(&dest), &["remote", "set-head", "origin", "--auto"])?;"#,
    ),
    ("src/daemon/project.rs", 1, r#""fetch" } else {"#),
    // Readiness: the pull request's repository; a head that is not the record's reads stale.
    (
        "src/daemon/ready.rs",
        1,
        r#"let fetch: Vec<&str> = vec![ "fetch", "-q", "--no-write-fetch-head", "--no-auto-gc", "--no-tags", "--refmap=", "origin", ];"#,
    ),
    (
        "src/daemon/ready.rs",
        1,
        r#"g.run_status(&["ls-remote", "--exit-code", "origin", branch.as_str()])?;"#,
    ),
    // A worker's repository, whose origin is the project's clone on this machine.
    (
        "src/daemon/run_repo.rs",
        1,
        r#"("remote.origin.url", repo_s.into_owned()),"#,
    ),
    (
        "src/daemon/run_repo.rs",
        1,
        r#".or_else(|_| clone(&["config", "--get", "remote.origin.url"]))"#,
    ),
    (
        "src/daemon/run_repo.rs",
        1,
        r#"read(gitdir, workplace, &["fetch", "-q", "--no-tags", "origin"])?;"#,
    ),
    // Which repository a project is.
    (
        "src/daemon/triage.rs",
        1,
        r#""--get-all", "remote.origin.url","#,
    ),
];

/// Whether `line` opens an inline module: `mod x {`, with or without a visibility.
fn opens_module(line: &str) -> bool {
    let mut l = line.trim();
    if let Some(rest) = l.strip_prefix("pub") {
        l = rest.trim_start();
        if l.starts_with('(') {
            l = l.split_once(')').map_or("", |(_, r)| r).trim_start();
        }
    }
    l.starts_with("mod ") && l.ends_with('{')
}

/// The source of `file` that the scan reads, whitespace collapsed: without comment lines, inline
/// test modules, and `push::destination`, the one place that names a destination.
fn code(file: &str, text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        let mut at = i;
        if line == "#[cfg(test)]" {
            while lines.get(at).is_some_and(|l| l.trim().starts_with("#[")) {
                at += 1;
            }
        }
        let test_module = at > i && lines.get(at).is_some_and(|l| opens_module(l));
        let destination = file == "src/daemon/push.rs" && line == "mod destination {";
        if test_module || destination {
            // rustfmt closes a module with a brace at its own indentation.
            let indent = lines[at].len() - lines[at].trim_start().len();
            let close = format!("{}}}", " ".repeat(indent));
            i = lines[at + 1..]
                .iter()
                .position(|l| *l == close)
                .map_or(lines.len(), |n| at + 1 + n + 1);
            continue;
        }
        if !line.starts_with("//") {
            kept.push(lines[i]);
        }
        i += 1;
    }
    kept.iter()
        .flat_map(|l| l.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
}

/// What is wrong with the collapsed `code` of `file`.
fn problems(file: &str, code: &str) -> Vec<String> {
    let mut rest = code.to_string();
    let mut found = Vec::new();
    for (_, times, statement) in ALLOWED.iter().filter(|(f, ..)| *f == file) {
        let there = code.matches(statement).count();
        if there != *times {
            found.push(format!(
                "{file}: {there} of an allowed statement, not {times}: {statement}"
            ));
        }
        rest = rest.replace(statement, " ");
    }
    for word in WORDS {
        for (at, _) in rest.match_indices(word) {
            let around: String = rest[..at]
                .chars()
                .rev()
                .take(60)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .chain(rest[at..].chars().take(60))
                .collect();
            found.push(format!(
                "{file}: {word} outside push::destination: {around}"
            ));
        }
    }
    found
}

/// The module roots whose folders the splits of Issues 2227-2229 move parts into.
const MODULE_ROOTS: [&str; 3] = [
    "src/daemon/belt.rs",
    "src/daemon/door.rs",
    "src/daemon/prwatch.rs",
];

/// The file `path` is checked as: the module root, for a `.rs` file at any depth under the folder
/// of one of [`MODULE_ROOTS`] not named `tests.rs`; else `path` itself (Issue 2241).
fn as_root(path: &str) -> &str {
    let rust =
        path.ends_with(".rs") && Path::new(path).file_name().is_some_and(|n| n != "tests.rs");
    MODULE_ROOTS
        .into_iter()
        .find(|r| {
            rust && path
                .strip_prefix(r.strip_suffix(".rs").unwrap())
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .unwrap_or(path)
}

#[test]
fn a_file_of_a_module_folder_is_checked_as_its_root() {
    for (path, root) in [
        ("src/daemon/door/a.rs", "src/daemon/door.rs"),
        ("src/daemon/belt/x/y.rs", "src/daemon/belt.rs"),
        ("src/daemon/prwatch/a.rs", "src/daemon/prwatch.rs"),
        ("src/daemon/prwatch/tests.rs", "src/daemon/prwatch/tests.rs"),
        ("src/daemon/door/x/tests.rs", "src/daemon/door/x/tests.rs"),
        ("src/daemon/door/notes.md", "src/daemon/door/notes.md"),
        ("src/daemon/belt/a.sql", "src/daemon/belt/a.sql"),
        ("src/daemon/other/a.rs", "src/daemon/other/a.rs"),
        ("src/daemon/doors/a.rs", "src/daemon/doors/a.rs"),
        ("src/daemon/door.rs", "src/daemon/door.rs"),
    ] {
        assert_eq!(as_root(path), root, "{path}");
    }
}

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn only_the_destination_module_names_where_a_branch_is_read_or_written() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    files.sort();
    // The code of each file, that of a module folder's file put after its root's (Issue 2241).
    let mut codes: BTreeMap<String, String> = BTreeMap::new();
    for path in &files {
        let file = path.strip_prefix(root).unwrap().to_string_lossy();
        let text = std::fs::read_to_string(path).unwrap();
        let into = codes.entry(as_root(&file).to_string()).or_default();
        if !into.is_empty() {
            into.push(' ');
        }
        into.push_str(&code(&file, &text));
    }
    let mut found = Vec::new();
    for (file, code) in &codes {
        found.extend(problems(file, code));
    }
    for (file, ..) in ALLOWED {
        assert!(root.join(file).is_file(), "{file} is not there");
    }
    assert!(found.is_empty(), "{}", found.join("\n"));

    // The scan itself: a destination changed, a remote left out and a new bare fetch are each
    // reported.
    let file = "src/daemon/ready.rs";
    let ready = code(file, &std::fs::read_to_string(root.join(file)).unwrap());
    let asked = r#""--exit-code", "origin", branch"#;
    assert!(ready.contains(asked));
    for altered in [
        ready.replace(asked, r#""--exit-code", url, branch"#),
        ready.replace(asked, r#""--exit-code", branch"#),
        format!(r#"{ready} git(dir, &["fetch", "origin"]);"#),
    ] {
        assert!(!problems(file, &altered).is_empty());
    }
}
