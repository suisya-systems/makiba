//! Issue 2876 (a slice of Issue 2864): makibad tells a worker, from the paths of its change,
//! whether the change needs a test commit, and why, by the push's and the merge gate's own
//! judgments, so the worker's rules no longer hold the list.
//!
//! - One case for each kind of the list the rules held, and for what stands beside it: the answer's
//!   `test_commit`, `reason`, `path` and `ci`.
//! - Agreement: the same paths are then committed with no declared test and pushed as the secretary
//!   asks. The push is held exactly when `test_commit` was true, naming the same file; and what
//!   `gate::docs_only`, `test_only` and `lists_only` say of the commit is asserted by itself.
//! - Every row of `tests/fixtures/test_classes.tsv`, asked alone.
//! - The mix of edited tests and a source file; refusals; the answer is no permission.
//! - The rules and the pull-request skill.
//!
//! Each project has a local bare origin, and the worker's and the secretary's tools are a door on
//! its `state.db` in this process. The merge approval mode is the project's setting. Where a case
//! pushes, `makibad` runs as a process of its own (tests/common/makibad.rs) on the stand-in base:
//! it listens on a free port of 127.0.0.1, so those tests stand apart, and the answers of the same
//! cases are asked without it too.

mod common;

use common::makibad;
use makiba::agents;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::{gate, run_repo};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{DoorError, ErrorKind, Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog.
const WAIT: Duration = Duration::from_secs(60);

/// Every call fails: nothing here reads GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const CI_FILE: &str = ".github/workflows/ci.yml";
const ON_PULL_REQUEST: &str = "name: ci\non: pull_request\njobs: {}\n";
const PUBLISHES: &str = "name: site\non:\n  push:\n    branches: [main]\njobs:\n  a:\n    \
                         runs-on: ubuntu-latest\n";

/// The folders the projects of this process share, set once for the doors in it.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "share", "key"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        common::exe::write(&root.join("gh"), STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", root.join("gh"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            // It would win over the `core.sshCommand` of `a_stalled_origin_is_read_once_at_a_time`.
            std::env::remove_var("GIT_SSH_COMMAND");
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "core.hooksPath=/dev/null"])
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

fn write_in(dir: &Path, path: &str, text: &str) {
    let dest = dir.join(path);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, text).unwrap();
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The project `<name>` and its code run `<name>`, whose worktree is on `makiba/<name>`.
struct Org {
    name: String,
    clone: PathBuf,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    /// The base the next branch starts from: `main` at origin.
    base: String,
    door: Door,
    worker: String,
    secretary: String,
    makibad: Option<Process>,
}

/// The project `name` under `mode`, whose `main` holds the files `base` beside a source file, a
/// test and a document. No makibad runs yet.
fn org(name: &str, mode: &str, base: &[(&str, &str)]) -> Org {
    let root = root();
    let (clone, origin) = (
        root.join("repos").join(name),
        root.join(format!("{name}.git")),
    );
    std::fs::create_dir_all(&clone).unwrap();
    let bare = format!("{name}.git");
    git(root, &["init", "-q", "--bare", "-b", "main", &bare]);
    git(&clone, &["init", "-q", "-b", "main"]);
    for (path, text) in [
        ("src/lib.rs", "pub fn f() {}\n"),
        ("tests/old.rs", "#[test]\nfn old() {}\n"),
        ("README.md", "p\n"),
    ]
    .iter()
    .chain(base)
    {
        write_in(&clone, path, text);
        git(&clone, &["add", path]);
    }
    git(&clone, &["commit", "-q", "-m", "first"]);
    let first = git(&clone, &["rev-parse", "HEAD"]);
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    run_repo::create(
        &clone,
        &run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{name}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &worker_agent_id(name),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    door.handle(
        Some(&person),
        "config",
        json!({"action": "set", "key": "merge_approval_mode", "value": mode, "project": name}),
        None,
        false,
    )
    .unwrap_or_else(|e| panic!("config set: {e:?}"));
    Org {
        name: name.into(),
        clone,
        origin,
        state,
        worktree,
        base: first,
        door,
        worker,
        secretary,
        makibad: None,
    }
}

fn until<T>(what: &str, read: impl Fn() -> Option<T>) -> T {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(v) = read() {
            return v;
        }
        assert!(Instant::now() < end, "{what}: not within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What a change is asked and committed as. A path that starts with `-` is deleted.
struct Case<'a> {
    what: &'a str,
    paths: &'a [&'a str],
    reason: &'a str,
    /// The file that decides.
    path: Option<&'a str>,
    /// Which of `docs_only`, `test_only` and `lists_only` holds of the commit.
    gate: &'a str,
}

impl Org {
    fn start(&mut self) {
        let root = root();
        let child = makibad::daemon(&self.state)
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_GH", root.join("gh"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.makibad = Some(Process(child));
        // Written last, so the door's writes cannot race makibad's start.
        until("makibad's first Resync", || {
            (self.count("events WHERE kind = 'base_resynced'") > 0).then_some(())
        });
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// The rows of `from`; none while the database cannot be read.
    fn count(&self, from: &str) -> i64 {
        self.conn()
            .query_row(&format!("SELECT count(*) FROM {from}"), [], |r| r.get(0))
            .unwrap_or(0)
    }

    fn ask_as(&self, key: &str, task: &str, paths: &[&str]) -> Result<Value, DoorError> {
        let args = json!({"task": task, "paths": paths});
        self.door.handle(Some(key), "test_first", args, None, true)
    }

    /// The worker's question about `paths`, a leading `-` left out.
    fn ask(&self, paths: &[&str]) -> Value {
        let paths: Vec<&str> = paths.iter().map(|p| p.trim_start_matches('-')).collect();
        self.ask_as(&self.worker, &self.name, &paths)
            .unwrap_or_else(|e| panic!("{paths:?}: {e:?}"))
    }

    /// Why the question is refused, and with which kind.
    fn refused(&self, paths: &[&str]) -> (ErrorKind, String) {
        let e = self
            .ask_as(&self.worker, &self.name, paths)
            .expect_err("an answer");
        (e.kind, e.message)
    }

    /// The worktree back at the base, and the branch not at origin.
    fn fresh(&self) {
        git(&self.worktree, &["reset", "-q", "--hard", &self.base]);
        if self.at_origin().is_some() {
            let full = format!("refs/heads/makiba/{}", self.name);
            git(&self.origin, &["update-ref", "-d", &full]);
        }
    }

    fn at_origin(&self) -> Option<String> {
        let full = format!("refs/heads/makiba/{}", self.name);
        let out = git(
            &self.origin,
            &["for-each-ref", "--format=%(objectname)", &full],
        );
        (!out.is_empty()).then_some(out)
    }

    /// The change of `paths` as one commit that declares no test.
    fn commit(&self, paths: &[&str]) -> String {
        for p in paths {
            match p.strip_prefix('-') {
                Some(gone) => {
                    git(&self.worktree, &["rm", "-q", gone]);
                }
                None => {
                    write_in(&self.worktree, p, &format!("changed in {}\n", paths.len()));
                    git(&self.worktree, &["add", "-f", p]);
                }
            }
        }
        git(&self.worktree, &["commit", "-q", "-m", "a change"]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// `main` at origin gains a commit with `files` (no text: deleted), and the project's clone has
    /// fetched it. The worktree is left at the base it was at.
    fn move_base(&mut self, files: &[(&str, Option<&str>)]) {
        git(&self.worktree, &["reset", "-q", "--hard", &self.base]);
        for (path, text) in files {
            match text {
                Some(text) => {
                    write_in(&self.worktree, path, text);
                    git(&self.worktree, &["add", path]);
                }
                None => {
                    git(&self.worktree, &["rm", "-q", path]);
                }
            }
        }
        git(&self.worktree, &["commit", "-q", "-m", "the base moves"]);
        let moved = git(&self.worktree, &["rev-parse", "HEAD"]);
        let origin = self.origin.to_string_lossy().into_owned();
        git(
            &self.worktree,
            &["push", "-q", &origin, "HEAD:refs/heads/main"],
        );
        git(&self.worktree, &["reset", "-q", "--hard", &self.base]);
        git(&self.clone, &["fetch", "-q", "origin"]);
        self.base = moved;
    }

    /// The secretary's push of the worktree's head: whether it went, and the notice.
    fn push(&self) -> (bool, String) {
        let args = json!({"task": self.name});
        let r = self
            .door
            .handle(Some(&self.secretary), "push", args, None, true);
        assert!(r.is_ok(), "push: {r:?}");
        let status = until("the push", || {
            self.conn()
                .query_row(
                    "SELECT status FROM commands WHERE verb = 'push' ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None)
                .filter(|s| s != "accepted")
        });
        let notice = self
            .conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or_default();
        let head = git(&self.worktree, &["rev-parse", "HEAD"]);
        let went = self.at_origin().as_deref() == Some(head.as_str());
        assert_eq!(went, status == "done", "{status}: {notice}");
        (went, notice)
    }

    /// Each case, asked, then committed: the answer and the gate beside it, and the push too where
    /// the test started makibad. `ci` is what every answer says of the base.
    fn agree(&self, ci: &str, cases: &[Case]) {
        for c in cases {
            self.fresh();
            let what = c.what;
            let a = self.ask(c.paths);
            assert_eq!(a["reason"], json!(c.reason), "{what}: {a}");
            assert_eq!(a["test_commit"], json!(c.reason == "path"), "{what}: {a}");
            assert_eq!(a["path"].as_str(), c.path, "{what}: {a}");
            assert_eq!(a["ci"], json!(ci), "{what}: {a}");
            assert_eq!(a["base"], json!(self.base), "{what}: {a}");
            says(&a, "next", &["not a permission"]);
            let lint = a["next"].as_str().unwrap().contains("run its lint");
            assert_eq!(lint, ["none", "publish_only"].contains(&ci), "{what}: {a}");

            let head = self.commit(c.paths);
            let held = [
                ("docs", gate::docs_only(&self.worktree, &self.base, &head)),
                ("tests", gate::test_only(&self.worktree, &self.base, &head)),
                (
                    "lists",
                    gate::lists_only(&self.worktree, &self.base, &head).is_some(),
                ),
            ];
            for (kind, holds) in held {
                assert_eq!(holds, kind == c.gate, "{what}: the gate's {kind}");
            }
            if self.makibad.is_none() {
                continue;
            }
            let (went, notice) = self.push();
            assert_eq!(went, c.reason != "path", "{what}: {notice}");
            if let ("path", Some(p)) = (c.reason, c.path) {
                assert!(notice.contains("declares no acceptance test"), "{notice}");
                assert!(notice.contains(p), "{what}: {p} is not named: {notice}");
            }
        }
        self.fresh();
    }
}

/// The answer's text `field` holds each of `words`.
fn says(a: &Value, field: &str, words: &[&str]) {
    let text = a[field].as_str().unwrap_or_default();
    for w in words {
        assert!(text.contains(w), "{field} does not say {w:?}: {a}");
    }
}

/// One path of each file name form the rules listed.
const TEST_FORMS: [&str; 16] = [
    "__tests__/a.txt",
    "pkg/a_test.go",
    "pkg/test_a.py",
    "pkg/a_test.py",
    "spec/a_spec.rb",
    "test/a.cjs",
    "test/a.go",
    "test/a.js",
    "test/a.jsx",
    "test/a.mjs",
    "test/a.py",
    "test/a.rb",
    "test/a.ts",
    "tests/a.rs",
    "web/a.spec.ts",
    "web/a.test.js",
];

/// The cases of a repository whose CI runs on pull requests.
fn with_ci(o: &Org) {
    let documents = ["README.md", "docs/a.txt"];
    let mut both = TEST_FORMS.to_vec();
    both.extend(documents);
    let case = |what, paths, reason, path, gate| Case {
        what,
        paths,
        reason,
        path,
        gate,
    };
    o.agree(
        "pull_request",
        &[
            case("documents", &documents, "documents", None, "docs"),
            case("tests", &TEST_FORMS, "tests", None, "tests"),
            case("documents and tests", &both, "tests", None, "tests"),
            case(
                "code",
                &["README.md", "src/lib.rs", "tests/a.rs"],
                "path",
                Some("src/lib.rs"),
                "",
            ),
            case(
                "the first of two by name",
                &["src/lib.rs", "build.rs"],
                "path",
                Some("build.rs"),
                "",
            ),
            case(
                "manifests",
                &["Cargo.toml", "Cargo.lock"],
                "not_covered",
                Some("Cargo.lock"),
                "",
            ),
            case(
                "makiba's lists",
                &["README.md", ".makiba/trust-paths"],
                "lists",
                None,
                "lists",
            ),
            case(
                "another file under .github/",
                &[".github/x"],
                "not_covered",
                Some(".github/x"),
                "",
            ),
            case(
                "test setup under tests/",
                &["tests/a.rs", "tests/conftest.py"],
                "not_covered",
                Some("tests/conftest.py"),
                "",
            ),
            case(
                "test setup elsewhere",
                &["web/vitest.config.ts"],
                "path",
                Some("web/vitest.config.ts"),
                "",
            ),
            case(
                "code beside a workflow",
                &["src/lib.rs", CI_FILE],
                "path",
                Some("src/lib.rs"),
                "",
            ),
        ],
    );
}

/// A document whose name git prints in quotes.
const UNUSUAL: &str = "docs/caf\u{e9}.txt";

#[test]
fn with_ci_the_answer_is_what_the_push_does() {
    let mut o = org("ci", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    o.start();
    with_ci(&o);
    o.commit(&[UNUSUAL]);
    assert!(o.push().0, "a document with an unusual name goes");

    // No permission: the answer about documents lets no code go.
    o.fresh();
    assert_eq!(o.ask(&["README.md"])["test_commit"], json!(false));
    o.commit(&["README.md", "src/lib.rs"]);
    let (went, notice) = o.push();
    assert!(!went, "code goes on an answer about documents");
    assert!(notice.contains("declares no acceptance test"), "{notice}");
}

#[test]
fn with_ci_the_answer_says_whether_and_what_then() {
    let o = org("ciasked", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    with_ci(&o);

    // What the worker does then.
    let a = o.ask(&["src/lib.rs"]);
    says(
        &a,
        "next",
        &["Test first from step 1", "Refactor-Only line instead"],
    );
    assert!(a.get("mix").is_none(), "{a}");
    let a = o.ask(&["src/lib.rs", CI_FILE]);
    says(
        &a,
        "next",
        &["Report blocked", "src/lib.rs", CI_FILE, "goes first"],
    );
    let a = o.ask(&["src/lib.rs", ".makiba/trust-paths"]);
    says(
        &a,
        "next",
        &["closed to this change", ".makiba/trust-paths"],
    );
    let a = o.ask(&["Cargo.lock"]);
    says(
        &a,
        "next",
        &["Refactor-Only line instead", "report blocked"],
    );
    let a = o.ask(&[".github/x"]);
    says(&a, "next", &["closed to this change", "report blocked"]);
    let a = o.ask(&["-tests/old.rs"]);
    says(&a, "next", &["existing test", "yes you ask for"]);
    for p in TEST_FORMS {
        assert_eq!(o.ask(&[p])["reason"], json!("tests"), "{p}");
    }

    // The gate may read the name in quotes, so no more is said of it than that.
    let a = o.ask(&[UNUSUAL]);
    assert_eq!(a["reason"], json!("documents"), "{a}");
    assert_eq!(a["test_commit"], json!(false), "{a}");
    assert_eq!(a["path"], json!(UNUSUAL), "{a}");
    says(&a, "next", &["may not read the name", "done report"]);

    // Asking changes nothing.
    let head = git(&o.worktree, &["rev-parse", "HEAD"]);
    assert_eq!(head, o.base, "the call moved the branch");
    assert_eq!(git(&o.worktree, &["status", "--porcelain"]), "");
}

/// `push` sends a first document of `o`, whose run has no branch recorded: then the branch is the
/// one the push takes, `makiba/<task>`. The next change needs no new test commit.
fn at_origin(o: &Org, push: impl Fn(&Org)) {
    StateWriter::open(&o.state.join("state.db"))
        .unwrap()
        .conn()
        .execute("UPDATE runs SET branch = NULL", [])
        .unwrap();
    assert_eq!(o.ask(&["src/lib.rs"])["reason"], json!("path"));
    o.commit(&["README.md"]);
    push(o);
    let a = o.ask(&["src/lib.rs"]);
    assert_eq!(a["reason"], json!("at_origin"), "{a}");
    assert_eq!(a["test_commit"], json!(false), "{a}");
    assert_eq!(a["ci"], json!("pull_request"), "{a}");
    says(&a, "next", &["no new test commit", "never rebase"]);
}

#[test]
fn a_branch_at_origin_needs_no_new_test_commit() {
    let o = org("originasked", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    at_origin(&o, |o| {
        let to = format!("HEAD:refs/heads/makiba/{}", o.name);
        let origin = o.origin.to_string_lossy();
        git(&o.worktree, &["push", "-q", &origin, &to]);
    });
}

#[test]
fn a_branch_at_origin_is_pushed_again_with_no_test_commit() {
    let mut o = org("origin", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    o.start();
    at_origin(&o, |o| assert!(o.push().0));
    o.commit(&["src/lib.rs"]);
    assert!(o.push().0, "a second push goes");
}

/// The cases of a repository without CI, whose answers say `ci`.
fn without_ci(o: &Org, ci: &str) {
    let case = |what, paths, reason, path, gate| Case {
        what,
        paths,
        reason,
        path,
        gate,
    };
    let new = ".github/workflows/new.yml";
    let readme = ".github/workflows/readme.md";
    o.agree(
        ci,
        &[
            case("documents", &["README.md"], "documents", None, "docs"),
            case("tests", &["tests/a.rs"], "tests", None, "tests"),
            case("code", &["src/lib.rs"], "no_ci", None, ""),
            case(
                "a workflow",
                &["src/lib.rs", new],
                "changes_ci",
                Some(new),
                "",
            ),
            // The gate would take it for documents alone, but no longer for a base without CI.
            case(
                "a document among the workflows",
                &[readme],
                "changes_ci",
                Some(readme),
                "docs",
            ),
            case(
                "another service's file",
                &[".circleci/config.yml"],
                "no_ci",
                None,
                "",
            ),
        ],
    );
    let a = o.ask(&["src/lib.rs"]);
    says(
        &a,
        "next",
        &[
            "where one fits, goes with the change",
            "no commit carries Acceptance-Test",
            "your brief says the repository has CI",
            "how you tried",
        ],
    );
    assert!(a.get("mix").is_none(), "{a}");
    says(&o.ask(&[new]), "next", &["Report blocked", new]);
    // Where the brief says that there is CI, the mix is a mix.
    let a = o.ask(&["-tests/old.rs", "src/lib.rs"]);
    assert_eq!(a["reason"], json!("no_ci"), "{a}");
    assert_eq!(a["mix"]["tests"], json!(["tests/old.rs"]), "{a}");
    says(&a["mix"], "next", &["Where Test first holds", "Cut it"]);
}

#[test]
fn without_ci_the_answer_says_so_and_what_then() {
    without_ci(&org("nociasked", "acceptance", &[]), "none");
    let site = [(".github/workflows/site.yml", PUBLISHES)];
    without_ci(&org("publishasked", "acceptance", &site), "publish_only");
}

#[test]
fn without_ci_the_answer_is_what_the_push_does() {
    let mut o = org("noci", "acceptance", &[]);
    o.start();
    without_ci(&o, "none");
}

/// makibad's own push of a reported, reviewed first head asks for a test without CI too, and hands
/// the branch to the secretary, as the answer says.
#[test]
fn without_ci_makibads_own_push_hands_code_back_as_the_answer_says() {
    let mut o = org("ownpush", "acceptance", &[]);
    o.start();
    let a = o.ask(&["src/lib.rs"]);
    says(&a, "next", &["hand the branch to the secretary"]);
    let head = o.commit(&["src/lib.rs"]);
    let review = json!({"kind": "diff", "verdict": "passed", "head": head, "reader": "codex",
        "round": 1, "allowed": 3, "findings": {"blocker": 0, "major": 0, "minor": 0}});
    StateWriter::open(&o.state.join("state.db"))
        .unwrap()
        .conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, result_json)
             VALUES (?1, 'review', 'done', ?2)",
            params![
                worker_agent_id(&o.name),
                json!({"result": review}).to_string()
            ],
        )
        .unwrap();
    let r = o.door.handle(
        Some(&o.worker),
        "report",
        json!({"state": "done", "task": o.name, "text": format!("committed {head}."),
               "lessons": "Lessons: none matched"}),
        None,
        true,
    );
    assert!(r.is_ok(), "report: {r:?}");
    let why = until("makibad's own push", || {
        o.conn()
            .query_row(
                "SELECT COALESCE(json_extract(result_json, '$.skipped'), status) FROM commands
                 WHERE verb = 'push' AND actor = 'makibad' AND status != 'accepted'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .unwrap_or(None)
    });
    assert!(why.contains("declares no acceptance test"), "{why}");
    assert_eq!(o.at_origin(), None);
}

#[test]
fn a_base_whose_workflows_only_publish_is_pushed_to_as_one_without_ci() {
    let mut o = org(
        "publish",
        "acceptance",
        &[(".github/workflows/site.yml", PUBLISHES)],
    );
    o.start();
    without_ci(&o, "publish_only");
}

/// makibad reads only some spellings of the trigger and no other service's file: it says so, and
/// the worker looks.
fn ci_not_seen(o: &mut Org) {
    let code = |what| Case {
        what,
        paths: &["src/lib.rs"],
        reason: "no_pull_request_ci",
        path: None,
        gate: "",
    };
    let documents = Case {
        what: "documents",
        paths: &["README.md"],
        reason: "documents",
        path: None,
        gate: "docs",
    };
    o.agree("no_pull_request", &[code("another trigger"), documents]);
    let a = o.ask(&["src/lib.rs"]);
    says(&a, "why", &["plain spellings"]);
    says(
        &a,
        "next",
        &[
            "Read the CI files yourself",
            "Test first from step 1",
            "report blocked before your first commit",
        ],
    );
    o.move_base(&[(CI_FILE, Some("on: {pull_request: {}}\njobs: {}\n"))]);
    o.agree("no_pull_request", &[code("a spelling not read")]);
    o.move_base(&[(CI_FILE, None), (".gitlab-ci.yml", Some("a: 1\n"))]);
    o.agree("no_pull_request", &[code("another service")]);
}

const ON_PUSH: &str = "on: push\njobs: {}\n";

#[test]
fn ci_not_seen_to_run_on_pull_requests_is_left_to_the_worker() {
    ci_not_seen(&mut org("noprasked", "acceptance", &[(CI_FILE, ON_PUSH)]));
}

#[test]
fn ci_not_seen_to_run_on_pull_requests_holds_no_push() {
    let mut o = org("nopr", "acceptance", &[(CI_FILE, ON_PUSH)]);
    o.start();
    ci_not_seen(&mut o);
}

#[test]
fn every_row_of_the_class_table_is_answered_as_the_gate_classes_it() {
    let o = org("table", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/test_classes.tsv");
    let text = std::fs::read_to_string(file).unwrap();
    let rows: Vec<Vec<&str>> = text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .skip(1)
        .map(|l| l.split('\t').collect())
        .collect();
    assert!(rows.len() >= 30, "the table holds {} rows", rows.len());
    let mut wrong = Vec::new();
    for row in rows {
        let (path, class, test) = (row[0], row[1], row[2]);
        let a = o.ask(&[path]);
        if (a["reason"] == json!("tests")) != (test == "yes" && class != "setup") {
            wrong.push(format!("{path} ({class}): {a}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn edited_tests_beside_other_files_are_named() {
    let mut o = org("mix", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    let a = o.ask(&["-tests/old.rs", "src/lib.rs"]);
    assert_eq!(a["reason"], json!("path"), "{a}");
    assert_eq!(a["mix"]["tests"], json!(["tests/old.rs"]), "{a}");
    says(
        &a["mix"],
        "next",
        &[
            "only in comments",
            "cannot be pushed as one",
            "Cut it",
            "this task builds the tests",
            "later Refactor-Only change",
            "report blocked with the design",
            "that slice's Issue text",
            "edits_tests",
        ],
    );
    let a = o.ask(&["src/lib.rs", "tests/new.rs"]);
    assert!(a.get("mix").is_none(), "a new test is no edited one: {a}");
    let a = o.ask(&["-tests/old.rs", "README.md"]);
    assert!(a.get("mix").is_none(), "no source file: {a}");

    // What stops the cut is named.
    let a = o.ask(&["-tests/old.rs", "src/lib.rs", "tests/conftest.py"]);
    assert_eq!(a["mix"]["setup"], json!(["tests/conftest.py"]), "{a}");
    says(
        &a["mix"],
        "next",
        &["No cut", "report blocked", "tests/conftest.py"],
    );
    let list = ".makiba/trust-paths";
    let a = o.ask(&["-tests/old.rs", "src/lib.rs", list]);
    assert_eq!(a["mix"]["closed"], json!([list]), "{a}");
    says(&a["mix"], "next", &["No cut", "report blocked", list]);

    // The branch began before the base lost the test: it is still an existing one.
    o.move_base(&[("tests/old.rs", None)]);
    let a = o.ask(&["tests/old.rs", "src/lib.rs"]);
    assert_eq!(a["base"], json!(o.base), "{a}");
    assert_eq!(a["mix"]["tests"], json!(["tests/old.rs"]), "{a}");

    // And one the base gained after that, once the branch has taken it in.
    o.move_base(&[("tests/other.rs", Some("#[test]\nfn other() {}\n"))]);
    o.fresh();
    let a = o.ask(&["-tests/other.rs", "src/lib.rs"]);
    assert_eq!(a["mix"]["tests"], json!(["tests/other.rs"]), "{a}");

    let o = org("mixhuman", "human", &[(CI_FILE, ON_PULL_REQUEST)]);
    let a = o.ask(&["-tests/old.rs", "src/lib.rs"]);
    assert_eq!(a["reason"], json!("path"), "{a}");
    assert!(a.get("mix").is_none(), "under human: {a}");
}

#[test]
fn the_push_holds_edited_tests_beside_code() {
    let mut o = org("mixpushed", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    o.start();
    let paths = ["-tests/old.rs", "src/lib.rs"];
    assert_eq!(o.ask(&paths)["mix"]["tests"], json!(["tests/old.rs"]));
    o.commit(&paths);
    let (went, notice) = o.push();
    assert!(!went, "the push lets the mix go");
    assert!(notice.contains("declares no acceptance test"), "{notice}");
}

#[test]
fn what_cannot_be_judged_gets_no_answer() {
    let o = org("refusals", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    let ask = |key: &str, task: &str| o.ask_as(key, task, &["src/lib.rs"]).unwrap_err().kind;
    assert_eq!(ask(&o.worker, "another"), ErrorKind::Denied);
    assert_eq!(ask(&o.secretary, &o.name), ErrorKind::Denied);
    for path in [
        ".makiba-keep/a.md",
        "../a.md",
        "/a.md",
        ".git/config",
        "docs/",
        "",
        // A folder: it would be judged as a file of that name.
        "src",
    ] {
        let (kind, why) = o.refused(&["README.md", path]);
        assert_eq!(kind, ErrorKind::Usage, "{path:?}: {why}");
    }
    assert_eq!(o.refused(&[]).0, ErrorKind::Usage);
    let many: Vec<String> = (0..1001).map(|n| format!("docs/{n}.md")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let (kind, why) = o.refused(&many);
    assert_eq!(kind, ErrorKind::Usage, "{why}");
    assert!(why.contains("report blocked"), "{why}");
    assert_eq!(o.ask(&many[1..])["reason"], json!("documents"));

    // An origin that cannot be read gives no answer, though the push would let the change go.
    let away = o.origin.with_extension("away");
    std::fs::rename(&o.origin, &away).unwrap();
    let (kind, why) = o.refused(&["src/lib.rs"]);
    assert_eq!(kind, ErrorKind::Unavailable, "{why}");
    assert!(why.contains("origin cannot be read"), "{why}");
    assert!(why.contains("call it again"), "{why}");
    std::fs::rename(&away, &o.origin).unwrap();
    assert_eq!(o.ask(&["src/lib.rs"])["reason"], json!("path"));
}

/// While origin stalls a task has one read under way: a further call starts none.
#[test]
fn a_stalled_origin_is_read_once_at_a_time() {
    let o = org("stalled", "acceptance", &[(CI_FILE, ON_PULL_REQUEST)]);
    let (reads, go) = (o.state.join("reads"), o.state.join("go"));
    let ssh = o.state.join("ssh");
    common::exe::write(
        &ssh,
        format!(
            "#!/bin/sh\necho read >> '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\nexit 1\n",
            reads.display(),
            go.display()
        ),
    );
    let was = o.origin.to_string_lossy().into_owned();
    let ssh = ssh.to_string_lossy();
    git(&o.clone, &["config", "core.sshCommand", &ssh]);
    let url = "ssh://origin.example.com/p";
    git(&o.clone, &["remote", "set-url", "origin", url]);
    std::thread::scope(|s| {
        let first = s.spawn(|| o.refused(&["src/lib.rs"]));
        until("the first read", || reads.exists().then_some(()));
        let (kind, why) = o.refused(&["src/lib.rs"]);
        std::fs::write(&go, "").unwrap();
        assert_eq!(kind, ErrorKind::Unavailable, "{why}");
        assert!(why.contains("an earlier call"), "{why}");
        let (kind, why) = first.join().unwrap();
        assert_eq!(kind, ErrorKind::Unavailable, "{why}");
    });
    assert_eq!(std::fs::read_to_string(&reads).unwrap(), "read\n");
    git(&o.clone, &["remote", "set-url", "origin", &was]);
    assert_eq!(o.ask(&["src/lib.rs"])["reason"], json!("path"));
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_rules_ask_makibad_and_hold_no_list_of_their_own() {
    root();
    agents::write_rules(agents::Role::Worker).unwrap();
    let file = agents::rules_path(agents::Role::Worker);
    let rules = flat(&std::fs::read_to_string(file).unwrap());
    for phrase in [
        "call `test_first` with every path your change adds, edits or removes, and again when they change",
        "your done report gives its `reason` and `ci`",
        "It is an answer, not a permission",
        "a change that alters no behaviour and nothing under `.github/` or `.makiba/`",
        "`Refactor-Only: <what is restructured and why behaviour is unchanged>`",
        "has no CI (`test_first` says so)",
    ] {
        assert!(rules.contains(phrase), "the rules do not say {phrase:?}");
    }
    for gone in [
        "of only Markdown",
        "`__tests__`",
        "`*_spec.rb`",
        "leaves the test setup alone",
        "a branch already at origin",
        "`workflow_dispatch`",
        "has no CI that runs on pull requests",
        "beside comment-only edits",
    ] {
        assert!(!rules.contains(gone), "the rules still say {gone:?}");
    }
}

/// The secretary's stop line lets through what the worker is told lands by the person's entry.
#[test]
fn the_secretary_is_told_of_a_change_of_lists_alone() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md");
    let skill = flat(&std::fs::read_to_string(file).unwrap());
    let line = "or, under `acceptance`, it changes only makiba's own lists, with or without \
                documents (your merge request then makes the person's entry)";
    assert!(skill.contains(line), "the skill does not say {line:?}");
}
