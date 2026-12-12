//! Issue 2012: the secretary's merge-gate hook refuses a `gh issue create` whose body breaks the
//! issue skill's form, a `gh pr create` or `gh pr edit` whose body has no `Closes #N` or
//! `Part of #N` line, and a title or body of these that is not in the project's artifact
//! language, each refusal naming its step of src/lines.rs (S-26 for the form, S-13 for the
//! language), whose holders name this file. A body that keeps the form passes. A dependency number
//! is read on GitHub through `$MAKIBA_GH`, here a stand-in script. The earlier checks of the hook
//! (the CI watch, the landing) still come first.

mod common;

use makiba::db::writer::StateWriter;
use serde_json::json;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// This file, as the steps' holders name it.
const FILE: &str = "tests/secretary_gh_bodies_2012.rs";

/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

/// A Japanese word (Hiragana and a CJK ideograph), written as escapes so this file holds none.
const JA: &str = "\u{3042}\u{65e5}";

/// The stand-in gh: `gh api repos/<owner>/<name>/issues/<n> --jq .number` answers the number for
/// o/r#3, o/r#5 and o/q#4, a server error for o/r#9, and GitHub's 404 for every other pair.
const GH: &str = r#"#!/bin/sh
if [ "$1" != api ]; then echo "stand-in gh: unexpected call: $*" >&2; exit 2; fi
case "$2" in
  repos/o/r/issues/3|repos/o/r/issues/5|repos/o/q/issues/4) echo "${2##*/}" ;;
  repos/o/r/issues/9) echo "gh: Service Unavailable (HTTP 503)" >&2; exit 1 ;;
  *) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
esac
"#;

const BUILD: &str = "## Why\n\nA reason.\n\n## Definition of done\n\n- It works.\n\n## Goal clause\n\n- G1 What must not happen\n\nModel: sonnet\n";
const DECIDE: &str = "## Question\n\nWhich one?\n\n## What we know (with sources)\n\nFacts (src/x.rs).\n\n## Options\n\n- A\n- B\n\n## Definition of done\n\n- One is chosen.\n\n## Goal clause\n\n- G1 What must not happen\n\nModel: opus\n";
const FOLLOWUP: &str = "## What was seen\n\nA failure.\n\n## Ask\n\nMend it.\n\n## Goal clause\n\n- G1 What must not happen\n\nModel: sonnet\nFollow-up of #5\nTriage: now (observed in the log of run 7)\n";
const BACKLOG: &str = "## What was seen\n\nA gap.\n\n## Ask\n\nClose it.\n\n## Goal clause\n\n- G1 What must not happen\n\nModel: sonnet\nFollow-up of #5\nTriage: backlog\nTaken up when: the scan reports the gap\n";
const PR_BODY: &str = "What changed and why.\n\nHow it was checked.\n\nCloses #5\n";

/// The world of one test: the secretary's folder (the hook's cwd), its temporary folder, a
/// folder outside both, the stand-in gh and a state.db with an English and a Japanese project.
struct World {
    _root: tempfile::TempDir,
    root: PathBuf,
    secretary: PathBuf,
    tmp: PathBuf,
    gh: PathBuf,
    db: PathBuf,
}

impl World {
    fn new() -> World {
        let root_dir = common::exe::private_folder("gh-bodies-");
        let root = root_dir.path().to_path_buf();
        let secretary = root.join("secretary");
        let tmp = root.join("tmp");
        for d in [
            &secretary,
            &tmp,
            &root.join("outside"),
            &secretary.join("sub"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, GH);
        let db = root.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute_batch(
                "INSERT INTO projects (slug, display_name, origin_url, status)
                   VALUES ('en', 'en', 'https://github.com/o/r', 'active');
                 INSERT INTO projects (slug, display_name, origin_url, status)
                   VALUES ('jp', 'jp', 'https://github.com/o/jp.git', 'active');
                 INSERT INTO events (kind, payload_json) VALUES ('config_set',
                   '{\"project\":\"jp\",\"key\":\"artifact_language\",\"value\":\"ja\"}');",
            )
            .unwrap();
        drop(w);
        World {
            _root: root_dir,
            root,
            secretary,
            tmp,
            gh,
            db,
        }
    }

    /// Writes `text` at `rel` under the secretary's folder.
    fn body(&self, rel: &str, text: &str) {
        std::fs::write(self.secretary.join(rel), text).unwrap();
    }

    /// Runs `makiba hook merge-gate` on a Bash call of `command`: exit code and standard error.
    fn hook(&self, command: &str) -> (i32, String) {
        let payload = json!({
            "tool_name": "Bash",
            "cwd": self.secretary.display().to_string(),
            "tool_input": {"command": command},
        });
        let scope = json!({
            "state_db": self.db.display().to_string(),
            "repos": self.root.join("repos").display().to_string(),
            "places": [],
            "deny": [],
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["hook", "merge-gate"])
            .current_dir(&self.secretary)
            .env_remove("MAKIBA_REFUSAL_RECORD")
            .env_remove("MAKIBA_STATE_DIR")
            .env("TMPDIR", &self.tmp)
            .env("CLAUDE_PROJECT_DIR", &self.secretary)
            .env("MAKIBA_GH", &self.gh)
            .env("MAKIBA_SECRETARY_READS", scope.to_string())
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

    /// What is wrong with the hook's answer to `command`, which must be refused under `line`
    /// with `word` in the reason; `held` asks that the line's holders name this file.
    fn not_refused(&self, command: &str, line: &str, word: &str, held: bool) -> Option<String> {
        let (code, err) = self.hook(command);
        if code != 2 {
            return Some(format!("{command:?}: exit {code}, not refused: {err}"));
        }
        if !err.contains("makiba: refused by hook merge-gate ") {
            return Some(format!("{command:?}: not a refusal of merge-gate: {err}"));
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
        let held_here = entry
            .holders
            .iter()
            .any(|h| matches!(h, makiba::lines::Holder::Test { file, .. } if *file == FILE));
        if held && !held_here {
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
    fn all_refused(&self, line: &str, cases: &[(String, &str)]) -> Vec<String> {
        cases
            .iter()
            .filter_map(|(c, word)| self.not_refused(c, line, word, true))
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

/// `gh issue create` for repository o/r with a plain title and the body file `file`.
fn issue(file: &str) -> String {
    format!("gh issue create --repo o/r --title \"A title\" --body-file {file}")
}

#[test]
fn issue_bodies_that_break_a_rule_are_refused_naming_it_and_valid_ones_pass() {
    let w = World::new();
    let bodies: &[(&str, String)] = &[
        ("build.md", BUILD.to_string()),
        ("decide.md", DECIDE.to_string()),
        ("followup.md", FOLLOWUP.to_string()),
        ("backlog.md", BACKLOG.to_string()),
        ("deps.md", format!("{BUILD}Depends on #3 o/q#4\n")),
        (
            "order.md",
            "## Definition of done\n\n- x\n\n## Why\n\ny\n\n## Goal clause\n\n- G1 X\n\nModel: sonnet\n".into(),
        ),
        (
            "nokind.md",
            "## Summary\n\nx\n\n## Goal clause\n\n- G1 X\n\nModel: sonnet\n".into(),
        ),
        ("nogoal.md", BUILD.replace("- G1 What must not happen\n", "Goal one.\n")),
        ("twogoals.md", BUILD.replace("- G1 What must not happen\n", "- G1 A\n- G2 B\n")),
        ("goal-lower.md", BUILD.replace("## Goal clause", "## goal clause")),
        ("goal-paren.md", BUILD.replace("## Goal clause", "## Goal clause (priority)")),
        ("nomodel.md", BUILD.replace("Model: sonnet\n", "")),
        ("twomodels.md", format!("{BUILD}model: opus\n")),
        ("samemodel.md", format!("{BUILD}Model: sonnet\n")),
        ("emptymodel.md", format!("{BUILD}Model:\n")),
        ("haiku.md", BUILD.replace("Model: sonnet", "Model: haiku")),
        ("nofollow.md", FOLLOWUP.replace("Follow-up of #5\n", "")),
        ("notriage.md", FOLLOWUP.replace("Triage: now (observed in the log of run 7)\n", "")),
        ("nowhen.md", BACKLOG.replace("Taken up when: the scan reports the gap\n", "")),
        ("notlast.md", BUILD.replace("Model: sonnet\n", "Depends on #3\n\nModel: sonnet\n")),
        ("stray.md", BUILD.replace("A reason.", "A reason.\nRequires a restart.")),
        ("words.md", format!("{BUILD}Depends on the parser (#282)\n")),
        ("missing-dep.md", format!("{BUILD}Depends on #4\n")),
        ("unread-dep.md", format!("{BUILD}Depends on #9\n")),
    ];
    for (name, text) in bodies {
        w.body(name, text);
    }
    let outside = w.root.join("outside/build.md");
    std::fs::write(&outside, BUILD).unwrap();
    std::fs::write(w.tmp.join("b.md"), BUILD).unwrap();
    std::fs::write(w.secretary.join("sub/build.md"), "no form at all\n").unwrap();
    let mut wrong = Vec::new();

    let refused: Vec<(String, &str)> = vec![
        (
            "gh issue create --repo o/r --title \"A title\"".into(),
            "--body-file",
        ),
        (
            "gh issue create --repo o/r --title \"A title\" --body \"A body.\"".into(),
            "--body-file",
        ),
        (issue("absent.md"), "body file"),
        (issue(&outside.display().to_string()), "body file"),
        (issue("-"), "body file"),
        (issue("order.md"), "heading"),
        (issue("nokind.md"), "heading"),
        (issue("goal-lower.md"), "heading"),
        (issue("goal-paren.md"), "heading"),
        (issue("nogoal.md"), "G<n>"),
        (issue("twogoals.md"), "G<n>"),
        (issue("nomodel.md"), "Model:"),
        (issue("twomodels.md"), "Model:"),
        (issue("samemodel.md"), "Model:"),
        (issue("emptymodel.md"), "Model:"),
        (issue("haiku.md"), "Model:"),
        (issue("nofollow.md"), "Follow-up of"),
        (issue("notriage.md"), "Triage:"),
        (
            format!("{} --label backlog", issue("nowhen.md")),
            "Taken up when:",
        ),
        (issue("backlog.md"), "--label backlog"),
        (issue("notlast.md"), "last line"),
        (issue("stray.md"), "last line"),
        (issue("words.md"), "dependency"),
        (issue("missing-dep.md"), "does not exist"),
        (issue("unread-dep.md"), "cannot read whether"),
        (
            "gh issue create --title \"A title\" --body-file deps.md".into(),
            "--repo",
        ),
        (
            "gh issue new --repo o/r --title \"A title\" --body-file nomodel.md".into(),
            "Model:",
        ),
        (
            "gh issue create --repo o/r --title \"A title\" -Fnomodel.md".into(),
            "Model:",
        ),
        (
            format!("printf x > build.md; {}", issue("build.md")),
            "alone",
        ),
        (format!("cd sub && {}", issue("build.md")), "alone"),
        (format!("env -C sub {}", issue("build.md")), "alone"),
        (format!("{} > build.md", issue("build.md")), "alone"),
        (format!("{} --editor", issue("build.md")), "--editor"),
        (format!("{} --web", issue("build.md")), "--web"),
    ];
    wrong.extend(w.all_refused("S-26", &refused));

    // The earlier checks of the hook come first, each under its own line.
    for (command, line) in [
        (format!("sleep 60; {}", issue("nomodel.md")), "S-25"),
        (format!("gh pr {M} 7; {}", issue("nomodel.md")), "L-K9"),
    ] {
        wrong.extend(w.not_refused(&command, line, "", false));
    }

    wrong.extend(w.all_pass(&[
        issue("build.md"),
        issue("decide.md"),
        issue("followup.md"),
        format!("{} --label backlog", issue("backlog.md")),
        format!("{} --label=x,backlog", issue("backlog.md")),
        issue("deps.md"),
        issue("$TMPDIR/b.md"),
        issue("\"${TMPDIR}/b.md\""),
        issue("./build.md"),
        "gh issue comment 5 --repo o/r --body-file nomodel.md".into(),
        "gh issue view 5 --repo o/r".into(),
        "echo \"gh issue create --body-file nomodel.md\"".into(),
    ]));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn pull_request_bodies_without_their_close_line_are_refused_and_with_it_pass() {
    let w = World::new();
    w.body("pr.md", PR_BODY);
    w.body(
        "part.md",
        "What changed.\n\nPart of #5\n\nLeft: the second slice.\n",
    );
    w.body(
        "noclose.md",
        "What changed and why.\n\nFixes the thing in #5.\n",
    );
    let pr =
        |rest: &str| format!("gh pr create --repo o/r --head b --base main --title \"T\" {rest}");
    let refused: Vec<(String, &str)> = vec![
        (pr("--body-file noclose.md"), "Closes #N"),
        (pr("--body \"What changed. See #5.\""), "Closes #N"),
        (pr("--fill"), "--fill"),
        (
            "gh pr new --repo o/r --title \"T\" --body-file noclose.md".into(),
            "Closes #N",
        ),
        (
            "gh pr edit 7 --repo o/r --body-file noclose.md".into(),
            "Closes #N",
        ),
        ("gh pr edit 7 --repo o/r -bmissing".into(), "Closes #N"),
        (
            "gh pr edit 7 --repo o/r --body-file pr.md > pr.md".into(),
            "alone",
        ),
        (
            "gh pr edit 7 --repo o/r --body-file pr.md>pr.md".into(),
            "alone",
        ),
        (pr("--body-file pr.md --editor"), "--editor"),
    ];
    let mut wrong = w.all_refused("S-26", &refused);
    wrong.extend(w.all_pass(&[
        pr("--body-file pr.md"),
        pr("--body-file part.md"),
        "gh pr edit 7 --repo o/r --body-file pr.md".into(),
        "gh pr edit 7 --repo o/r --title \"x\"".into(),
        "gh pr edit 7 --repo o/r --add-label y".into(),
    ]));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn non_english_titles_and_bodies_are_refused_unless_the_project_says_otherwise() {
    let w = World::new();
    w.body("issue.md", BUILD);
    w.body("pr-ja.md", &format!("{JA}\n\nCloses #5\n"));
    w.body("pr.md", PR_BODY);
    let calls = |repo: &str| -> Vec<String> {
        vec![
            format!("gh issue create --repo {repo} --title \"{JA}\" --body-file issue.md"),
            format!(
                "gh pr create --repo {repo} --head b --base main --title \"T\" --body-file pr-ja.md"
            ),
            format!("gh pr edit 7 --repo {repo} --title \"{JA}\""),
        ]
    };
    let mut refused: Vec<(String, &str)> = calls("o/r")
        .into_iter()
        .map(|c| (c, "artifact language"))
        .collect();
    refused.push((
        format!("gh pr create --head b --base main --title \"{JA}\" --body-file pr.md"),
        "artifact language",
    ));
    let mut wrong = Vec::new();
    for (c, word) in &refused {
        wrong.extend(w.not_refused(c, "S-13", word, true));
    }
    wrong.extend(w.all_pass(&calls("o/jp")));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
