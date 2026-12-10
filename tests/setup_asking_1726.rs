//! Issue 1726: `makiba setup` asks once, in the person's language, how much they want to be asked,
//! and sets the project's `merge_approval_mode` and `phase` by the answer; only an answer typed
//! there sets them, and a project whose choice is recorded is not asked again.
//!
//! `setup` runs in this process: the door with the person's key, and a stand-in `gh` that answers
//! each `api` path from a file. The registration is `makibad`'s, a child process on the stand-in
//! base, whose repository is a bare one that `MAKIBA_GIT_URL` points at; the test waits for the
//! rows of its `project` commands, and the time limit only stops a hang.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::setup;
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use makiba::words::Words;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TRUST: &str = ".github/trust-paths";
const LINK: &str = "https://github.com/acme/shop/new/main?filename=.github%2Ftrust-paths&value=%23";

struct Shop {
    tmp: tempfile::TempDir,
    door: Door,
    person: String,
    gh: PathBuf,
    _ghdir: tempfile::TempDir,
}

impl Shop {
    /// The repository `acme/shop` on main with the files `paths`.
    fn new(lang: &str, paths: &[&str]) -> Shop {
        Shop::listed(lang, paths, false)
    }

    fn listed(lang: &str, paths: &[&str], truncated: bool) -> Shop {
        let tmp = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let ghdir = common::exe::private_folder("asking-gh");
        let answers = ghdir.path().join("answers");
        std::fs::create_dir(&answers).unwrap();
        let gh = ghdir.path().join("gh");
        let script = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nf='{answers}'/$(printf %s \"$last\" | tr '/?=&%' '_____')\nif [ -f \"$f\" ]; then cat \"$f\"; exit 0; fi\necho 'gh: Branch not protected (HTTP 404)' >&2\nexit 1\n",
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
            json!({"truncated": truncated, "tree": tree}).to_string(),
        );
        // Both history rules active, so that setup proposes no ruleset (Issue 1868).
        write(
            "repos_acme_shop_rules_branches_main",
            "[{\"type\": \"deletion\"}, {\"type\": \"non_fast_forward\"}]\n".into(),
        );
        let shop = Shop {
            tmp,
            door,
            person,
            gh,
            _ghdir: ghdir,
        };
        shop.set("conversation_language", lang, None);
        shop
    }

    /// The same, registered as project `shop` with nothing left to propose.
    fn registered(lang: &str, paths: &[&str]) -> Shop {
        let shop = Shop::new(lang, paths);
        shop.set("allowed_repo_owners", "acme", None);
        shop.db()
            .ensure_project("shop", None, Some("https://github.com/acme/shop"))
            .unwrap();
        shop
    }

    fn db(&self) -> StateWriter {
        StateWriter::open(&self.tmp.path().join("state.db")).unwrap()
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        let r = self
            .door
            .handle(Some(&self.person), "config", args, None, false);
        assert!(r.is_ok(), "config set {key}: {r:?}");
    }

    /// `makiba setup acme/shop`, the terminal being `typed`; what it printed.
    fn setup(&self, typed: &str) -> String {
        let mut door = |verb: &str, args: Value| {
            self.door
                .handle(Some(&self.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let (r, out) = self.run(&mut door, &mut input);
        assert_eq!(r, Ok(()), "{out}");
        out
    }

    fn run(
        &self,
        door: &mut dyn FnMut(&str, Value) -> Result<Value, setup::Failure>,
        input: &mut dyn std::io::BufRead,
    ) -> (Result<(), setup::Failure>, String) {
        let mut out = Vec::new();
        let gh = self.gh.display().to_string();
        let r = setup::run("acme/shop", None, &gh, door, input, &mut out);
        (r, String::from_utf8(out).unwrap())
    }

    fn settings(&self) -> Value {
        settings(&self.db(), "shop")
    }
}

/// The project's two settings as they are stored, null when never set.
fn settings(w: &StateWriter, project: &str) -> Value {
    let get = |key: &str| -> Option<String> {
        w.conn()
            .query_row(
                "SELECT max(value) FROM (SELECT json_extract(payload_json, '$.value') AS value
                 FROM events WHERE kind = 'config_set'
                   AND json_extract(payload_json, '$.project') = ?1
                   AND json_extract(payload_json, '$.key') = ?2
                 ORDER BY id DESC LIMIT 1)",
                [project, key],
                |r| r.get(0),
            )
            .unwrap()
    };
    json!([get("merge_approval_mode"), get("phase")])
}

fn question(lang: &str) -> String {
    let q = Words::new(lang).get("asking.question");
    assert_ne!(q, "asking.question", "no words in {lang}");
    q
}

#[test]
fn it_asks_in_the_persons_language_and_sets_what_the_answer_stands_for() {
    for (typed, mode, phase) in [
        ("1", "human", "stable"),
        ("2", "acceptance", "stable"),
        ("3", "acceptance", "early"),
    ] {
        for (lang, other) in [("en", "ja"), ("ja", "en")] {
            let shop = Shop::registered(lang, &["README.md"]);
            let out = shop.setup(&format!("{typed}\n"));
            assert_eq!(out.matches(&question(lang)).count(), 1, "{out}");
            assert!(!out.contains(&question(other)), "{out}");
            for (n, name) in ["every", "flagged", "fewest"].iter().enumerate() {
                let key = format!("asking.{name}");
                let line = format!("{}. {}", n + 1, Words::new(lang).get(&key));
                assert!(!line.contains(&key), "no words for {key}");
                assert!(out.lines().any(|l| l == line), "missing {line:?} in {out}");
            }
            assert_eq!(shop.settings(), json!([mode, phase]), "{typed}: {out}");
            // Recorded: not asked again.
            let again = shop.setup("1\n");
            assert!(!again.contains(&question(lang)), "{again}");
            assert_eq!(shop.settings(), json!([mode, phase]), "{again}");
        }
    }
}

#[test]
fn no_other_answer_sets_anything_and_the_next_setup_asks_again() {
    let shop = Shop::registered("en", &["README.md"]);
    for typed in ["", "\n", "y\n", "0\n", "4\n", "1 2\n", "fewest\n"] {
        let out = shop.setup(typed);
        assert_eq!(out.matches(&question("en")).count(), 1, "{typed:?}: {out}");
        assert_eq!(shop.settings(), json!([null, null]), "{typed:?}: {out}");
    }
}

#[test]
fn a_choice_made_with_config_set_is_recorded_too() {
    let shop = Shop::registered("en", &["README.md"]);
    shop.set("merge_approval_mode", "human", Some("shop"));
    let out = shop.setup("3\n");
    assert!(!out.contains(&question("en")), "{out}");
    assert_eq!(shop.settings(), json!(["human", null]));
}

#[test]
fn a_proposal_answered_no_is_not_asked_about() {
    let shop = Shop::new("en", &["README.md"]);
    let out = shop.setup("n\n3\n");
    assert!(!out.contains(&question("en")), "{out}");
    assert_eq!(shop.settings(), json!([null, null]));
}

/// A project not yet registered has nothing set on its name: its registration carries the answer.
#[test]
fn a_new_project_carries_the_answer_with_its_registration() {
    for (typed, want) in [("y\n2\n", json!("flagged")), ("y\n", Value::Null)] {
        let shop = Shop::new("en", &["README.md"]);
        let out = shop.setup(typed);
        assert_eq!(out.matches(&question("en")).count(), 1, "{out}");
        assert!(out.find("[y/N]") < out.find(&question("en")), "{out}");
        assert_eq!(shop.settings(), json!([null, null]), "{out}");
        let args: String = shop
            .db()
            .conn()
            .query_row(
                "SELECT args_json FROM commands WHERE verb = 'project' AND status = 'accepted'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let args: Value = serde_json::from_str(&args).unwrap();
        assert_eq!(args["asking"], want, "{args}");
        assert_eq!(args["read"].is_i64(), want.is_string(), "{args}");
    }
}

/// Where a choice needs the trust list and the repository has none, no page to add it by hand is
/// printed any more: the pull request `makiba setup` offers adds it (Issue 1869).
#[test]
fn a_choice_that_needs_the_trust_list_says_how_to_add_it() {
    for (typed, paths, shown) in [
        ("1\n", &["README.md"][..], false),
        ("2\n", &["README.md"], false),
        ("3\n", &["README.md"], false),
        ("\n", &["README.md"], false),
        ("3\n", &["README.md", TRUST], false),
    ] {
        let out = Shop::registered("en", paths).setup(typed);
        assert_eq!(
            out.matches(&question("en")).count(),
            1,
            "{typed:?} {paths:?}: {out}"
        );
        assert_eq!(out.contains(LINK), shown, "{typed:?} {paths:?}: {out}");
    }
}

/// A file list cut short does not show that the trust list is missing.
#[test]
fn a_file_list_cut_short_offers_no_trust_list() {
    let shop = Shop::listed("en", &["README.md"], true);
    let out = shop.setup("y\n3\n");
    assert_eq!(out.matches(&question("en")).count(), 1, "{out}");
    assert!(!out.contains(LINK), "{out}");
}

/// A terminal that, when first read, has the door set `key` of the project, then answers.
struct Meddle<'a> {
    shop: &'a Shop,
    key: &'a str,
    value: &'a str,
    answer: &'static [u8],
}

impl std::io::Read for Meddle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.answer.is_empty() {
            return Ok(0);
        }
        self.shop.set(self.key, self.value, Some("shop"));
        let n = self.answer.len();
        buf[..n].copy_from_slice(self.answer);
        self.answer = b"";
        Ok(n)
    }
}

/// What is set while the question stands is not replaced by its answer.
#[test]
fn a_setting_made_while_it_asks_is_kept() {
    for (key, value, want) in [
        ("merge_approval_mode", "human", json!(["human", null])),
        ("phase", "early", json!([null, "early"])),
    ] {
        let shop = Shop::registered("en", &["README.md"]);
        let meddle = Meddle {
            shop: &shop,
            key,
            value,
            answer: b"2\n",
        };
        let mut door = |verb: &str, args: Value| {
            shop.door
                .handle(Some(&shop.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))
        };
        let (r, out) = shop.run(&mut door, &mut std::io::BufReader::new(meddle));
        assert!(
            matches!(r, Err((makiba::spec::ErrorKind::Conflict, _))),
            "{r:?}: {out}"
        );
        assert_eq!(shop.settings(), want, "{out}");
    }
}

/// The door of a `makibad` from before this answers a proposal with its number alone: the answer
/// would be lost there, so it is not asked for.
#[test]
fn an_older_makibad_is_given_no_answer() {
    let shop = Shop::registered("en", &["README.md"]);
    for older in [true, false] {
        let mut door = |verb: &str, args: Value| {
            let proposes = args["action"] == json!("propose");
            let answer = shop
                .door
                .handle(Some(&shop.person), verb, args, None, false)
                .map_err(|e| (e.kind, e.message))?;
            Ok(if older && proposes {
                json!({"read": answer["read"]})
            } else {
                answer
            })
        };
        let (r, out) = shop.run(&mut door, &mut std::io::Cursor::new(b"2\n".to_vec()));
        assert_eq!(r, Ok(()), "{out}");
        assert_eq!(out.contains(&question("en")), !older, "{out}");
        let want = if older {
            json!([null, null])
        } else {
            json!(["acceptance", "stable"])
        };
        assert_eq!(shop.settings(), want, "{out}");
    }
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

/// The bare repository `acme/<name>` under `root/remote`, with one file on main.
fn remote(root: &Path, name: &str) {
    let work = root.join(format!("work-{name}"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("README"), "one\n").unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "README"]);
    git(&work, &["commit", "-q", "-m", "one"]);
    let bare = root.join(format!("remote/acme/{name}.git"));
    git(
        root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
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

/// The registration sets the person's answer once the project is there, also when a later request
/// fetches what failed first: never before, and never by what the secretary's request holds.
#[test]
fn the_registration_sets_the_persons_answer_and_nobody_elses() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for d in ["state", "home", "remote/acme"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    remote(&root, "mine");
    remote(&root, "theirs");
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let owners = json!({"action": "set", "key": "allowed_repo_owners", "value": "acme"});
    let r = door.handle(Some(&person), "config", owners, None, false);
    assert!(r.is_ok(), "{r:?}");
    for (name, key) in [
        ("mine", &person),
        ("gone", &person),
        ("lost", &person),
        ("theirs", &secretary),
    ] {
        let level = if name == "gone" { "every" } else { "fewest" };
        let args = json!({"slug": name, "repo": format!("acme/{name}"), "asking": level});
        let r = door.handle(Some(key), "project", args, None, false);
        assert!(r.is_ok(), "project {name}: {r:?}");
    }
    drop(door);
    carry_out(&root);
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    assert_eq!(settings(&w, "gone"), json!([null, null]));
    drop(w);

    // The person sets a phase meanwhile. Then both again, by the secretary: the person's answer is
    // for this repository alone, and the later phase stays.
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    let phase = json!({"action": "set", "key": "phase", "value": "early", "project": "gone"});
    let r = door.handle(Some(&person), "config", phase, None, false);
    assert!(r.is_ok(), "{r:?}");
    drop(door);
    remote(&root, "gone");
    remote(&root, "other");
    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
    for (slug, name) in [("gone", "gone"), ("lost", "other")] {
        let args = json!({"slug": slug, "repo": format!("acme/{name}"), "asking": "fewest"});
        let r = door.handle(Some(&secretary), "project", args, None, false);
        assert!(r.is_ok(), "project {slug}: {r:?}");
    }
    drop(door);
    carry_out(&root);

    let w = StateWriter::open(&root.join("state/state.db")).unwrap();
    let active: i64 = w
        .conn()
        .query_row(
            "SELECT count(*) FROM projects WHERE slug IN ('mine', 'theirs', 'gone', 'lost')
               AND origin_url IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active, 4);
    assert_eq!(settings(&w, "mine"), json!(["acceptance", "early"]));
    assert_eq!(settings(&w, "gone"), json!(["human", "early"]));
    assert_eq!(settings(&w, "lost"), json!([null, null]));
    assert_eq!(settings(&w, "theirs"), json!([null, null]));
}
