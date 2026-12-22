//! Issue 2663: a launch's temporary folder is short enough for the commands of its agent program to
//! use it. Where `<state>/tmp/<id>` is too long a path, the launch gets a short folder of its own
//! in a short root, `<state>/tmp/<id>` is a link to it, and every launch is closed to what others
//! keep there. With no short place the launch is refused: none gets the shared folder.
//!
//! `makiba daemon` runs here on the stand-in base with the `fake` agent, whose limit
//! `MAKIBA_FAKE_TMP_MAX` gives, and `MAKIBA_SHORT_TMP` names a root in a scratch folder. Nothing
//! here says how macOS or Claude Code behave: `scripts/probes/agent-sandbox-reach.py` does.
// source-scan: no, it lists only scratch folders of its own

mod common;

use common::makibad;
use makiba::agents::read_scope::Lists;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A hang watchdog, not a measure.
const WAIT: Duration = Duration::from_secs(60);

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + WAIT;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < until, "{what}: not within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// One organization: its folders and its running `makibad`.
struct Org {
    root: PathBuf,
    state: PathBuf,
    child: Child,
}

impl Drop for Org {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A scratch folder, its links resolved.
fn scratch() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    (dir, real)
}

impl Org {
    /// `makiba daemon` with everything in `root` and its state in `state`; the agent takes a path
    /// of `max` for its temporary folder, and `short` is the short root's variable.
    fn start(root: &Path, state: &Path, max: &str, short: &Path) -> Org {
        for d in ["home", "shared", "share", "docs", "workers", "repos", "run"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::create_dir_all(state).unwrap();
        let log = fs::File::create(root.join("log")).unwrap();
        let child = makibad::daemon(root)
            .current_dir(root)
            .env("HOME", root.join("home"))
            .env("TMPDIR", root.join("shared"))
            .env("XDG_RUNTIME_DIR", root.join("run"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_STUB_LAUNCHES", root.join("launched"))
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_STATE_DIR", state)
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_SHARE_DIR", root.join("share"))
            .env("MAKIBA_PERSON_KEY", root.join("person.key"))
            .env("MAKIBA_LAUNCH_AGENT", "fake")
            .env(
                "MAKIBA_FAKE_AGENT",
                json!(["true", root.join("record")]).to_string(),
            )
            .env("MAKIBA_VERIFY_TIMEOUT_MS", "600000")
            .env("MAKIBA_FAKE_TMP_MAX", max)
            .env("MAKIBA_SHORT_TMP", short)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let org = Org {
            root: root.to_path_buf(),
            state: state.to_path_buf(),
            child,
        };
        wait("makibad is up", || {
            // Never made here: makibad makes it.
            let c = Connection::open_with_flags(
                org.state.join("state.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()?;
            c.query_row("SELECT subscribed FROM dispatcher WHERE id = 1", [], |r| {
                r.get::<_, i64>(0)
            })
            .ok()
            .filter(|s| *s == 1)
        });
        org
    }

    fn conn(&self) -> Connection {
        let c = Connection::open(self.state.join("state.db")).unwrap();
        c.busy_timeout(Duration::from_secs(10)).unwrap();
        c
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("log")).unwrap_or_default()
    }

    /// Take a document run `task` whose launch has the row id `id`, and wait until it is launched
    /// or failed.
    fn worker(&self, task: &str, id: i64) -> Launch<'_> {
        let c = self.conn();
        c.execute_batch("INSERT OR IGNORE INTO projects (slug, display_name) VALUES ('p', 'p');")
            .unwrap();
        let tx = c.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO runs (task_id, project_id, pattern, title, status, verification)
             VALUES (?1, (SELECT id FROM projects WHERE slug = 'p'), 'B', 't', 'queued', 'standard')",
            [task],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO run_launch (id, run_id, spawn_id, kind, agent, brief, worktree)
             VALUES (?1, (SELECT id FROM runs WHERE task_id = ?2), ?3, 'document', 'fake', 'b', ?4)",
            params![
                id,
                task,
                format!("spawn-{task}"),
                self.root.join("docs").join(task).to_string_lossy()
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        self.settled(id, format!("w-{task}"), format!("{task}.json"))
    }

    /// The same for a launch of `role` without a run.
    fn standing(&self, role: &str, id: i64) -> Launch<'_> {
        let folder = match role {
            "curator" => self.root.join("knowledge"),
            _ => self.root.join(role),
        };
        fs::create_dir_all(&folder).unwrap();
        self.conn()
            .execute(
                "INSERT INTO run_launch (id, role, spawn_id, kind, agent, brief, worktree)
                 VALUES (?1, ?2, ?3, 'document', 'fake', 'b', ?4)",
                params![id, role, format!("spawn-{role}"), folder.to_string_lossy()],
            )
            .unwrap();
        self.settled(id, role.into(), format!("{role}-spawn-{role}.json"))
    }

    fn settled(&self, id: i64, name: String, settings: String) -> Launch<'_> {
        let failed = wait(&format!("launch {id} is settled"), || {
            let (stage, why): (String, Option<String>) = self
                .conn()
                .query_row(
                    "SELECT stage, failed_reason FROM run_launch WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            (!["planned", "worktree_ready", "settings_ready"].contains(&stage.as_str()))
                .then_some(why)
        });
        Launch {
            org: self,
            id,
            name,
            settings: self.state.join("settings").join(settings),
            failed,
        }
    }
}

struct Launch<'a> {
    org: &'a Org,
    id: i64,
    name: String,
    settings: PathBuf,
    failed: Option<String>,
}

impl Launch<'_> {
    /// `<state>/tmp/<id>`.
    fn place(&self) -> PathBuf {
        self.org.state.join("tmp").join(self.id.to_string())
    }

    #[track_caller]
    fn settings(&self) -> Value {
        assert_eq!(self.failed, None, "{}: {}", self.name, self.org.log());
        let text = fs::read_to_string(&self.settings)
            .unwrap_or_else(|e| panic!("{}: {e}", self.settings.display()));
        serde_json::from_str(&text).unwrap()
    }

    #[track_caller]
    fn list(&self, key: &str) -> Vec<String> {
        self.settings()["sandbox"]["filesystem"][key]
            .as_array()
            .unwrap_or_else(|| panic!("{}: no {key}", self.name))
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    /// The folder the settings name in both variables.
    #[track_caller]
    fn tmp(&self) -> PathBuf {
        let env = &self.settings()["env"];
        assert_eq!(env["TMPDIR"], env["CLAUDE_CODE_TMPDIR"], "{}", self.name);
        PathBuf::from(env["TMPDIR"].as_str().unwrap())
    }

    /// The environment the base was given.
    fn environment(&self) -> Value {
        let text = fs::read_to_string(self.org.root.join("launched")).unwrap();
        text.lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|v| v["name"] == self.name)
            .unwrap_or_else(|| panic!("{} was not launched: {text}", self.name))["env"]
            .clone()
    }

    /// What the file-tool hook reads of the lists.
    #[track_caller]
    fn may_read(&self, path: &Path) -> bool {
        Lists::of(&self.settings(), &self.org.root.join("home")).may_read(path)
    }

    /// The launch was refused while it was prepared, its reason names `path` and the variable to
    /// set, and whatever settings it left name no shared folder.
    #[track_caller]
    fn refused(&self, path: &Path) {
        let why = self
            .failed
            .as_deref()
            .unwrap_or_else(|| panic!("{} was launched: {}", self.name, self.org.log()));
        for named in [path.to_str().unwrap(), "MAKIBA_SHORT_TMP"] {
            assert!(why.contains(named), "{named} is not in: {why}");
        }
        let launched = fs::read_to_string(self.org.root.join("launched")).unwrap_or_default();
        assert!(
            !launched.contains(&format!("\"{}\"", self.name)),
            "{launched}"
        );
        if let Ok(text) = fs::read_to_string(&self.settings) {
            let v: Value = serde_json::from_str(&text).unwrap();
            let tmp = v["env"]["TMPDIR"].as_str().unwrap_or_default();
            let shared = self.org.root.join("shared");
            assert!(!Path::new(tmp).starts_with(shared), "{tmp}");
            assert!(!tmp.starts_with("/tmp/claude"), "{tmp}");
        }
        // The folder it was given, if any, goes with the same pass.
        wait("the refused launch's folder is gone", || {
            fs::symlink_metadata(self.place()).is_err().then_some(())
        });
    }
}

/// The longest path the agent takes when only a folder in the short root `short` is to fit.
fn just(short: &Path) -> String {
    (short.as_os_str().len() + "/XXXXXX".len()).to_string()
}

/// The names in `root` but the holding folder's.
fn names(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(root)
        .map(|d| {
            d.map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

#[test]
fn over_the_limit_a_launch_gets_a_short_folder_no_other_launch_reaches() {
    let (_d, root) = scratch();
    let short = root.join("s");
    let org = Org::start(&root, &root.join("state"), &just(&short), &short);
    let all = [
        org.worker("a", 1),
        org.worker("b", 2),
        org.standing("secretary", 3),
        org.standing("curator", 4),
    ];
    let default = if cfg!(target_os = "macos") {
        format!("/private/tmp/mk-{}", uid())
    } else {
        format!("/tmp/mk-{}", uid())
    };
    assert_eq!(fs::metadata(&short).unwrap().mode() & 0o7777, 0o700);
    for l in &all {
        let tmp = l.tmp();
        assert_eq!(tmp.parent(), Some(short.as_path()), "{}", l.name);
        let meta = fs::symlink_metadata(&tmp).unwrap();
        assert!(meta.is_dir(), "{}", tmp.display());
        assert_eq!(meta.mode() & 0o7777, 0o700, "{}", tmp.display());
        // The record of where it is.
        assert_eq!(fs::read_link(l.place()).unwrap(), tmp, "{}", l.name);

        let env = l.environment();
        for var in ["TMPDIR", "CLAUDE_CODE_TMPDIR"] {
            assert_eq!(env[var], tmp.to_str().unwrap(), "{}: {var}", l.name);
        }
        if l.name != "secretary" {
            let gh = Path::new(env["GH_CONFIG_DIR"].as_str().unwrap());
            assert_eq!(gh, tmp.join("gh"), "{}", l.name);
        }

        let text = tmp.to_str().unwrap().to_string();
        assert!(l.list("allowWrite").contains(&text), "{}", l.name);
        assert!(l.list("allowRead").contains(&text), "{}", l.name);
        let deny = l.list("denyRead");
        for r in [short.to_str().unwrap(), &default] {
            assert!(deny.iter().any(|d| d == r), "{}: {r}: {deny:?}", l.name);
        }
        assert!(l.may_read(&tmp.join("x")), "{}", l.name);
        assert!(!l.may_read(&short), "{}", l.name);
        for other in all.iter().filter(|o| o.id != l.id) {
            assert!(!l.may_read(&other.tmp().join("x")), "{}", l.name);
            for e in l.list("allowWrite") {
                assert!(!other.tmp().starts_with(&e), "{}: {e}", l.name);
            }
        }
        // The shared folder a command would get over the limit is no launch's to write.
        let closed = l.list("denyWrite");
        for shared in ["/tmp/claude", "/private/tmp/claude"] {
            for d in [shared.to_string(), format!("{shared}-{}", uid())] {
                assert!(closed.contains(&d), "{}: {d}: {closed:?}", l.name);
            }
        }
    }
}

#[test]
fn a_launch_prepared_before_the_root_exists_is_closed_to_it() {
    let (_d, root) = scratch();
    let short = root.join("s");
    // `<state>/tmp/9` fits and `<state>/tmp/10` does not.
    let max = root.join("state/tmp/9").as_os_str().len().to_string();
    let org = Org::start(&root, &root.join("state"), &max, &short);
    let before = org.worker("a", 9);
    assert_eq!(before.tmp(), before.place());
    assert!(!short.exists(), "a launch that fits makes no short root");
    let settings = before.settings();
    let later = org.worker("b", 10);
    assert_eq!(later.tmp().parent(), Some(short.as_path()));
    let lists = Lists::of(&settings, &root.join("home"));
    assert!(!lists.may_read(&later.tmp().join("x")));
    assert!(lists.may_read(&before.tmp().join("x")));
}

#[test]
fn under_the_limit_the_folder_stays_in_the_state_folder() {
    let (_d, root) = scratch();
    let short = root.join("s");
    let org = Org::start(&root, &root.join("state"), "4000", &short);
    for l in [org.worker("a", 1), org.standing("secretary", 2)] {
        assert_eq!(l.tmp(), l.place(), "{}", l.name);
        assert!(fs::symlink_metadata(l.place()).unwrap().is_dir());
        assert_eq!(l.environment()["TMPDIR"], l.place().to_str().unwrap());
    }
    assert!(!short.exists());
}

#[test]
fn a_root_that_is_a_link_or_open_to_others_refuses_the_launch() {
    for bad in ["link", "open", "file"] {
        let (_d, root) = scratch();
        let short = root.join("s");
        let other = root.join("t");
        fs::create_dir(&other).unwrap();
        match bad {
            "link" => symlink(&other, &short).unwrap(),
            "file" => fs::write(&short, "").unwrap(),
            _ => {
                fs::create_dir(&short).unwrap();
                // not an executable: a folder open to everyone
                fs::set_permissions(&short, fs::Permissions::from_mode(0o777)).unwrap();
            }
        }
        let org = Org::start(&root, &root.join("state"), &just(&short), &short);
        org.worker("a", 1).refused(&short);
        assert_eq!(names(&other), Vec::<String>::new(), "{bad}");
        if bad == "open" {
            assert_eq!(names(&short), Vec::<String>::new());
        }
    }
}

#[test]
fn a_root_too_long_itself_refuses_the_launch() {
    let (_d, root) = scratch();
    let short = root.join("s");
    let max = (just(&short).parse::<usize>().unwrap() - 1).to_string();
    let org = Org::start(&root, &root.join("state"), &max, &short);
    let l = org.worker("a", 1);
    l.refused(&short);
    let why = l.failed.as_deref().unwrap();
    let own = l.place();
    for part in [
        own.to_str().unwrap(),
        &own.as_os_str().len().to_string(),
        &max,
    ] {
        assert!(why.contains(part), "{part} is not in: {why}");
    }
}

#[test]
fn a_root_the_sandbox_reads_otherwise_or_that_holds_the_home_refuses_the_launch() {
    for bad in ["pattern", "leads to a pattern", "home", "above the home"] {
        let (_d, root) = scratch();
        fs::create_dir(root.join("p[1]")).unwrap();
        symlink(root.join("p[1]"), root.join("plain")).unwrap();
        let short = match bad {
            "pattern" => root.join("s*"),
            "leads to a pattern" => root.join("plain/s"),
            "home" => root.join("home"),
            _ => root.clone(),
        };
        // Room for any folder in it, and not for the one in the state folder.
        let state = root.join("state-with-a-name-longer-than-every-root-here");
        let org = Org::start(&root, &state, &just(&root.join("plain/s-")), &short);
        org.worker("a", 1).refused(&short);
        org.standing("secretary", 2).refused(&short);
        assert_eq!(names(&root.join("p[1]")), Vec::<String>::new(), "{bad}");
    }
}

#[test]
fn a_root_inside_a_place_open_to_a_launch_refuses_it() {
    // In the worker's own working folder, and in a tool's folder the curator may read.
    for (place, who) in [("docs/a", "worker"), ("home/.cargo/registry", "curator")] {
        let (_d, root) = scratch();
        fs::create_dir_all(root.join("home/.cargo/registry")).unwrap();
        let short = root.join(place).join("s");
        let state = root.join("state-with-a-name-longer-than-every-root-here");
        let org = Org::start(&root, &state, &just(&short), &short);
        let l = match who {
            "worker" => org.worker("a", 1),
            _ => org.standing(who, 1),
        };
        l.refused(&short);
        wait("no launch's folder is left there", || {
            names(&short).is_empty().then_some(())
        });
    }
}

/// Close the run `task` with the person's key, and wait until makibad has done it.
fn close(org: &Org, task: &str) {
    let w = StateWriter::open(&org.state.join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let r = door.handle(
        Some(&person),
        "close",
        json!({"task_id": task, "abandon": true}),
        None,
        false,
    );
    assert!(r.is_ok(), "{r:?}");
    let status = wait("the close is finished", || {
        org.conn()
            .query_row(
                "SELECT status FROM commands WHERE verb = 'close'
                 AND json_extract(args_json, '$.task_id') = ?1 AND status IN ('done', 'failed')",
                [task],
                |r| r.get::<_, String>(0),
            )
            .ok()
    });
    assert_eq!(status, "done", "{}", org.log());
}

#[test]
fn a_close_removes_the_short_folder_and_its_link_and_nothing_else() {
    let (_d, root) = scratch();
    let short = root.join("s");
    let org = Org::start(&root, &root.join("state"), &just(&short), &short);
    let (a, b, c) = (org.worker("a", 1), org.worker("b", 2), org.worker("c", 3));
    let (ta, tb, tc) = (a.tmp(), b.tmp(), c.tmp());
    fs::write(ta.join("left-behind"), "scratch").unwrap();
    fs::write(tc.join("kept"), "scratch").unwrap();
    close(&org, "a");
    assert!(!ta.exists() && fs::symlink_metadata(a.place()).is_err());
    wait("what was taken out is removed", || {
        names(&short.join(".makiba-removing"))
            .is_empty()
            .then_some(())
    });
    assert!(tc.join("kept").is_file() && fs::read_link(c.place()).is_ok());

    // A link that leads anywhere else: it goes, and what it leads to stays.
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("kept"), "x").unwrap();
    fs::remove_file(b.place()).unwrap();
    symlink(&elsewhere, b.place()).unwrap();
    close(&org, "b");
    assert!(fs::symlink_metadata(b.place()).is_err());
    assert!(elsewhere.join("kept").is_file());
    assert!(tb.is_dir(), "no link leads to it any more");
    assert!(
        org.log().contains(elsewhere.to_str().unwrap()),
        "{}",
        org.log()
    );
}

#[test]
fn a_link_whose_folder_was_cleaned_away_removes_no_other_organizations_folder() {
    let (_d, root) = scratch();
    let short = root.join("s");
    let first = Org::start(
        &root.join("1"),
        &root.join("1/state"),
        &just(&short),
        &short,
    );
    let gone = first.worker("a", 1);
    // The system cleans what it finds in the shared temporary folder.
    fs::remove_dir(gone.tmp()).unwrap();
    let second = Org::start(
        &root.join("2"),
        &root.join("2/state"),
        &just(&short),
        &short,
    );
    let theirs = second.worker("a", 1);
    fs::write(theirs.tmp().join("kept"), "x").unwrap();
    close(&first, "a");
    assert!(fs::symlink_metadata(gone.place()).is_err());
    assert!(theirs.tmp().join("kept").is_file());
    assert_eq!(names(&short).len(), 1);
}

/// The test agent with Claude Code's own limit, on this system: the longest path that was seen to
/// work stays in the state folder, and one byte more does not.
#[test]
fn claude_codes_limit_is_the_longest_path_seen_to_work() {
    let longest = if cfg!(target_os = "macos") {
        44 - format!("/claude-{}", uid()).len()
    } else {
        74
    };
    let root = makiba::base::socket_len::make_short_root(&common::short_tmp()).unwrap();
    let root = root.canonicalize().unwrap();
    // `<state>/tmp/<id>` of exactly that many bytes: the id has the digits a name of one letter or
    // more for the state folder leaves over, or the scratch folder is the state folder.
    let state_of = |id_digits: usize| {
        let name = longest.checked_sub(root.as_os_str().len() + "//tmp/".len() + id_digits)?;
        (name > 0).then(|| root.join("n".repeat(name)))
    };
    let (state, digits) = match state_of(1) {
        Some(s) => (s, 1),
        None => {
            let left = longest.checked_sub(root.as_os_str().len() + "/tmp/".len());
            (
                root.clone(),
                left.filter(|l| *l > 0)
                    .expect("a scratch folder this short"),
            )
        }
    };
    let id = 10_i64.pow(digits as u32 - 1);
    let org = Org::start(&root, &state, "claude", &root.join("s"));
    let fits = org.worker("a", id);
    assert_eq!(fits.place().as_os_str().len(), longest);
    assert_eq!(fits.tmp(), fits.place());
    // One digit more: a short folder, or a refusal where the scratch folder leaves no room for one.
    let over = org.worker("b", id * 10);
    let place = fs::symlink_metadata(over.place());
    assert!(
        over.failed.is_some() || place.is_ok_and(|m| m.is_symlink()),
        "{} is {} bytes",
        over.place().display(),
        over.place().as_os_str().len()
    );
    drop(org);
    fs::remove_dir_all(&root).unwrap();
}
