//! Issue 2824, from the review of its change (`tests/day_old_record_2824.rs`): what else a call
//! whose end was not seen may write, and which call a record and a refusal's mark are of.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::TrackedFiles;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::{blob_id, certified, stops, write_stop};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MINUTES: u64 = 120_000;
const TWO_DAYS: u64 = 2 * 86_400_000;
/// The command line the person declared as a generator.
const GENERATOR: &str = "./generate";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Run {
    state: PathBuf,
    gitdir: PathBuf,
    tree: PathBuf,
    dir: PathBuf,
    home: PathBuf,
    /// Removed when the run is dropped.
    _root: tempfile::TempDir,
}

impl Run {
    fn new() -> Run {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let state = root.join("state");
        let tree = root.join("tree");
        let gitdir = run_repo::dir(&state.join("settings"), "t");
        let hooks = state.join("git-hooks");
        run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
        let dir = makiba::daemon::tracked_files::dir(&hooks, "t");
        std::fs::create_dir_all(&dir).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let r = Run {
            state,
            gitdir,
            tree,
            dir,
            home,
            _root: temp,
        };
        r.next();
        r
    }

    fn hook(&self, name: &str, event: &str, tool: &str, input: &Value, id: &str) -> (i32, String) {
        let payload = json!({
            "hook_event_name": event, "tool_name": tool, "tool_input": input,
            "tool_use_id": id, "cwd": self.tree, "session_id": "s",
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", name])
            .env("MAKIBA_TRACKED_DIR", &self.dir)
            .env("MAKIBA_RUN_GIT", &self.gitdir)
            .env("MAKIBA_RUN_TREE", &self.tree)
            .env("MAKIBA_GENERATORS", json!([GENERATOR]).to_string())
            .env("HOME", &self.home)
            .env_remove("MAKIBA_TRACKED")
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn pre(&self, tool: &str, input: &Value, id: &str) {
        let (code, err) = self.hook("tracked-files", "PreToolUse", tool, input, id);
        assert_eq!(code, 0, "pre of {id}: {err}");
    }

    fn post(&self, tool: &str, input: &Value, id: &str) -> (i32, String) {
        self.hook("tracked-files", "PostToolUse", tool, input, id)
    }

    /// Auto mode refused the Bash call `id`.
    fn refuse(&self, id: &str) {
        let input = json!({"command": "sleep 1"});
        let (code, err) = self.hook("auto-refused", "PermissionDenied", "Bash", &input, id);
        assert_eq!(code, 0, "{err}");
    }

    /// The pre-hook of a harmless next call, where the calls gone stale are judged.
    fn next(&self) {
        self.pre("Read", &json!({}), "toolu_next");
    }

    /// The records in flight, by file name.
    fn records(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir.join("inflight"))
            .into_iter()
            .flatten()
            .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Every record in flight made older by `ms`.
    fn age(&self, ms: u64) {
        for name in self.records() {
            let f = self.dir.join("inflight").join(name);
            let mut v: Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            v["at_ms"] = json!(v["at_ms"].as_u64().unwrap() - ms);
            std::fs::write(&f, v.to_string()).unwrap();
        }
    }

    /// makibad's pass over the ledger, with the run in it.
    fn pass(&self) -> StateWriter {
        let w = StateWriter::open(&self.state.join("state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        TrackedFiles::new(&self.state).pass(&w).unwrap();
        w
    }

    /// A stop, and the person's no to it, not carried out yet.
    fn no_to_a_stop(&self) {
        write_stop(&self.dir, "a test's stop", &[], &[]).unwrap();
        let answered = self.pass().conn().execute(
            "UPDATE pending SET status = 'answered', answer = 'no', answered_by = ?1",
            [makiba::spec::AGENT_PERSON],
        );
        assert_eq!(answered.unwrap(), 1);
    }
}

/// A Write whose end was not seen may make its new file while a declared generator runs: the
/// generator does not vouch for that path, and vouches as ever for the others. The Write tool
/// gives the path a certificate while the old Write is open.
#[test]
fn a_generator_does_not_vouch_for_the_file_of_an_open_write() {
    for (age, held) in [(MINUTES, false), (TWO_DAYS, false), (0, true)] {
        let case = format!("{age} {held}");
        let r = Run::new();
        let new = r.tree.join("new.txt");
        let write = json!({"file_path": new, "content": "old write's\n"});
        r.pre("Write", &write, "toolu_old");
        r.age(age);
        if held {
            r.no_to_a_stop();
            r.pass();
            assert!(stops(&r.dir).is_empty());
        }
        r.next();
        let generate = json!({"command": GENERATOR});
        r.pre("Bash", &generate, "toolu_generator");
        std::fs::write(r.tree.join("generated.txt"), "generated\n").unwrap();
        std::fs::write(&new, "old write's\n").unwrap();
        let (code, err) = r.post("Bash", &generate, "toolu_generator");
        let certs = certified(&r.dir);
        let vouched = |text: &str| certs.iter().any(|c| c.raw == blob_id(text.as_bytes()));
        assert!(!vouched("old write's\n"), "{case}: the generator vouched");
        assert!(code == 2 && !new.exists(), "{case}: {code} {err}");
        assert!(err.contains("Write of new.txt"), "{case}: {err}");
        assert!(vouched("generated\n"), "{case}: {err}");
        let again = json!({"file_path": new, "content": "mine\n"});
        r.pre("Write", &again, "toolu_again");
        std::fs::write(&new, "mine\n").unwrap();
        let (code, err) = r.post("Write", &again, "toolu_again");
        assert_eq!(code, 0, "{case}: {err}");
        let mine = blob_id(b"mine\n");
        assert!(certified(&r.dir).iter().any(|c| c.raw == mine), "{case}");
    }
}

/// Nor for a new name of the file an open Edit is on: what the Edit writes through the old name is
/// there under the new one too, with no source.
#[test]
fn a_generator_does_not_vouch_for_a_hard_link_to_the_file_of_an_open_edit() {
    let r = Run::new();
    let old = r.tree.join("a.txt");
    let new = r.tree.join("new.txt");
    let edit = json!({"file_path": old, "old_string": "one", "new_string": "two"});
    r.pre("Edit", &edit, "toolu_old");
    r.age(TWO_DAYS);
    r.next();
    let generate = json!({"command": GENERATOR});
    r.pre("Bash", &generate, "toolu_generator");
    std::fs::hard_link(&old, &new).unwrap();
    // Written in place, so that both names show it.
    std::fs::write(&old, "two\n").unwrap();
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "two\n");
    let (code, err) = r.post("Bash", &generate, "toolu_generator");
    let two = blob_id(b"two\n");
    assert!(
        certified(&r.dir).iter().all(|c| c.raw != two),
        "the generator vouched"
    );
    assert!(code == 2 && !new.exists(), "{code} {err}");
}

/// An id that is no file name is kept under a name that no other id has as it came.
#[test]
fn a_refused_call_shares_its_mark_with_no_other_id() {
    let r = Run::new();
    let runs = format!("x{}", &blob_id(b"toolu.a")[..32]);
    r.pre("Bash", &json!({"command": "sleep 1000000"}), &runs);
    r.refuse("toolu.a");
    r.age(TWO_DAYS);
    r.next();
    assert_eq!(r.records(), [format!("{runs}.json")]);
}

/// A refused call whose id holds no character of a file name is marked as any other: its record
/// goes after a day.
#[test]
fn a_refused_call_of_punctuation_alone_is_marked() {
    let r = Run::new();
    r.pre("Bash", &json!({"command": "sleep 1"}), "...");
    assert_eq!(r.records().len(), 1);
    r.refuse("...");
    r.age(TWO_DAYS);
    r.next();
    assert_eq!(r.records(), Vec::<String>::new());
}

/// A record that cannot be read when makibad carries out the person's no keeps the stop standing
/// until it can: lifted without it, the call would be forgotten while it runs.
#[test]
fn a_stop_is_lifted_only_once_every_record_is_read() {
    let r = Run::new();
    let edit = json!({
        "file_path": r.tree.join("a.txt"), "old_string": "one", "new_string": "two",
    });
    r.pre("Edit", &edit, "toolu_edit");
    r.no_to_a_stop();
    // A folder in the record's place cannot be read as a file, by any user.
    let record = r.dir.join("inflight/toolu_edit.json");
    let aside = r.dir.join("aside.json");
    std::fs::rename(&record, &aside).unwrap();
    std::fs::create_dir(&record).unwrap();
    r.pass();
    assert_eq!(stops(&r.dir).len(), 1, "the stop was lifted");
    std::fs::remove_dir(&record).unwrap();
    std::fs::rename(&aside, &record).unwrap();
    r.pass();
    assert!(stops(&r.dir).is_empty());
    r.next();
    assert_eq!(r.records(), ["toolu_edit.json"]);
    let v: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    assert_eq!(v["held"], true, "{v}");
}
