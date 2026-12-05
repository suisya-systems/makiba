//! Issue 898: behavioural tests of the ledger stages of `scripts/runbooks/self-hosting.sh` (Issue
//! 706). The script reads only the goal ledger the operator placed with the goal verb
//! (`docs/goals.md`, at `${MAKIBA_GOALS_DIR:-${XDG_CONFIG_HOME:-~/.config}/makiba/goals}`):
//! `register` refuses while none is placed there, and `rehearse` and `first-day` copy the placed
//! one into their scratch place. `tests/tracked_ledger.rs` reads paths only; these run the script.
//!
//! The script and its `lib.sh` are copied alone into a scratch repository, beside the few files
//! the preconditions read (an empty incidents pending list, a stand-in `tools/check_incidents.py`
//! and the real `issues/M7-1.md`), so no state of this checkout decides the outcome. That
//! repository also holds a decoy ledger under its own `goals/` folder, with other words: a script
//! that read a ledger inside the repository again would copy the decoy or stop refusing. `hc`,
//! `claude`, `gh`, `cargo` and `makiba` are stand-ins on PATH (`MK` names the makiba one, so
//! nothing is built); the stand-in makiba says the organization runs and already lists the
//! project with the default hosts, so `register` reaches its ledger step without a state
//! database. With no state database, `rehearse` and `first-day` stop with a refusal at their first
//! read of it, after the copy; their scratch place is then kept for inspection, which is where
//! these tests read the copy.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const LEDGER_REL: &str = "makiba/goals/suisya-systems/makiba.md";
const PLACED: &str = "# Goals of suisya-systems/makiba\n\n## G9 It runs its own development\n\nThe placed ledger of this test.\n";
const DECOY: &str = "# Goals of suisya-systems/makiba\n\n## G9 It runs its own development\n\nA decoy inside the repository: never read.\n";

struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Place {
    fn new() -> Place {
        let dir = common::exe::private_folder("self-hosting-ledger-");
        let root = dir.path().to_path_buf();
        let src = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo = root.join("repo");
        for (rel, from) in [
            (
                "scripts/runbooks/self-hosting.sh",
                "scripts/runbooks/self-hosting.sh",
            ),
            ("scripts/runbooks/lib.sh", "scripts/runbooks/lib.sh"),
            ("issues/M7-1.md", "issues/M7-1.md"),
        ] {
            let bytes = fs::read(src.join(from)).unwrap();
            put(&repo.join(rel), &bytes);
        }
        put(
            &repo.join("docs/design/incidents-pending.txt"),
            b"# empty for this test\n",
        );
        put(
            &repo.join("tools/check_incidents.py"),
            b"print('incident table ok')\n",
        );
        put(
            &repo.join("goals/suisya-systems/makiba.md"),
            DECOY.as_bytes(),
        );
        for d in ["home", "config", "tmp", "results"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        for name in ["hc", "claude", "gh", "cargo"] {
            common::exe::write(
                &bin.join(name),
                format!("#!/bin/sh\necho \"{name} stand-in\"\nexit 0\n"),
            );
        }
        common::exe::write(
            &bin.join("makiba"),
            "#!/bin/sh\n\
             case \"$1\" in\n\
             status) echo 'makibad is running'; echo '  makiba: suisya-systems/makiba (network hosts: index.crates.io, static.crates.io)' ;;\n\
             config) echo '{\"value\": \"suisya-systems\"}' ;;\n\
             esac\n\
             exit 0\n",
        );
        Place { _dir: dir, root }
    }

    fn ledger(&self) -> PathBuf {
        self.root.join("config").join(LEDGER_REL)
    }

    fn place_ledger(&self) {
        put(&self.ledger(), PLACED.as_bytes());
    }

    fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    /// Runs `bash <repo>/scripts/runbooks/self-hosting.sh <args>` in a cleared environment.
    fn run(&self, args: &[&str]) -> (Output, String) {
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new("bash")
            .arg(self.root.join("repo/scripts/runbooks/self-hosting.sh"))
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.root.join("home"))
            .env("TMPDIR", self.tmp())
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("MAKIBA_REPOS_DIR", self.root.join("repos"))
            .env("RUNBOOK_RESULTS_DIR", self.root.join("results"))
            .env("MK", self.root.join("bin/makiba"))
            .output()
            .expect("bash runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out, text)
    }

    /// The scratch places the script made under TMPDIR.
    fn scratch_places(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(self.tmp())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("makiba-rehearsal-")
            })
            .collect();
        v.sort();
        v
    }
}

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn line_index(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line holds {needle:?}:\n{text}"))
}

#[test]
fn register_refuses_without_a_placed_ledger() {
    let p = Place::new();
    let (out, text) = p.run(&["register", "--yes"]);
    assert_eq!(out.status.code(), Some(3), "register must refuse:\n{text}");
    let ledger = p.ledger().display().to_string();
    // The check reports the missing ledger and goes on; the register stage refuses at its ledger
    // step, after the project is shown in the status.
    let info = line_index(
        &text,
        "CHECK ledger-placed: INFO  no goal ledger is placed at",
    );
    let listed = line_index(&text, "CHECK status-lists-project: PASS");
    let fail = line_index(
        &text,
        &format!("CHECK ledger-placed: FAIL  no goal ledger is placed at {ledger}"),
    );
    let refused = line_index(
        &text,
        &format!("REFUSED: no goal ledger is placed at {ledger}"),
    );
    assert!(
        info < listed && listed < fail && fail < refused,
        "order:\n{text}"
    );
    assert!(!text.contains("RESULT self-hosting register: ok"), "{text}");
    assert!(!p.ledger().exists(), "register wrote a ledger:\n{text}");
}

#[test]
fn register_reads_the_placed_ledger_and_leaves_it() {
    let p = Place::new();
    p.place_ledger();
    let (out, text) = p.run(&["register", "--yes"]);
    assert_eq!(out.status.code(), Some(0), "register must pass:\n{text}");
    let ledger = p.ledger().display().to_string();
    line_index(
        &text,
        &format!("CHECK ledger-placed: INFO  {ledger} is placed (read only)"),
    );
    line_index(
        &text,
        "CHECK ledger-placed: PASS  1 clauses; Issue 50 names G9 and the ledger has it: G9 It runs its own development",
    );
    line_index(&text, "RESULT self-hosting register: ok");
    assert_eq!(fs::read_to_string(p.ledger()).unwrap(), PLACED);
}

/// Runs a scratch stage with a placed ledger and checks the copy in its kept scratch place.
fn copies_the_placed_ledger(stage: &str) {
    let p = Place::new();
    p.place_ledger();
    let (out, text) = p.run(&[stage]);
    // No state database: the stage stops at its first read of it, after the copy.
    assert_eq!(out.status.code(), Some(3), "{stage}:\n{text}");
    let places = p.scratch_places();
    assert_eq!(places.len(), 1, "one scratch place:\n{text}");
    let copy = places[0].join("config").join(LEDGER_REL);
    let copied = line_index(
        &text,
        &format!(
            "CHECK ledger-placed: PASS  copied {} to {}",
            p.ledger().display(),
            copy.display()
        ),
    );
    let clauses = line_index(
        &text,
        "CHECK ledger-scratch: PASS  1 clauses; Issue 50 names G9",
    );
    let refused = line_index(&text, "REFUSED: project makiba is not registered");
    assert!(copied < clauses && clauses < refused, "order:\n{text}");
    line_index(
        &text,
        &format!("scratch place kept for inspection: {}", places[0].display()),
    );
    assert_eq!(
        fs::read_to_string(&copy).unwrap(),
        PLACED,
        "{stage} copied another file"
    );
    assert_eq!(
        fs::read_to_string(p.ledger()).unwrap(),
        PLACED,
        "{stage} changed the placed ledger"
    );
}

#[test]
fn rehearse_copies_the_placed_ledger_into_its_scratch_place() {
    copies_the_placed_ledger("rehearse");
}

#[test]
fn first_day_copies_the_placed_ledger_into_its_scratch_place() {
    copies_the_placed_ledger("first-day");
}

/// Runs a scratch stage with no placed ledger: it refuses before it makes a scratch place.
fn refuses_before_its_scratch_place(stage: &str) {
    let p = Place::new();
    let (out, text) = p.run(&[stage]);
    assert_eq!(out.status.code(), Some(3), "{stage} must refuse:\n{text}");
    let ledger = p.ledger().display().to_string();
    line_index(
        &text,
        &format!("CHECK ledger-placed: FAIL  no goal ledger is placed at {ledger}"),
    );
    line_index(
        &text,
        &format!("REFUSED: no goal ledger is placed at {ledger}"),
    );
    assert!(
        p.scratch_places().is_empty(),
        "{stage} made a scratch place:\n{text}"
    );
    assert!(!p.ledger().exists(), "{stage} wrote a ledger:\n{text}");
}

#[test]
fn rehearse_refuses_without_a_placed_ledger() {
    refuses_before_its_scratch_place("rehearse");
}

#[test]
fn first_day_refuses_without_a_placed_ledger() {
    refuses_before_its_scratch_place("first-day");
}
