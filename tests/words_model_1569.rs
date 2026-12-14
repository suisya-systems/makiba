//! Issue 1569: `makibad` has a light model write the words of an Issue, a title and a summary in
//! the person's language, in one short call that ends. The secretary no longer writes them.
//!
//! The pass is driven in this process with a stand-in `gh`, a stand-in boundary that runs what
//! follows `--`, and a stand-in model program, so no `makibad` runs. That the real boundary hides
//! files is claimed by the tests of the second reader, whose mount plan the call uses. The sample
//! words are Japanese, written as JSON escapes: only words in the conversation language are
//! recorded (Issue 2147).
//!
//! Nothing here waits for a time: a loop ends on what the pass or a stand-in did, and its limit
//! is only the watchdog of a hang.

mod common;

use makiba::daemon::prepare::Places;
use makiba::daemon::review::Programs;
use makiba::daemon::translate::{Translate, setting};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::status_local;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(120);
const NOW_MS: i64 = 1_795_514_400_000;

/// The stand-in model. It records what it was given. A title with a word in capitals chooses how
/// it behaves, until the file `fixed` is there.
const MODEL: &str = r#"#!/bin/sh
log='@LOG@'
input=$(cat)
n=$(printf '%s\n' "$input" | sed -n 's/^BODY-\([0-9]*\)$/\1/p')
echo "$n" >> "$log/calls"
printf '%s\n' "$@" > "$log/args-$n"
printf '%s\n' "$input" > "$log/stdin-$n"
ls -A . > "$log/cwd-$n"
(cd "$HOME" && find . -type f) > "$log/home-$n"
title='\\u984c '"$n"
summary='\\u8981\\u7d04'
if [ ! -f "$log/fixed" ]; then
  case "$input" in
    *FAILS*) exit 1 ;;
    *PROSE*) printf '{"is_error":false,"result":"Here is the title"}\n'; exit 0 ;;
    *LONG*) title='\\u984c'$(printf '%0121d' 0) ;;
    *ENGLISH*) title='Own title'; summary='Own summary' ;;
    *HALF*) summary='Own summary' ;;
    *CYRILLIC*) title='\\u984c \\u043f\\u0440' ;;
  esac
fi
case "$input" in
  *NAMED*) title='makiba \\u984c'; summary='\\u8981\\u7d04 makiba' ;;
esac
case "$input" in
  *HOLD*)
    : > "$log/holding"
    while [ ! -f "$log/release" ]; do sleep 0.02; done ;;
esac
printf '{"is_error":false,"result":"{\\"title\\":\\"%s\\",\\"summary\\":\\"%s\\"}"}\n' "$title" "$summary"
"#;

const GH: &str = r#"#!/bin/sh
log='@LOG@'
echo "$*" >> "$log/gh"
if [ -f "$log/gh-hang" ]; then
  echo $$ > "$log/gh-pid.new"
  mv "$log/gh-pid.new" "$log/gh-pid"
  exec sleep 600
fi
printf '{"body":"BODY-%s\\nThe body."}\n' "$3"
"#;

const BOUNDARY: &str = r#"#!/bin/sh
while [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

struct Org {
    _tmp: tempfile::TempDir,
    state: PathBuf,
    log: PathBuf,
    w: StateWriter,
}

impl Org {
    /// The project `acme` (GitHub `Acme/Widget`), with the conversation language `ja`.
    fn new() -> Org {
        let tmp = common::exe::private_folder("words-model-");
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let (state, bin, log) = (root.join("state"), root.join("bin"), root.join("log"));
        for d in [&state, &bin, &log] {
            std::fs::create_dir_all(d).unwrap();
        }
        for (name, script) in [("claude", MODEL), ("gh", GH), ("bwrap", BOUNDARY)] {
            common::exe::write(
                &bin.join(name),
                script.replace("@LOG@", &log.to_string_lossy()),
            );
        }
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/Acme/Widget"))
            .unwrap();
        let org = Org {
            _tmp: tmp,
            state,
            log,
            w,
        };
        org.set("", "conversation_language", "ja");
        org
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.log.parent().unwrap().join("bin").join(name)
    }

    fn pass_of(&self, model: Option<String>) -> Translate {
        let programs = Programs {
            other: self.bin("no-codex"),
            same: self.bin("claude"),
            boundary: self.bin("bwrap"),
        };
        Translate::new(
            Places::from_env(&self.state),
            programs,
            self.bin("gh").to_string_lossy().into_owned(),
            model,
        )
        .without_waits()
    }

    fn translate(&self) -> Translate {
        self.pass_of(setting(None))
    }

    /// One job from its choice to its end; false when the pass chose none.
    fn one(&self, t: &mut Translate) -> bool {
        t.pass(&self.w).unwrap();
        if !t.busy() {
            return false;
        }
        self.finish(t);
        true
    }

    fn finish(&self, t: &mut Translate) {
        let started = Instant::now();
        while t.busy() {
            assert!(started.elapsed() < WATCHDOG, "the job hangs");
            std::thread::sleep(Duration::from_millis(5));
            t.pass(&self.w).unwrap();
        }
    }

    /// Run the pass until it has nothing to choose.
    fn all(&self, t: &mut Translate) {
        let mut jobs = 0;
        while self.one(t) {
            jobs += 1;
            assert!(jobs < 50, "the pass chooses without end");
        }
    }

    /// Drive `t` until the stand-in made the file `name`.
    fn until(&self, t: &mut Translate, name: &str) {
        let started = Instant::now();
        while !self.log.join(name).exists() {
            assert!(started.elapsed() < WATCHDOG, "no {name}");
            t.pass(&self.w).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("secretary"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap()
    }

    fn set(&self, project: &str, key: &str, value: &str) {
        self.event(
            "config_set",
            json!({"project": project, "key": key, "value": value}),
        );
    }

    /// A triage scan with these candidates and left-out Issues.
    fn scan(&self, candidates: &[(i64, &str)], left_out: &[(i64, &str)]) {
        let candidates: Vec<Value> = candidates
            .iter()
            .map(|(n, title)| {
                json!({"repo": "acme/widget", "issue": n, "title": title, "clause_id": "G1",
                       "clause_heading": "Goal", "why": "priority medium", "size": "S",
                       "size_estimated": true, "recommended": false, "forwarded": false})
            })
            .collect();
        let left_out: Vec<Value> = left_out
            .iter()
            .map(|(n, title)| {
                json!({"project": "acme", "repo": "acme/widget", "issue": n, "title": title,
                       "kind": "put_aside", "reason": "put aside"})
            })
            .collect();
        self.event(
            "work_discovery_scanned",
            json!({"trigger": "interval", "status": "candidates_found", "error": null,
                   "candidate_count": candidates.len(), "truncated_count": 0,
                   "input_truncated": "", "candidates": candidates,
                   "candidates_not_recorded": 0, "left_out": left_out,
                   "left_out_not_recorded": 0}),
        );
    }

    /// A proposed range whose newest complete read has the one candidate `issue`.
    fn range(&self, issue: i64, title: &str) {
        let c = self.w.conn();
        c.execute(
            "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                 proposed_by, status)
             VALUES ((SELECT id FROM projects WHERE slug = 'acme'), ?1, 1, 5, 'Brief head.',
                     'secretary', 'proposed')",
            params![json!([issue]).to_string()],
        )
        .unwrap();
        let id = c.last_insert_rowid();
        let read = self.event(
            "range_read",
            json!({"range_id": id, "complete": true, "through": 0}),
        );
        c.execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body,
               admitted) VALUES (?1, ?2, 0, ?3, ?4, 'The body.', 1)",
            params![id, read, issue, title],
        )
        .unwrap();
    }

    /// A run not closed that works on `issue`.
    fn run(&self, task: &str, issue: i64, title: &str) {
        let reference = format!("acme#{issue}");
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "acme",
                title: Some(title),
                status: Some("in_use"),
                issue_refs: Some(&[reference.as_str()]),
                ..Default::default()
            })
            .unwrap();
    }

    /// Every record, oldest first: (actor, payload).
    fn records(&self) -> Vec<(String, Value)> {
        let mut st = self
            .w
            .conn()
            .prepare(
                "SELECT actor, payload_json FROM events WHERE kind = 'issue_words_set'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (actor, p) = r.unwrap();
                (actor, serde_json::from_str(&p).unwrap())
            })
            .collect()
    }

    /// (the Issue, the title its words were written for) of every record, by Issue.
    fn written_for(&self) -> Vec<(i64, String)> {
        let mut all: Vec<(i64, String)> = self
            .records()
            .iter()
            .map(|(_, p)| {
                (
                    p["issue"].as_i64().unwrap(),
                    p["for_title"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        all.sort();
        all
    }

    fn correction(&self, issue: i64, for_title: &str) {
        self.event(
            "issue_words_set",
            json!({"repo": "Acme/Widget", "issue": issue, "language": "ja",
                   "for_title": for_title, "title": "Corrected", "summary": "Corrected"}),
        );
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.log.join(name)).unwrap_or_default()
    }

    fn calls(&self) -> usize {
        self.read("calls").lines().count()
    }

    fn touch(&self, name: &str) {
        std::fs::write(self.log.join(name), "").unwrap();
    }
}

fn titles(all: &[(i64, &str)]) -> Vec<(i64, String)> {
    all.iter().map(|(n, t)| (*n, t.to_string())).collect()
}

#[test]
fn every_issue_status_names_gets_words_once_for_the_title_it_is_shown_with() {
    let org = Org::new();
    // Issue 3 was read by the range first and by the scan after it; Issue 1 also has a run with
    // another title; Issue 4 is only a run's.
    org.range(3, "Old title 3");
    org.scan(
        &[(1, "English title 1"), (3, "English title 3")],
        &[(2, "English title 2")],
    );
    org.run("t-1", 1, "Task wording of 1");
    org.run("t-4", 4, "English title 4");
    let mut t = org.translate();
    org.all(&mut t);
    assert_eq!(
        org.written_for(),
        titles(&[
            (1, "English title 1"),
            (2, "English title 2"),
            (3, "English title 3"),
            (4, "English title 4"),
        ])
    );
    for (actor, p) in org.records() {
        assert_eq!(actor, "makibad");
        assert_eq!(p["language"], "ja", "{p}");
        assert!(
            p["repo"]
                .as_str()
                .unwrap()
                .eq_ignore_ascii_case("acme/widget"),
            "{p}"
        );
        assert_eq!(p["title"], format!("\u{984c} {}", p["issue"]), "{p}");
        assert_eq!(p["summary"], "\u{8981}\u{7d04}", "{p}");
    }
    assert_eq!(org.calls(), 4);
    // Only the body is read from GitHub: the title is the one the person is shown.
    for line in org.read("gh").lines() {
        assert!(line.ends_with("--json body"), "{line}");
        assert!(
            line.to_lowercase()
                .contains("--repo github.com/acme/widget"),
            "{line}"
        );
    }

    let status = status_local::read(&org.state.join("state.db")).unwrap();
    let model = screen::model(&status, NOW_MS, &Words::new("ja"));
    let row = model["ready"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["issue"] == json!(1))
        .unwrap();
    assert_eq!(row["title"], "\u{984c} 1", "{row}");
    assert_eq!(row["original"], "English title 1", "{row}");
}

#[test]
fn the_call_has_the_text_on_its_input_and_nothing_to_act_with() {
    let org = Org::new();
    org.scan(&[(1, "English title 1")], &[]);
    org.all(&mut org.translate());
    let args: Vec<String> = org.read("args-1").lines().map(String::from).collect();
    let after = |flag: &str| {
        let at = args
            .iter()
            .position(|a| a == flag)
            .unwrap_or_else(|| panic!("no {flag}: {args:?}"));
        args[at + 1].as_str()
    };
    assert_eq!(args[0], "-p");
    assert_eq!(after("--model"), "haiku");
    assert_eq!(after("--tools"), "");
    assert_eq!(after("--mcp-config"), r#"{"mcpServers":{}}"#);
    assert_eq!(after("--permission-mode"), "dontAsk");
    assert!(after("--system-prompt").contains("`ja`"), "{args:?}");
    assert!(args.iter().any(|a| a == "--strict-mcp-config"), "{args:?}");
    assert!(!args.iter().any(|a| a == "--settings"), "{args:?}");
    for text in ["BODY-1", "English title 1"] {
        assert!(org.read("stdin-1").contains(text), "{text}");
        assert!(!args.iter().any(|a| a.contains(text)), "{text}: {args:?}");
    }
    assert_eq!(org.read("cwd-1"), "", "the working folder is empty");
    for file in org.read("home-1").lines() {
        assert_eq!(file, "./.claude/.credentials.json", "only the login");
    }

    assert_eq!(setting(None).as_deref(), Some("haiku"));
    assert_eq!(setting(Some("")).as_deref(), Some("haiku"));
    assert_eq!(setting(Some("sonnet")).as_deref(), Some("sonnet"));
    assert_eq!(setting(Some("off")), None);
}

#[test]
fn a_failed_call_writes_nothing_holds_no_other_back_and_is_tried_again() {
    let org = Org::new();
    org.scan(
        &[
            (1, "FAILS 1"),
            (2, "PROSE 2"),
            (3, "LONG 3"),
            (4, "English title 4"),
        ],
        &[],
    );
    let mut t = org.translate();
    for _ in 0..4 {
        assert!(org.one(&mut t));
    }
    assert_eq!(org.written_for(), titles(&[(4, "English title 4")]));
    assert_eq!(org.calls(), 4);
    org.touch("fixed");
    org.all(&mut t);
    assert_eq!(
        org.written_for(),
        titles(&[
            (1, "FAILS 1"),
            (2, "PROSE 2"),
            (3, "LONG 3"),
            (4, "English title 4"),
        ])
    );
}

#[test]
fn words_not_in_the_conversation_language_are_not_kept_and_are_asked_again() {
    let org = Org::new();
    org.scan(
        &[
            (1, "ENGLISH 1"),
            (2, "CYRILLIC 2"),
            (3, "HALF 3"),
            (4, "NAMED 4"),
        ],
        &[],
    );
    let mut t = org.translate();
    for _ in 0..4 {
        assert!(org.one(&mut t));
    }
    // A Latin name among the Japanese is kept.
    assert_eq!(org.written_for(), titles(&[(4, "NAMED 4")]));
    assert_eq!(org.calls(), 4);
    org.touch("fixed");
    org.all(&mut t);
    assert_eq!(
        org.written_for(),
        titles(&[
            (1, "ENGLISH 1"),
            (2, "CYRILLIC 2"),
            (3, "HALF 3"),
            (4, "NAMED 4"),
        ])
    );
}

#[test]
fn no_call_where_no_words_are_needed() {
    let org = Org::new();
    org.scan(&[(1, "English title 1")], &[]);
    // Turned off.
    assert!(!org.one(&mut org.pass_of(setting(Some("off")))));
    let mut t = org.translate();
    // The two languages are the same.
    org.set("", "conversation_language", "en");
    assert!(!org.one(&mut t));
    org.set("", "conversation_language", "ja");
    org.set("acme", "artifact_language", "ja");
    assert!(!org.one(&mut t));
    org.set("acme", "artifact_language", "en");
    // The words are there.
    org.correction(1, "English title 1");
    assert!(!org.one(&mut t));
    assert_eq!(org.calls(), 0);
    assert_eq!(org.read("gh"), "");
}

#[test]
fn words_written_or_a_title_read_while_a_call_is_out_stay() {
    // The same title corrected, a newer title corrected, and a newer title with no words.
    for (newer, corrected) in [
        (None, Some("HOLD 1")),
        (Some("Renamed 1"), Some("Renamed 1")),
        (Some("Renamed 1"), None),
    ] {
        let org = Org::new();
        org.scan(&[(1, "HOLD 1")], &[]);
        let mut t = org.translate();
        org.until(&mut t, "holding");
        if let Some(title) = newer {
            org.scan(&[(1, title)], &[]);
        }
        if let Some(title) = corrected {
            org.correction(1, title);
        }
        org.touch("release");
        org.finish(&mut t);
        let written: Vec<(String, Value)> = org
            .records()
            .into_iter()
            .filter(|(actor, _)| actor == "makibad")
            .collect();
        assert!(written.is_empty(), "{newer:?} {corrected:?} {written:?}");
    }
}

#[test]
fn a_stop_ends_a_read_of_github_that_hangs() {
    let org = Org::new();
    org.scan(&[(1, "English title 1")], &[]);
    org.touch("gh-hang");
    let mut t = org.translate();
    org.until(&mut t, "gh-pid");
    let pid = org.read("gh-pid").trim().to_string();
    let of = Path::new("/proc").join(&pid).join("stat");
    drop(t);
    // Gone, or ended and not yet waited for.
    let started = Instant::now();
    while std::fs::read_to_string(&of).is_ok_and(|s| !s.contains(") Z ")) {
        assert!(started.elapsed() < WATCHDOG, "the read is still running");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(org.calls(), 0);
}
