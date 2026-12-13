//! Issue 2084, diff review round 2: a worker that points its workplace's git folder (the `.git`
//! file, or `GIT_DIR`) at a folder of its own whose `commondir` leads back to the run's git folder
//! still commits onto the run's branch with the run's hooks, but cannot have them leave out
//! another project's name through that folder's `config`. The hooks take the run's project only
//! when the git folder's and the common git folder's `config` files name the same one.
//!
//! Built as tests/commit_own_repo_2084.rs is: makibad's list pass writes the list from a state.db
//! of stand-in projects, the run is made by `run_repo::create_for_project`, and the hook scripts
//! `git_hook::install` writes are copied into place through `tests/common/exe.rs`.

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

fn git_at(dir: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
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

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
    gitdir: PathBuf,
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
            &["-c", "core.hooksPath=/dev/null", "commit", "-q", "-m", "i"],
        );
        let w = StateWriter::open(&root.join("state.db")).unwrap();
        for (slug, name) in [("own", OWN), ("other", OTHER)] {
            let url = format!("https://github.com/{name}");
            w.ensure_project(slug, None, Some(&url)).unwrap();
        }
        PrivateRepos::from_env(hooks.clone()).publish(&w).unwrap();
        let gitdir = root.join("git/run");
        let wt = root.join("workers/run");
        run_repo::create_for_project(&clone, &gitdir, &wt, "makiba/run", "main", &hooks, "own")
            .unwrap();
        Fixture {
            _dir: dir,
            root,
            wt,
            gitdir,
        }
    }

    /// A git folder of the worker's own: its `commondir` is the run's git folder, its `HEAD` and
    /// index the run's, its `config` names `other`.
    fn redirect(&self) -> PathBuf {
        let fake = self.root.join("fake");
        std::fs::create_dir_all(&fake).unwrap();
        std::fs::write(
            fake.join("commondir"),
            format!("{}\n", self.gitdir.display()),
        )
        .unwrap();
        for name in ["HEAD", "index"] {
            std::fs::write(
                fake.join(name),
                std::fs::read(self.gitdir.join(name)).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(fake.join("config"), "[makiba]\n\tproject = other\n").unwrap();
        fake
    }

    fn head(&self) -> String {
        git_ok(&self.wt, &["rev-parse", "HEAD"])
    }
}

/// Refused by `hook` as another project's repository name, the value not shown, no commit made.
fn refused(out: &Output, f: &Fixture, before: &str, hook: &str, what: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{what}: the commit went in");
    assert!(err.contains(hook), "{what}: not refused by {hook}: {err}");
    assert!(
        err.contains(Kind::PrivateRepo.words()),
        "{what}: not refused as a private repository's name: {err}"
    );
    assert!(
        !err.contains(OTHER),
        "{what}: the refusal shows the name: {err}"
    );
    assert_eq!(f.head(), before, "{what}: a commit was made");
}

#[test]
fn a_redirected_git_folder_cannot_name_another_project() {
    let f = Fixture::new();
    let fake = f.redirect();
    // The workplace's `.git` file, which the worker can write, names the folder of its own.
    std::fs::write(f.wt.join(".git"), format!("gitdir: {}\n", fake.display())).unwrap();
    assert_eq!(
        git_ok(
            &f.wt,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"]
        ),
        f.gitdir.display().to_string(),
        "the redirected folder must lead to the run's branch"
    );
    let before = f.head();
    std::fs::write(f.wt.join("LINKS.md"), format!("See {OTHER}.\n")).unwrap();
    git_ok(&f.wt, &["add", "LINKS.md"]);
    let out = git_at(&f.wt, &["commit", "-q", "-m", "a change"], &[]);
    refused(&out, &f, &before, "pre-commit", ".git file: a file");
    git_ok(&f.wt, &["reset", "-q", "--hard", "HEAD"]);
    let message = format!("Link {OTHER}");
    let out = git_at(
        &f.wt,
        &["commit", "-q", "--allow-empty", "-m", &message],
        &[],
    );
    refused(&out, &f, &before, "commit-msg", ".git file: a message");
}

#[test]
fn git_dir_naming_a_folder_of_the_workers_own_cannot_name_another_project() {
    let f = Fixture::new();
    let fake = f.redirect();
    let env: [(&str, &Path); 2] = [("GIT_DIR", &fake), ("GIT_WORK_TREE", &f.wt)];
    let before = f.head();
    std::fs::write(f.wt.join("LINKS.md"), format!("See {OTHER}.\n")).unwrap();
    let out = git_at(&f.wt, &["add", "LINKS.md"], &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = git_at(&f.wt, &["commit", "-q", "-m", "a change"], &env);
    refused(&out, &f, &before, "pre-commit", "GIT_DIR: a file");
    let out = git_at(&f.wt, &["reset", "-q", "--hard", "HEAD"], &env);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let message = format!("Link {OTHER}");
    let out = git_at(
        &f.wt,
        &["commit", "-q", "--allow-empty", "-m", &message],
        &env,
    );
    refused(&out, &f, &before, "commit-msg", "GIT_DIR: a message");
}
