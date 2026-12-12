//! Issue 2082: no refusal of the secretary's merge-gate hook shows a string makibad knows to be
//! private to the person's machine. The refusals that return before the gh body rules, the CI
//! watch (step S-25) and the landing rules (line L-K9), pass through `gh_body::redact_shown` with
//! the list read from `<MAKIBA_STATE_DIR>/git-hooks`, gh call or not: each shown value becomes its
//! kind's words. When that list cannot be read, the refusal stands under the same line and shows
//! nothing of the command: its words are withheld, and the reason says why.
//!
//! Stand-in values only: the home folder is the test's own private folder, the rest are made up.

mod common;

use makiba::hooks::private_strings::{self, Kind};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// git's user.name: a double quote and a backslash, so its escaped forms are checked too.
const NAME: &str = "Standin \"Q\" Per\\son";
/// The name as a double-quoted shell word writes it (inside the quotes).
const NAME_SH: &str = "Standin \\\"Q\\\" Per\\\\son";
const EMAIL: &str = "standin.person@example.com";
const HOST: &str = "standin-host-2082";

/// The world of one test: the home folder (the private folder itself), the secretary's folder
/// (the hook's cwd), its temporary folder, and makibad's state folder with the list in its hooks
/// folder.
struct World {
    _root: tempfile::TempDir,
    home: String,
    secretary: PathBuf,
    tmp: PathBuf,
    state: PathBuf,
}

impl World {
    fn new() -> World {
        let root_dir = common::exe::private_folder("gate-redact-");
        let root = root_dir.path().to_path_buf();
        let home = root.display().to_string();
        let secretary = root.join("secretary");
        let tmp = root.join("tmp");
        let state = root.join("state");
        for d in [&secretary, &tmp] {
            std::fs::create_dir_all(d).unwrap();
        }
        let list = private_strings::derive(
            Some(Path::new(&home)),
            Some(NAME.to_string()),
            Some(EMAIL.to_string()),
            Some(HOST.to_string()),
        );
        assert_eq!(list.len(), 4, "every stand-in value is listed: {list:?}");
        private_strings::write(&state.join("git-hooks"), &list).unwrap();
        World {
            _root: root_dir,
            home,
            secretary,
            tmp,
            state,
        }
    }

    /// The list's file in makibad's hooks folder.
    fn list(&self) -> PathBuf {
        self.state.join("git-hooks").join(private_strings::FILE)
    }

    /// Every value of the list in each form a refusal could show it in: as written, as Rust's
    /// `{:?}` escapes it once and twice, and as a double-quoted shell word writes it, and that
    /// form escaped once.
    fn forms(&self) -> Vec<String> {
        let esc = |s: &str| s.escape_debug().to_string();
        let mut out = Vec::new();
        for v in [self.home.as_str(), NAME, EMAIL, HOST] {
            out.extend([v.to_string(), esc(v), esc(&esc(v))]);
        }
        out.push(NAME_SH.to_string());
        out.push(esc(NAME_SH));
        out
    }

    /// Runs `makiba hook merge-gate` on a Bash call of `command`: exit code and standard error.
    fn hook(&self, command: &str) -> (i32, String) {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": self.secretary.display().to_string(),
            "tool_input": {"command": command},
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "merge-gate"])
            .current_dir(&self.secretary)
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_SECRETARY_READS")
            .env("TMPDIR", &self.tmp)
            .env("CLAUDE_PROJECT_DIR", &self.secretary)
            .env("MAKIBA_STATE_DIR", &self.state)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn makiba");
        // The hook may refuse before it has read everything.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes());
        let out = child.wait_with_output().expect("wait for makiba");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// What is wrong with the hook's answer to `command`, which must be refused under `line`,
    /// naming its statement, showing no form of a known value; then `more` judges the refusal.
    fn not_refused(
        &self,
        command: &str,
        line: &str,
        more: impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let (code, err) = self.hook(command);
        if code != 2 {
            return Some(format!("{command:?}: exit {code}, not refused: {err}"));
        }
        if !err.contains("makiba: refused by hook merge-gate ") {
            return Some(format!("{command:?}: not a refusal of merge-gate: {err}"));
        }
        if let Some(f) = self.forms().iter().find(|f| err.contains(f.as_str())) {
            return Some(format!(
                "{command:?}: the refusal shows a known value ({} bytes long) as {:?}-like text",
                f.len(),
                f.chars().next().unwrap_or(' ')
            ));
        }
        let Some(id) = named_line(&err) else {
            return Some(format!("{command:?}: names no line: {err}"));
        };
        if id != line {
            return Some(format!(
                "{command:?}: refused under {id}, not {line}: {err}"
            ));
        }
        let Some(entry) = makiba::lines::ENTRIES.iter().find(|e| e.id == id) else {
            return Some(format!("{command:?}: {id} is not an entry of src/lines.rs"));
        };
        if !err.contains(&format!("(line {id}: {})", entry.statement)) {
            return Some(format!("{command:?}: {id}'s statement is not named: {err}"));
        }
        more(&err).map(|why| format!("{command:?}: {why}: {err}"))
    }

    /// The refused cases, as `(command, line, the kind of the value it holds)`: under the CI watch
    /// (S-25) and under the landing rules (L-K9), with the value in the command alone, in the
    /// reason and in the words refused on, and with a gh call the body rules read or none.
    fn cases(&self) -> Vec<(String, &'static str, Kind)> {
        let home = &self.home;
        vec![
            (
                format!("sleep 60; gh issue comment 5 --body '{EMAIL}'"),
                "S-25",
                Kind::GitEmail,
            ),
            (
                format!("sleep 60; echo \"{NAME_SH}\""),
                "S-25",
                Kind::GitName,
            ),
            (format!("sleep {HOST}"), "S-25", Kind::Host),
            (format!("gh run watch 5 -R '{home}/x'"), "S-25", Kind::Home),
            (
                format!("gh pr merge 5 --subject '{EMAIL}'"),
                "L-K9",
                Kind::GitEmail,
            ),
            (
                format!("gh pr merge 5; gh pr comment 5 --body '{home}'"),
                "L-K9",
                Kind::Home,
            ),
            (format!("gh {HOST} merge 5"), "L-K9", Kind::Host),
            (
                format!("gh -R \"$R/{EMAIL}\" pr merge 5"),
                "L-K9",
                Kind::GitEmail,
            ),
        ]
    }
}

/// The id after `(line ` in a refusal, or `None`.
fn named_line(err: &str) -> Option<&str> {
    let at = err.find("(line ")? + "(line ".len();
    let rest = &err[at..];
    Some(&rest[..rest.find(':')?])
}

/// The text after `Matched:` in a refusal.
fn matched(err: &str) -> &str {
    err.split("Matched:").nth(1).unwrap_or("")
}

#[test]
fn ci_watch_and_landing_refusals_show_no_known_value() {
    let w = World::new();
    let wrong: Vec<String> = w
        .cases()
        .iter()
        .filter_map(|(command, line, kind)| {
            let marker = format!("<{}>", kind.words());
            w.not_refused(command, line, |err| {
                (!err.contains(&marker))
                    .then(|| format!("the value is not shown as its kind's words {marker:?}"))
            })
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_unreadable_list_withholds_the_words_and_the_refusal_stands() {
    let w = World::new();
    let mut wrong = Vec::new();
    for (how, damage) in [
        ("missing", None),
        ("not a list", Some("this is not JSON\n")),
    ] {
        match damage {
            None => std::fs::remove_file(w.list()).unwrap(),
            Some(text) => std::fs::write(w.list(), text).unwrap(),
        }
        for (command, line, _) in w.cases() {
            if let Some(why) = w.not_refused(&command, line, |err| {
                let reason = err.split("Matched:").next().unwrap_or(err);
                if !reason.contains("list") || !reason.contains("withheld") {
                    return Some("the reason does not say the list's words are withheld".into());
                }
                let shown = matched(err);
                ["sleep", "merge", "comment", "echo", "gh "]
                    .iter()
                    .find(|word| shown.contains(*word))
                    .map(|word| format!("the matched text shows the command's word {word:?}"))
            }) {
                wrong.push(format!("list {how}: {why}"));
            }
        }
        // A pass stays a pass.
        for command in ["ls", "sleep 2"] {
            let (code, err) = w.hook(command);
            if code != 0 {
                wrong.push(format!(
                    "list {how}: {command:?}: exit {code}, refused: {err}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
