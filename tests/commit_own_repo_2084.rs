//! Issue 2084 (line L-K14): the code run's git hooks read the list of known private strings as the
//! push does, without the run's own repository name. makibad's list pass writes, beside the
//! strings, each project's own name by the push's rule (`private_repos::without_own`), and the run
//! made for a project records that project in its own git config (`run_repo::create_for_project`,
//! what prepare calls). The hooks read the key from the run's own `config` file alone, so nothing a
//! worker can set (`git -c`, `GIT_CONFIG_COUNT`, a `commondir` file, `GIT_COMMON_DIR`) names
//! another project.
//!
//! The list is written by makibad's own pass (`PrivateRepos::publish`) from a state.db of stand-in
//! projects with no public reading; the hook scripts are the ones `git_hook::install` writes,
//! copied into place through `tests/common/exe.rs`. Every repository name is a stand-in; commits
//! are made as `t <t@example.com>`.

mod common;

use makiba::daemon::run_repo;
use makiba::db::writer::StateWriter;
use makiba::hooks::private_repos::PrivateRepos;
use makiba::hooks::private_strings::Kind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const OWN: &str = "standin-owner/own-repo";
const OTHER: &str = "standin-owner/other-repo";
const THIRD: &str = "standin-owner/third-repo";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    hooks: PathBuf,
    clone: PathBuf,
    w: StateWriter,
    pass: PrivateRepos,
}

struct Run {
    wt: PathBuf,
    gitdir: PathBuf,
}

fn git_at(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(Stdio::null());
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git_at(dir, args, &[]);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let hooks = root.join("hooks");
        let staging = root.join("staging");
        makiba::hooks::git_hook::install(&staging, Path::new(MAKIBA)).unwrap();
        std::fs::create_dir_all(&hooks).unwrap();
        for e in std::fs::read_dir(&staging).unwrap().flatten() {
            common::exe::copy(&e.path(), &hooks.join(e.file_name()));
        }
        let clone = root.join("clone");
        std::fs::create_dir_all(&clone).unwrap();
        git_ok(&clone, &["init", "-q", "-b", "main"]);
        std::fs::write(clone.join("README"), "readme\n").unwrap();
        git_ok(&clone, &["add", "README"]);
        git_ok(
            &clone,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        let w = StateWriter::open(&root.join("state.db")).unwrap();
        for (slug, name) in [("own", OWN), ("other", OTHER), ("third", THIRD)] {
            let url = format!("https://github.com/{name}");
            w.ensure_project(slug, None, Some(&url)).unwrap();
        }
        let mut pass = PrivateRepos::from_env(hooks.clone());
        pass.publish(&w).unwrap();
        Fixture {
            _dir: dir,
            root,
            hooks,
            clone,
            w,
            pass,
        }
    }

    /// The run of `project` as prepare makes it; with `None`, a run made by `run_repo::create`,
    /// which records no project.
    fn run(&self, name: &str, project: Option<&str>) -> Run {
        let gitdir = self.root.join("git").join(name);
        let wt = self.root.join("workers").join(name);
        let branch = format!("makiba/{name}");
        match project {
            Some(p) => run_repo::create_for_project(
                &self.clone,
                &gitdir,
                &wt,
                &branch,
                "main",
                &self.hooks,
                p,
            )
            .unwrap(),
            None => {
                run_repo::create(&self.clone, &gitdir, &wt, &branch, "main", &self.hooks).unwrap()
            }
        }
        Run { wt, gitdir }
    }
}

impl Run {
    /// Write and stage `file`, then commit with the hooks on.
    fn commit_file(&self, file: &str, text: &str, env: &[(&str, &str)]) -> Output {
        std::fs::write(self.wt.join(file), text).unwrap();
        git_ok(&self.wt, &["add", file]);
        git_at(&self.wt, &["commit", "-q", "-m", "a change"], env)
    }

    /// An empty commit with the hooks on, holding `message`.
    fn commit_message(&self, message: &str, env: &[(&str, &str)]) -> Output {
        git_at(
            &self.wt,
            &["commit", "-q", "--allow-empty", "-m", message],
            env,
        )
    }

    /// A commit with the hooks off: to put an occurrence on the branch.
    fn commit_off(&self, file: &str, text: &str, message: &str) {
        std::fs::write(self.wt.join(file), text).unwrap();
        git_ok(&self.wt, &["add", file]);
        git_ok(
            &self.wt,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
    }

    fn head(&self) -> String {
        git_ok(&self.wt, &["rev-parse", "HEAD"])
    }

    /// Put the work tree and the index back at `HEAD` after a refused commit.
    fn reset(&self) {
        git_ok(&self.wt, &["reset", "-q", "--hard", "HEAD"]);
    }
}

/// The commit went in.
fn went(out: &Output, run: &Run, before: &str, what: &str) {
    assert!(out.status.success(), "{what}: {}", stderr(out));
    assert_ne!(run.head(), before, "{what}: no commit was made");
}

/// The commit was refused by `hook` as another project's repository name, the value not shown.
fn refused(out: &Output, run: &Run, before: &str, hook: &str, what: &str) {
    let err = stderr(out);
    assert!(!out.status.success(), "{what}: the commit went in");
    assert_eq!(run.head(), before, "{what}: a commit was made");
    assert!(err.contains(hook), "{what}: not refused by {hook}: {err}");
    assert!(
        err.contains(Kind::PrivateRepo.words()),
        "{what}: not refused as a private repository's name: {err}"
    );
    for name in [OTHER, THIRD] {
        assert!(
            !err.to_ascii_lowercase().contains(name),
            "{what}: the refusal shows a name: {err}"
        );
    }
}

#[test]
fn the_runs_own_name_goes_by_pre_commit_and_commit_msg() {
    let f = Fixture::new();
    let run = f.run("t1", Some("own"));
    let before = run.head();
    let out = run.commit_file(
        "LINKS.md",
        &format!("See https://github.com/{OWN} and {}.\n", OWN.to_uppercase()),
        &[],
    );
    went(&out, &run, &before, "the own name in a file");
    let before = run.head();
    let out = run.commit_message(&format!("Link {OWN} in the readme"), &[]);
    went(&out, &run, &before, "the own name in a message");
}

#[test]
fn another_projects_name_is_refused_by_pre_commit_and_commit_msg() {
    let f = Fixture::new();
    let run = f.run("t2", Some("own"));
    let before = run.head();
    let out = run.commit_file("LINKS.md", &format!("See {OTHER}.\n"), &[]);
    refused(&out, &run, &before, "pre-commit", "another name in a file");
    run.reset();
    let out = run.commit_message(&format!("Link {OTHER}"), &[]);
    refused(
        &out,
        &run,
        &before,
        "commit-msg",
        "another name in a message",
    );
}

#[test]
fn swapping_one_private_name_for_another_is_refused() {
    let f = Fixture::new();
    let run = f.run("t3", Some("own"));
    run.commit_off("LINKS.md", &format!("See {OTHER}.\n"), "put another name");
    let before = run.head();
    let out = run.commit_file("LINKS.md", &format!("See {THIRD}.\n"), &[]);
    refused(
        &out,
        &run,
        &before,
        "pre-commit",
        "another name for another",
    );
    run.reset();

    run.commit_off("OWN.md", &format!("See {OWN}.\n"), "put the own name");
    let before = run.head();
    let out = run.commit_file("OWN.md", &format!("See {OTHER}.\n"), &[]);
    refused(
        &out,
        &run,
        &before,
        "pre-commit",
        "the own name for another",
    );
    run.reset();

    run.commit_off("NOTE", "note\n", &format!("Link {OTHER}"));
    let before = run.head();
    let out = git_at(
        &run.wt,
        &["commit", "-q", "--amend", "-m", &format!("Link {THIRD}")],
        &[],
    );
    refused(
        &out,
        &run,
        &before,
        "commit-msg",
        "a message's name for another",
    );
}

#[test]
fn a_same_named_origin_elsewhere_keeps_the_own_name_refused() {
    let mut f = Fixture::new();
    let url = format!("https://git.example.com/{OWN}");
    f.w.ensure_project("dup", None, Some(&url)).unwrap();
    f.pass.publish(&f.w).unwrap();
    let run = f.run("t4", Some("own"));
    let before = run.head();
    let out = run.commit_file("LINKS.md", &format!("See {OWN}.\n"), &[]);
    let err = stderr(&out);
    assert!(!out.status.success(), "the shared own name went in a file");
    assert!(err.contains("pre-commit"), "{err}");
    assert!(err.contains(Kind::PrivateRepo.words()), "{err}");
    assert_eq!(run.head(), before);
    run.reset();
    let out = run.commit_message(&format!("Link {OWN}"), &[]);
    let err = stderr(&out);
    assert!(
        !out.status.success(),
        "the shared own name went in a message"
    );
    assert!(err.contains("commit-msg"), "{err}");
    assert!(err.contains(Kind::PrivateRepo.words()), "{err}");
    assert_eq!(run.head(), before);
}

#[test]
fn nothing_the_worker_writes_can_name_another_project() {
    let f = Fixture::new();
    let run = f.run("t5", Some("own"));
    // A folder of the worker's own whose config names `other`, borrowing the run's objects and
    // keeping its hooks, for `commondir` and `GIT_COMMON_DIR` to point at.
    let fake = f.root.join("fake");
    git_ok(&f.root, &["init", "-q", "--bare", fake.to_str().unwrap()]);
    git_ok(&fake, &["config", "makiba.project", "other"]);
    git_ok(
        &fake,
        &["config", "core.hooksPath", f.hooks.to_str().unwrap()],
    );
    std::fs::write(
        fake.join("objects/info/alternates"),
        format!("{}\n", run.gitdir.join("objects").display()),
    )
    .unwrap();
    let fake_s = fake.to_str().unwrap().to_string();
    let env_cases: [(&str, Vec<(&str, &str)>); 3] = [
        (
            "GIT_CONFIG_COUNT",
            vec![
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "makiba.project"),
                ("GIT_CONFIG_VALUE_0", "other"),
            ],
        ),
        ("GIT_COMMON_DIR", vec![("GIT_COMMON_DIR", fake_s.as_str())]),
        ("git -c", vec![]),
    ];
    for (what, env) in &env_cases {
        let before = run.head();
        let file = format!("{what}.md").replace(' ', "-");
        std::fs::write(run.wt.join(&file), format!("See {OTHER}.\n")).unwrap();
        git_ok(&run.wt, &["add", &file]);
        let mut args = vec![];
        if *what == "git -c" {
            args.extend(["-c", "makiba.project=other"]);
        }
        args.extend(["commit", "-q", "-m", "a change"]);
        let out = git_at(&run.wt, &args, env);
        refused(
            &out,
            &run,
            &before,
            "pre-commit",
            &format!("{what}: a file"),
        );
        run.reset();
        let mut args = vec![];
        if *what == "git -c" {
            args.extend(["-c", "makiba.project=other"]);
        }
        let message = format!("Link {OTHER}");
        args.extend(["commit", "-q", "--allow-empty", "-m", &message]);
        let out = git_at(&run.wt, &args, env);
        refused(
            &out,
            &run,
            &before,
            "commit-msg",
            &format!("{what}: a message"),
        );
    }
    std::fs::write(run.gitdir.join("commondir"), format!("{fake_s}\n")).unwrap();
    // The branch is unborn in the worker's folder: no head before, none after.
    let out = git_at(&run.wt, &["rev-parse", "-q", "--verify", "HEAD"], &[]);
    let before = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let head = || {
        let out = git_at(&run.wt, &["rev-parse", "-q", "--verify", "HEAD"], &[]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // The message first, while the index holds nothing new.
    let out = git_at(
        &run.wt,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            &format!("Link {OTHER}"),
        ],
        &[],
    );
    let err = stderr(&out);
    assert!(!out.status.success(), "commondir: a message went in");
    assert!(err.contains("commit-msg"), "commondir: {err}");
    assert!(err.contains(Kind::PrivateRepo.words()), "commondir: {err}");
    assert_eq!(head(), before, "commondir: a commit was made");
    std::fs::write(run.wt.join("commondir.md"), format!("See {OTHER}.\n")).unwrap();
    git_ok(&run.wt, &["add", "commondir.md"]);
    let out = git_at(&run.wt, &["commit", "-q", "-m", "a change"], &[]);
    let err = stderr(&out);
    assert!(!out.status.success(), "commondir: a file went in");
    assert!(err.contains("pre-commit"), "commondir: {err}");
    assert!(err.contains(Kind::PrivateRepo.words()), "commondir: {err}");
    assert_eq!(head(), before, "commondir: a commit was made");
}

#[test]
fn a_run_without_the_key_reads_the_whole_list() {
    let f = Fixture::new();
    let run = f.run("t6", None);
    let before = run.head();
    let out = run.commit_file("LINKS.md", &format!("See {OWN}.\n"), &[]);
    let err = stderr(&out);
    assert!(
        !out.status.success(),
        "the own name went in without the key"
    );
    assert!(err.contains(Kind::PrivateRepo.words()), "{err}");
    assert_eq!(run.head(), before);
}
