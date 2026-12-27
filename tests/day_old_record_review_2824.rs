//! Issue 2824, from the review of its change (`tests/day_old_record_2824.rs`): what else a call
//! whose end was not seen may write, and which call a record and a refusal's mark are of.

use makiba::daemon::run_repo;
use makiba::daemon::tracked_files::TrackedFiles;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::hooks::tracked_files::{
    Placing, blob_id, calls_ended, certified, open_calls, placed, stops, write_stop,
};
use serde_json::{Value, json};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "common/look_again.rs"]
mod look_again;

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

    /// Whether the bytes `text` have a certificate that names no source.
    fn sourceless(&self, text: &str) -> bool {
        let raw = blob_id(text.as_bytes());
        certified(&self.dir)
            .iter()
            .any(|c| c.raw == raw && c.source.is_none())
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
    look_again::once_more(beside_an_open_write);
}

fn beside_an_open_write() {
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
        look_again::answered(code, &err);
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

/// The same when the Edit ends first, so that it waits in the batch for the generator's end.
#[test]
fn a_generator_does_not_vouch_for_a_hard_link_to_the_file_of_a_posted_edit() {
    look_again::once_more(beside_a_posted_edit);
}

fn beside_a_posted_edit() {
    let r = Run::new();
    let old = r.tree.join("a.txt");
    let new = r.tree.join("new.txt");
    let edit = json!({"file_path": old, "old_string": "one", "new_string": "two"});
    r.pre("Edit", &edit, "toolu_edit");
    let generate = json!({"command": GENERATOR});
    r.pre("Bash", &generate, "toolu_generator");
    std::fs::hard_link(&old, &new).unwrap();
    std::fs::write(&old, "two\n").unwrap();
    std::fs::write(r.tree.join("generated.txt"), "generated\n").unwrap();
    let (code, err) = r.post("Edit", &edit, "toolu_edit");
    assert_eq!(code, 0, "{err}");
    let (code, err) = r.post("Bash", &generate, "toolu_generator");
    look_again::answered(code, &err);
    assert!(!r.sourceless("two\n"), "the generator vouched");
    assert!(code == 2 && !new.exists(), "{code} {err}");
    assert!(r.sourceless("generated\n"), "{err}");
}

/// The file an open Edit is on is the one its name leads to now: once a.txt is a hard link to
/// b.txt, what the Edit writes is no later Write's of b.txt.
#[test]
fn a_write_does_not_vouch_for_an_open_edit_whose_path_became_its_file() {
    let r = Run::new();
    let (a, b) = (r.tree.join("a.txt"), r.tree.join("b.txt"));
    // A second tracked file of the same bytes, so that the link changes nothing the check judges.
    let same = json!({"file_path": b, "content": "one\n"});
    r.pre("Write", &same, "toolu_b");
    std::fs::write(&b, "one\n").unwrap();
    let (code, err) = r.post("Write", &same, "toolu_b");
    assert_eq!(code, 0, "{err}");
    let edit = json!({"file_path": a, "old_string": "one", "new_string": "two"});
    r.pre("Edit", &edit, "toolu_edit");
    r.age(MINUTES);
    r.next();
    let link = json!({"command": "ln -f b.txt a.txt"});
    r.pre("Bash", &link, "toolu_link");
    std::fs::remove_file(&a).unwrap();
    std::fs::hard_link(&b, &a).unwrap();
    let (code, err) = r.post("Bash", &link, "toolu_link");
    assert_eq!(code, 0, "{err}");
    let write = json!({"file_path": b, "content": "mine\n"});
    r.pre("Write", &write, "toolu_write");
    std::fs::write(&a, "two\n").unwrap();
    let (code, err) = r.post("Write", &write, "toolu_write");
    assert!(!r.sourceless("two\n"), "the Write vouched");
    assert!(code == 2 && err.contains("Edit of a.txt"), "{code} {err}");
}

/// What stands where a record should: a folder, which cannot be read as a file by any user, or a
/// file that holds no record (empty, cut off, not an object).
const UNREADABLE: [Option<&str>; 4] = [None, Some(""), Some("{\"tool\":"), Some("[]")];

/// A run with an Edit of a.txt whose end was not seen and with `instead` in its record's place.
fn with_an_unreadable_record(instead: Option<&str>) -> Run {
    let r = Run::new();
    let a = r.tree.join("a.txt");
    let edit = json!({"file_path": a, "old_string": "one", "new_string": "two"});
    r.pre("Edit", &edit, "toolu_edit");
    r.age(MINUTES);
    r.next();
    let record = r.dir.join("inflight/toolu_edit.json");
    std::fs::rename(&record, r.dir.join("aside.json")).unwrap();
    match instead {
        Some(text) => std::fs::write(&record, text).unwrap(),
        None => std::fs::create_dir(&record).unwrap(),
    }
    r
}

/// Dates what stands in the place of the record of `with_an_unreadable_record` `ms` back.
fn date_back(r: &Run, ms: u64) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_millis(ms);
    let record = std::fs::File::open(r.dir.join("inflight/toolu_edit.json")).unwrap();
    record.set_modified(then).unwrap();
}

/// While a record cannot be read, its call may be on any file: a Write vouches only for its own
/// bytes, which count all the same, so that no file is held. That does not end with a day.
#[test]
fn a_write_beside_a_record_that_cannot_be_read_vouches_for_its_own_bytes_alone() {
    for instead in UNREADABLE {
        let r = with_an_unreadable_record(instead);
        date_back(&r, TWO_DAYS);
        let a = r.tree.join("a.txt");
        let write = json!({"file_path": a, "content": "mine\n"});
        r.pre("Write", &write, "toolu_write");
        std::fs::write(&a, "two\n").unwrap();
        let (code, err) = r.post("Write", &write, "toolu_write");
        assert!(!r.sourceless("two\n"), "{instead:?}: the Write vouched");
        let told = code == 2 && err.contains("cannot be read");
        assert!(told, "{instead:?}: {code} {err}");
        r.pre("Write", &write, "toolu_again");
        std::fs::write(&a, "mine\n").unwrap();
        let (code, err) = r.post("Write", &write, "toolu_again");
        assert_eq!(code, 0, "{instead:?}: {err}");
        assert!(r.sourceless("mine\n"), "{instead:?}");
    }
}

/// A generator vouches for nothing then.
#[test]
fn a_generator_beside_a_record_that_cannot_be_read_vouches_for_nothing() {
    for instead in UNREADABLE {
        let r = with_an_unreadable_record(instead);
        let generate = json!({"command": GENERATOR});
        r.pre("Bash", &generate, "toolu_generator");
        let new = r.tree.join("new.txt");
        std::fs::write(&new, "whose\n").unwrap();
        let (code, err) = r.post("Bash", &generate, "toolu_generator");
        assert!(!r.sourceless("whose\n"), "{instead:?}: a generator vouched");
        assert!(code == 2 && !new.exists(), "{instead:?}: {code} {err}");
    }
}

/// Places bytes at a.txt, with a write that only says it did.
fn place(r: &Run) -> Result<(), String> {
    let placing = Placing {
        rel: "a.txt",
        bytes: b"placed\n",
        exec: false,
        from: json!({}),
    };
    placed(&r.dir, &placing, || Ok(()))
}

/// Nor is anything placed.
#[test]
fn nothing_is_placed_beside_a_record_that_cannot_be_read() {
    for instead in UNREADABLE {
        let r = with_an_unreadable_record(instead);
        let refused = place(&r).is_err_and(|why| why.contains("cannot be read"));
        assert!(refused, "{instead:?}");
    }
}

/// That lasts a day from the date of what stands there, as for a call whose end was not seen: no
/// record holds place back for good, nor the person's no to a stop.
#[test]
fn a_record_that_cannot_be_read_holds_place_and_a_no_back_for_a_day() {
    for instead in UNREADABLE {
        let r = with_an_unreadable_record(instead);
        r.no_to_a_stop();
        r.pass();
        assert_eq!(stops(&r.dir).len(), 1, "{instead:?}: the stop was lifted");
        date_back(&r, TWO_DAYS);
        r.pass();
        assert!(stops(&r.dir).is_empty(), "{instead:?}: the stop stands");
        r.next();
        assert_eq!(place(&r), Ok(()), "{instead:?}");
    }
}

/// A patch beside it vouches only for its own bytes, as a Write does, however old the record is.
#[test]
fn a_patch_beside_a_record_that_cannot_be_read_vouches_for_its_own_bytes_alone() {
    for instead in UNREADABLE {
        for (age, left, vouched) in [
            (0, "patched\n", true),
            (0, "two\n", false),
            (TWO_DAYS, "patched\n", true),
            (TWO_DAYS, "two\n", false),
        ] {
            let case = format!("{instead:?} {age} {left:?}");
            let r = with_an_unreadable_record(instead);
            date_back(&r, age);
            let patch = json!({"command":
                "*** Begin Patch\n*** Update File: a.txt\n@@\n-one\n+patched\n*** End Patch"});
            r.pre("apply_patch", &patch, "toolu_patch");
            std::fs::write(r.tree.join("a.txt"), left).unwrap();
            let (code, err) = r.post("apply_patch", &patch, "toolu_patch");
            assert_eq!(code, if vouched { 0 } else { 2 }, "{case}: {err}");
            let raw = blob_id(left.as_bytes());
            let has = certified(&r.dir).iter().any(|c| c.raw == raw);
            assert_eq!(has, vouched, "{case}");
        }
    }
}

/// A command that a check has judged may write until its terminal is ended: the first check after
/// a relaunch still counts it among those that may have made a new file, so that no generator of
/// that terminal vouches for the file. Then its record goes.
#[test]
fn a_relaunch_leaves_no_judged_calls_file_to_a_generator() {
    look_again::once_more(after_a_relaunch);
}

fn after_a_relaunch() {
    for age in [MINUTES, TWO_DAYS] {
        let r = Run::new();
        r.pre("Bash", &json!({"command": "./other"}), "toolu_other");
        r.age(age);
        r.next();
        r.pre("Bash", &json!({"command": GENERATOR}), "toolu_generator");
        let new = r.tree.join("new.txt");
        std::fs::write(&new, "the other's\n").unwrap();
        // As makibad does at a relaunch, once the terminal is ended.
        calls_ended(&r.dir, &open_calls(&r.dir)).unwrap();
        let (code, err) = r.hook("tracked-files", "PreToolUse", "Read", &json!({}), "toolu_1");
        assert!(!r.sourceless("the other's\n"), "{age}: a generator vouched");
        assert!(code == 2 && !new.exists(), "{age}: {code} {err}");
        assert_eq!(r.records(), Vec::<String>::new(), "{age}");
        // A generator of the next terminal vouches as ever.
        let generate = json!({"command": GENERATOR});
        r.pre("Bash", &generate, "toolu_next_generator");
        std::fs::write(&new, "generated\n").unwrap();
        let (code, err) = r.post("Bash", &generate, "toolu_next_generator");
        look_again::answered(code, &err);
        assert!(code == 0 && r.sourceless("generated\n"), "{age}: {err}");
    }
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
