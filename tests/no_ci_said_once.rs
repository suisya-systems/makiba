//! Issue 1537: a repository where no CI is found is told once, in the person's language, how
//! makiba checks it there: by `makiba setup` while no project names it, else by the notice of the
//! first registration, which the secretary passes on.
//!
//! `setup` runs in this process: the door with the person's key, and a stand-in `gh` that answers
//! each `api` path from a file. The registration is `makibad`'s, a child process on the stand-in
//! base, whose repositories are bare ones that `MAKIBA_GIT_URL` points at; the test waits for the
//! rows of its `project` commands, and the time limit only stops a hang.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const EN: &str = "makiba found no CI in this repository, so each change waits for your yes. A second reader reads each change to code; a change to documents only need not be read. A code change no reader passed comes to you with a warning, or under the merge mode acceptance you merge it on GitHub yourself. You can ask makiba to add CI.";
const JA: &str = "\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{306b}\u{306f} CI \u{304c}\u{898b}\u{3064}\u{304b}\u{308a}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\u{3002}\u{5909}\u{66f4}\u{306f}\u{6bce}\u{56de}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{3066}\u{304b}\u{3089}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{5225}\u{306e} AI \u{304c}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{3059}\u{304c}\u{3001}\u{6587}\u{66f8}\u{3060}\u{3051}\u{306e}\u{5909}\u{66f4}\u{306b}\u{306f}\u{3001}\u{3053}\u{306e}\u{78ba}\u{8a8d}\u{306f}\u{5fc5}\u{9808}\u{3067}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{78ba}\u{8a8d}\u{3092}\u{901a}\u{3063}\u{3066}\u{3044}\u{306a}\u{3044}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{3001}\u{8b66}\u{544a}\u{3092}\u{4ed8}\u{3051}\u{3066}\u{3042}\u{306a}\u{305f}\u{306b}\u{5c4a}\u{304d}\u{307e}\u{3059}\u{3002}\u{30de}\u{30fc}\u{30b8}\u{627f}\u{8a8d}\u{30e2}\u{30fc}\u{30c9}\u{304c} acceptance \u{306a}\u{3089}\u{3001}GitHub \u{3067}\u{3042}\u{306a}\u{305f}\u{304c}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}CI \u{306e}\u{8ffd}\u{52a0}\u{306f} makiba \u{306b}\u{983c}\u{3081}\u{307e}\u{3059}\u{3002}";
const NONE: &str = "- CI workflows: none";
const PASSED_ONLY: &str = "- CI workflows: none. makibad merges only a head whose CI passed";
const PROTECTION: &str = "repos_acme_shop_branches_main_protection_required_status_checks";

/// The goals folder of every case.
fn goals() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before this file's tests read it.
        unsafe { std::env::set_var("MAKIBA_GOALS_DIR", dir.path()) };
        dir
    });
}

fn set(door: &Door, person: &str, key: &str, value: &str) {
    let args = json!({"action": "set", "key": key, "value": value});
    let r = door.handle(Some(person), "config", args, None, false);
    assert!(r.is_ok(), "config set {key}: {r:?}");
}

/// The repository `acme/shop` on main as GitHub answers for it, and an organization in `dir`.
struct Shop {
    tmp: tempfile::TempDir,
    door: Door,
    person: String,
    gh: PathBuf,
    answers: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Shop {
    /// No ruleset, no branch protection, and the files `paths`.
    fn new(lang: &str, paths: &[&str]) -> Shop {
        goals();
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        set(&door, &person, "conversation_language", lang);
        let ghdir = common::exe::private_folder("no-ci-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f.err\" ]; then cat \"$f.err\" >&2; exit 1; fi\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
            answers = answers.display()
        );
        common::exe::write(&gh, script);
        let tree: Vec<Value> = paths
            .iter()
            .map(|p| json!({"path": p, "type": "blob"}))
            .collect();
        let write = |name: &str, body: String| std::fs::write(answers.join(name), body).unwrap();
        write("repos_acme_shop", r#"{"default_branch": "main"}"#.into());
        write(
            "repos_acme_shop_git_trees_main_recursive_1",
            json!({"truncated": false, "tree": tree}).to_string(),
        );
        write("repos_acme_shop_rules_branches_main", "[]\n".into());
        write(
            &format!("{PROTECTION}.err"),
            "gh: Branch not protected (HTTP 404)\n".into(),
        );
        Shop {
            tmp,
            door,
            person,
            gh,
            answers,
            _ghdir: ghdir,
        }
    }

    fn db(&self) -> StateWriter {
        StateWriter::open(&self.tmp.path().join("state.db")).unwrap()
    }

    /// `makiba setup acme/shop`, answered `answer`; what it printed.
    fn setup(&self, answer: &str) -> String {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(format!("{answer}\n").into_bytes());
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run("acme/shop", None, &gh, &mut door, &mut input, &mut out);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(r, Ok(()), "{out}");
        out
    }
}

#[track_caller]
fn lines_of(out: &str, line: &str) -> usize {
    out.lines().filter(|l| *l == line).count()
}

#[test]
fn setup_says_it_once_in_the_persons_language() {
    for (lang, words, other) in [("en", EN, JA), ("ja", JA, EN)] {
        let out = Shop::new(lang, &["README.md"]).setup("n");
        assert_eq!(lines_of(&out, &format!("- {words}")), 1, "{out}");
        assert_eq!(out.matches(words).count(), 1, "{out}");
        assert!(!out.contains(other), "{out}");
        assert_eq!(lines_of(&out, NONE), 1, "{out}");
        assert_eq!(
            lines_of(
                &out,
                "- required checks of main: none (branch protection: not set; rulesets: none)"
            ),
            1,
            "{out}"
        );
        assert!(!out.contains("merge each pull request yourself"), "{out}");
        assert!(!out.contains("merges only a head whose CI passed"), "{out}");
    }
}

#[test]
fn setup_does_not_say_it_for_a_registered_repository() {
    let shop = Shop::new("en", &["README.md"]);
    shop.db()
        .ensure_project("shop", None, Some("https://github.com/acme/shop"))
        .unwrap();
    let out = shop.setup("n");
    assert_eq!(lines_of(&out, NONE), 1, "{out}");
    assert!(!out.contains(EN), "{out}");
}

#[test]
fn setup_does_not_say_it_where_ci_shows() {
    for file in [".gitlab-ci.yml", ".circleci/config.yml"] {
        let out = Shop::new("en", &[file]).setup("n");
        assert_eq!(lines_of(&out, PASSED_ONLY), 1, "{out}");
        assert!(!out.contains(EN), "{out}");
    }
    let shop = Shop::new("en", &["README.md"]);
    std::fs::remove_file(shop.answers.join(format!("{PROTECTION}.err"))).unwrap();
    std::fs::write(shop.answers.join(PROTECTION), r#"{"contexts": ["tests"]}"#).unwrap();
    let out = shop.setup("n");
    assert_eq!(lines_of(&out, PASSED_ONLY), 1, "{out}");
    assert!(!out.contains(EN), "{out}");
}

/// The `project` that `setup` applies says that the person has been told.
#[test]
fn setups_registration_carries_that_it_was_said() {
    let shop = Shop::new("en", &["README.md"]);
    let out = shop.setup("y");
    let told: i64 = shop
        .db()
        .conn()
        .query_row(
            "SELECT count(*) FROM commands
             WHERE verb = 'project' AND json_extract(args_json, '$.ci_reported') = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(told, 1, "{out}");
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The bare repository `acme/<name>` under `root/remote`, with the one file `file` on main.
fn remote(root: &Path, name: &str, file: &str) {
    let work = root.join(format!("work-{name}"));
    std::fs::create_dir_all(work.join(file).parent().unwrap()).unwrap();
    std::fs::write(work.join(file), "one\n").unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", file]);
    git(&work, &["commit", "-q", "-m", "one"]);
    let bare = root.join(format!("remote/acme/{name}.git"));
    git(
        root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
}

/// The person's `project` commands, recorded while `makibad` does not run, with a key of this
/// moment (a start of `makibad` replaces the person key).
fn ask(root: &Path, requests: &[Value]) {
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    for args in requests {
        let r = door.handle(Some(&person), "project", args.clone(), None, false);
        assert!(r.is_ok(), "project {args}: {r:?}");
    }
}

/// Run `makibad` until no `project` command is left to carry out, then stop it.
fn carry_out(root: &Path) {
    let log = root.join("makibad.stderr");
    let mut c = makibad::daemon(root);
    c.env("HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("MAKIBA_STATE_DIR", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("MAKIBA_SHARE_DIR", root.join("share"))
        .env("MAKIBA_PERSON_KEY", root.join("elsewhere/person.key"))
        .env("MAKIBA_DOCS_DIR", root.join("docs"))
        .env("MAKIBA_WORKERS_DIR", root.join("workers"))
        .env("MAKIBA_REPOS_DIR", root.join("repos"))
        .env(
            "MAKIBA_GIT_URL",
            format!("file://{}", root.join("remote").display()),
        )
        .env("MAKIBA_GH", "/bin/false")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_BASE", "stub");
    for v in [
        "MAKIBA_FAKE_AGENT",
        "MAKIBA_LAUNCH_AGENT",
        "MAKIBA_SECRETARY",
        "MAKIBA_SECRETARY_REMOTE_CONTROL",
    ] {
        c.env_remove(v);
    }
    let mut daemon = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let db = Connection::open_with_flags(
        root.join("state/state.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(120);
    let left = loop {
        let left: i64 = db
            .query_row(
                "SELECT count(*) FROM commands WHERE verb = 'project' AND status = 'accepted'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(-1);
        let ended = daemon.try_wait().unwrap().is_some();
        if left == 0 || ended || Instant::now() >= until {
            break left;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = daemon.kill();
    let _ = daemon.wait();
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(left, 0, "the fetches did not finish: {said}");
}

/// The notices of the registration of `slug`, oldest first.
fn notices(root: &Path, slug: &str) -> Vec<String> {
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let mut st = w
        .conn()
        .prepare("SELECT body FROM messages WHERE body LIKE ?1 ORDER BY id")
        .unwrap();
    st.query_map([format!("Project {slug} (%")], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn the_first_registration_tells_the_secretary_the_words_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "home", "remote/acme"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    remote(&root, "bare", "README");
    remote(&root, "told", "README");
    remote(&root, "built", ".github/workflows/ci.yml");
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    set(&door, &person, "conversation_language", "ja");
    drop(door);

    ask(
        &root,
        &[
            json!({"slug": "bare", "repo": "acme/bare"}),
            json!({"slug": "told", "repo": "acme/told", "ci_reported": true}),
            json!({"slug": "built", "repo": "acme/built"}),
        ],
    );
    carry_out(&root);
    for slug in ["bare", "told", "built"] {
        let all = notices(&root, slug);
        assert_eq!(all.len(), 1, "{slug}: {all:?}");
        assert!(all[0].contains("is cloned"), "{slug}: {all:?}");
        assert_eq!(
            all[0].matches(JA).count(),
            usize::from(slug == "bare"),
            "{slug}: {all:?}"
        );
        assert!(!all[0].contains(EN), "{slug}: {all:?}");
    }

    // Fetched again, it is not the first registration.
    ask(&root, &[json!({"slug": "bare", "repo": "acme/bare"})]);
    carry_out(&root);
    let all = notices(&root, "bare");
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(all[1].contains("is fetched"), "{all:?}");
    assert!(!all[1].contains(JA), "{all:?}");
}
