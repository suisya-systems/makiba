//! Issue 2048: the secretary's merge-gate hook refuses a `gh issue create|comment`,
//! `gh pr create|comment` or `gh pr edit` whose title or body holds a string makibad knows to be
//! private to the person's machine (the list `private_strings` reads from makibad's hooks folder,
//! `<MAKIBA_STATE_DIR>/git-hooks`), naming the kind of string, never its value, under step S-28 of
//! src/lines.rs, whose holders name this file. A comment whose body the hook cannot read (standard
//! input, an expansion, an option the hook does not read, no body at all) is refused as not plain.
//! No refusal of the hook shows a known value, neither as written nor escaped. A missing list
//! refuses every such call.
//!
//! Stand-in values only: the home folder is the test's own private folder, the rest are made up.

mod common;

use makiba::hooks::private_strings::{self, Kind};
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// This file, as the step's holders name it.
const FILE: &str = "tests/secretary_private_strings_2048.rs";

/// The step this file checks.
const STEP: &str = "S-28";

/// git's user.name: a double quote and a backslash, so its escaped forms are checked too.
const NAME: &str = "Standin \"Q\" Per\\son";
/// The name as a double-quoted shell word writes it (inside the quotes).
const NAME_SH: &str = "Standin \\\"Q\\\" Per\\\\son";
const EMAIL: &str = "standin.person@example.com";
const HOST: &str = "standin-host-2048";

const BUILD: &str = "## Why\n\nA reason.\n\n## Definition of done\n\n- It works.\n\n## Goal clause\n\n- G1 What must not happen\n\nModel: sonnet\n";
const PR_BODY: &str = "What changed and why.\n\nCloses #5\n";

/// The world of one test: the home folder (the private folder itself), the secretary's folder
/// (the hook's cwd), its temporary folder, a folder outside both, and makibad's state folder with
/// the list in its hooks folder.
struct World {
    _root: tempfile::TempDir,
    home: String,
    secretary: PathBuf,
    tmp: PathBuf,
    state: PathBuf,
}

impl World {
    fn new() -> World {
        let root_dir = common::exe::private_folder("gh-private-");
        let root = root_dir.path().to_path_buf();
        let home = root.display().to_string();
        let secretary = root.join("secretary");
        let tmp = root.join("tmp");
        let state = root.join("state");
        for d in [
            &secretary,
            &tmp,
            &root.join("outside"),
            &secretary.join("sub"),
        ] {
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

    /// Writes `text` at `rel` under the secretary's folder.
    fn body(&self, rel: &str, text: &str) {
        std::fs::write(self.secretary.join(rel), text).unwrap();
    }

    /// Every value of the list in each form a refusal could show it in: as written, as Rust's
    /// `{:?}` escapes it once and twice, and as a double-quoted shell word writes it.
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

    /// What is wrong with the hook's answer to `command`, which must be refused under `line` with
    /// `word` in the reason, showing no form of a known value.
    fn not_refused(&self, command: &str, line: &str, word: &str) -> Option<String> {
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
        let held = entry
            .holders
            .iter()
            .any(|h| matches!(h, makiba::lines::Holder::Test { file, .. } if *file == FILE));
        if line == STEP && !held {
            return Some(format!("{command:?}: {id}'s holders do not name {FILE}"));
        }
        let reason = err.split("Matched:").next().unwrap_or(&err);
        if !reason.contains(word) {
            return Some(format!(
                "{command:?}: the reason does not say {word:?}: {err}"
            ));
        }
        None
    }

    /// Every `(command, word)` of `cases` is refused under `line`, naming `word`.
    fn all_refused(&self, line: &str, cases: &[(String, String)]) -> Vec<String> {
        cases
            .iter()
            .filter_map(|(c, word)| self.not_refused(c, line, word))
            .collect()
    }

    /// Every command of `cases` passes.
    fn all_pass(&self, cases: &[String]) -> Vec<String> {
        cases
            .iter()
            .filter_map(|c| {
                let (code, err) = self.hook(c);
                (code != 0).then(|| format!("{c:?}: exit {code}, refused: {err}"))
            })
            .collect()
    }
}

/// The id after `(line ` in a refusal, or `None`.
fn named_line(err: &str) -> Option<&str> {
    let at = err.find("(line ")? + "(line ".len();
    let rest = &err[at..];
    Some(&rest[..rest.find(':')?])
}

fn case(command: impl Into<String>, word: impl Into<String>) -> (String, String) {
    (command.into(), word.into())
}

#[test]
fn known_strings_in_titles_bodies_and_comments_are_refused_by_kind_never_by_value() {
    let w = World::new();
    let home = &w.home;
    w.body("build.md", BUILD);
    w.body(
        "build-name.md",
        &BUILD.replace("A reason.", &format!("A reason, seen by {NAME}.")),
    );
    w.body(
        "nomodel-email.md",
        &BUILD.replace("Model: sonnet\n", &format!("Ask {EMAIL}.\n")),
    );
    w.body("pr-host.md", &format!("Seen on {HOST}.\n\nCloses #5\n"));
    w.body("c-name.md", &format!("Thanks, {NAME}.\n"));
    w.body("c-home.md", &format!("The log is at {home}/log.txt\n"));
    let email = Kind::GitEmail.words();
    let name = Kind::GitName.words();
    let host = Kind::Host.words();
    let homew = Kind::Home.words();
    let refused = vec![
        case(
            format!("gh issue create --repo o/r --title \"Mail {EMAIL}\" --body-file build.md"),
            email,
        ),
        case(
            format!("gh issue create --repo o/r -t \"See {home}/x\" --body-file build.md"),
            homew,
        ),
        case(
            "gh issue create --repo o/r --title \"A title\" --body-file build-name.md",
            name,
        ),
        case(
            "gh pr create --repo o/r --head b --base main --title \"T\" --body-file pr-host.md",
            host,
        ),
        case(
            format!("gh pr edit 7 --repo o/r --title \"{EMAIL}\""),
            email,
        ),
        case(format!("gh issue comment 5 --body \"Ask {EMAIL}\""), email),
        case(format!("gh issue comment 5 -b \"{home}/notes\""), homew),
        case("gh issue comment 5 --body-file c-name.md", name),
        case("gh issue comment 5 -F c-name.md", name),
        case(format!("gh pr comment 7 --body \"on {HOST}\""), host),
        case("gh pr comment 7 -F c-home.md", homew),
        case(
            format!("gh issue comment 5 --body \"{NAME_SH} was here\""),
            name,
        ),
        // The value check comes before the form rules (S-26).
        case(
            "gh issue create --repo o/r --title \"A title\" --body-file nomodel-email.md",
            email,
        ),
    ];
    let wrong = w.all_refused(STEP, &refused);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn bodies_the_hook_cannot_read_are_refused_as_not_plain() {
    let w = World::new();
    w.body("build.md", BUILD);
    let outside = format!("{}/outside/c.md", w.home);
    std::fs::write(&outside, "A comment.\n").unwrap();
    let marker = format!("<{}>", Kind::GitName.words());
    let refused = vec![
        case("gh issue comment 5 -F -", "standard input"),
        case("gh pr comment 7 --body-file -", "standard input"),
        case("gh issue comment 5 --body \"$X\"", "expan"),
        case("gh pr comment 7 --body hi $X", "expan"),
        case("gh issue comment 5 --body hi --editor", "--editor"),
        case("gh pr comment 7 --body hi -w", "--web"),
        case("gh issue comment 5 --body hi --attach=./a.png", "--attach"),
        case("gh pr comment 7 --body hi --attach ./a.png", "--attach"),
        case("gh pr comment 7 --body hi -x", "-x"),
        case("cd sub && gh pr comment 7 --body hi", "alone"),
        case(
            format!("gh issue comment 5 --body-file {outside}"),
            "outside",
        ),
        case("gh issue comment 5", "no body"),
        case("gh pr comment 7 --edit-last", "no body"),
        case("gh issue comment 5 --delete-last=false", "--delete-last"),
        case("gh pr comment 7 --delete-last=false", "--delete-last"),
        case(
            "gh issue comment 5 --delete-last --delete-last=false",
            "--delete-last",
        ),
        case(
            "gh pr comment 7 --delete-last --delete-last=false",
            "--delete-last",
        ),
        // An unreadable body that quotes the name: the reason shows the kind in its place.
        case(
            format!("gh issue comment 5 --body \"{NAME_SH} $X\""),
            marker.clone(),
        ),
    ];
    let mut wrong = w.all_refused(STEP, &refused);
    // Issue 2012's refusals of the other calls stand, and show no known value either.
    let form = vec![
        case(
            format!("gh issue create --repo o/r --title \"{NAME_SH} $X\" --body-file build.md"),
            marker,
        ),
        case(
            "gh issue create --repo o/r --title \"A title\" --body-file -",
            "body file",
        ),
    ];
    wrong.extend(w.all_refused("S-26", &form));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn texts_without_a_known_string_pass_and_a_missing_list_refuses() {
    let w = World::new();
    w.body("build.md", BUILD);
    w.body("pr.md", PR_BODY);
    w.body("c.md", "Looks good to me.\n");
    std::fs::write(w.tmp.join("b.md"), BUILD).unwrap();
    let valid_issue = "gh issue create --repo o/r --title \"A title\" --body-file build.md";
    let mut wrong = w.all_pass(&[
        valid_issue.into(),
        "gh issue create --repo o/r --title \"A title\" --body-file \"$TMPDIR/b.md\"".into(),
        "gh pr create --repo o/r --head b --base main --title \"T\" --body-file pr.md".into(),
        "gh pr edit 7 --repo o/r --title \"x\"".into(),
        "gh issue comment 5 --repo o/r --body-file c.md".into(),
        "gh pr comment 7 --body 'Looks good'".into(),
        "gh pr comment 7 -R o/r -b 'Looks good'".into(),
        "gh issue comment 5 --delete-last --yes".into(),
        "gh pr comment 7 --delete-last --delete-last".into(),
        "gh pr comment 7 --edit-last --body 'Fixed.'".into(),
        "gh issue comment 5 --edit-last --create-if-none --body 'Note.'".into(),
        "gh pr edit 7 --repo o/r --add-label ready".into(),
        format!("echo \"{EMAIL}\""),
    ]);

    // Without the list, every call with a title or body, and every comment, is refused.
    let list = w.state.join("git-hooks").join(private_strings::FILE);
    std::fs::remove_file(&list).unwrap();
    assert!(!list.exists());
    wrong.extend(w.all_refused(
        STEP,
        &[
            case("gh issue comment 5 --body hi", "list"),
            case(valid_issue, "list"),
        ],
    ));
    wrong.extend(w.all_pass(&[
        "gh pr edit 7 --repo o/r --add-label ready".into(),
        "ls".into(),
    ]));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
