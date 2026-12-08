//! Issue 1533: the questions `makibad` writes itself reach the person in plain words.
//!
//! Each such entry is shown by `makiba status` and the screen's model in the person's language,
//! from fixed words chosen by what its writer stored; the question as it was asked and the entry's
//! own background stay one step away, and what a yes is about stays in view. The rows here hold
//! the context their writers store (`belt::stop`, `door::up_needs_person`); the refused step is
//! written by the real `AutoRefused::pass`. `makiba status` reads `state.db` by itself, so no
//! socket and no `makibad` is needed, and nothing waits on time.

use makiba::base::stub::Stub;
use makiba::daemon::auto_refused::AutoRefused;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

const TASK: &str = "r1-5";
/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;
const PARTS: [&str; 5] = ["question", "if_yes", "if_no", "recommend", "why"];
const PR: &str = "o/p#7";
const TEST_FILE: &str = "tests/old.rs";
const HELPER: &str = "tests/common/mod.rs changed after the test commit";
const LANGUAGE_ASKED: &str = "Approve the change to the language check of o/p#7: \
                              tools/check_language.py 100644 0123abc";
/// A refused step of several lines.
const STEP: &str = "cat <<EOF\nfirst line\nlast line\nEOF";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    /// An active range 1 of project `p`, its run `TASK`, and the conversation language `en`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        let project = w
            .ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                     brief_head, proposed_by, status, approved_by, approved_at)
                 VALUES (1, ?1, '[5]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                         '2026-12-07T00:00:00.000Z')",
                [project],
            )
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 1", [])
            .unwrap();
        let org = Org { _tmp: tmp, root, w };
        org.language("en");
        org
    }

    fn language(&self, code: &str) {
        self.w
            .append_event(&NewEvent {
                kind: "config_set",
                actor: Some("person"),
                payload: Some(
                    &json!({"project": "", "key": "conversation_language", "value": code}),
                ),
                ..Default::default()
            })
            .unwrap();
    }

    /// An escalated entry of `kind` holding `question` and `context`.
    fn entry(&self, kind: &str, question: &str, context: &Value) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, ?3, ?4, 'escalated')",
                rusqlite::params![TASK, kind, question, context.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// The stop `belt::stop` writes on `line` under `key`, with what its writer adds.
    fn stop(&self, line: &str, key: &str, question: &str, more: Value) -> i64 {
        let mut context = json!({
            "stop_line": line, "range_id": 1, "to": "person", "by": "makibad", "key": key,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why", "recommend_answer": "none",
        });
        for (k, v) in more.as_object().unwrap() {
            context[k] = v.clone();
        }
        self.entry("question", question, &context)
    }

    fn cli(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn status(&self) -> Value {
        serde_json::from_str(&self.cli(&["status", "--json"])).unwrap()
    }

    /// The lines of the status text about entry `id`, from its own line to the next entry's.
    fn lines(&self, id: i64) -> Vec<String> {
        let text = self.cli(&["status"]);
        let head = format!("  #{id} ");
        let mut out = Vec::new();
        for l in text.lines().skip_while(|l| !l.starts_with(&head)) {
            if !out.is_empty() && !l.starts_with("    ") {
                break;
            }
            out.push(l.to_string());
        }
        assert!(!out.is_empty(), "no entry {id}: {text}");
        out
    }
}

fn by_id(list: &Value, id: i64) -> Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id}: {list}"))
        .clone()
}

fn model_entry(status: &Value, id: i64, lang: &str) -> Value {
    // Alone: the entries of one pull request are one card (Issue 1681).
    let mut alone = status.clone();
    alone["pending"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] == id);
    let m = screen::model(&alone, NOW_MS, &Words::new(lang));
    by_id(&m["answers"]["entries"], id)
}

struct Case {
    id: i64,
    case: &'static str,
    /// The approved English question, filled.
    question: String,
    values: Vec<(&'static str, String)>,
    tests: Vec<&'static str>,
    shown: Vec<String>,
}

/// One entry of every case, as its writer stores it.
fn cases(org: &Org) -> Vec<Case> {
    let mut all = Vec::new();
    let mut add = |case, id, question: &str, values, tests, shown| {
        all.push(Case {
            id,
            case,
            question: question.to_string(),
            values,
            tests,
            shown,
        })
    };
    let pr = || vec![("pr", PR.to_string())];
    let range = || vec![("n", "1".to_string())];
    for (case, subject) in [("up", "up"), ("up_key", "approval_key")] {
        let id = org.entry(
            "question",
            "makiba up asked",
            &json!({"by": "makiba up", "subject": subject, "to": "person",
                    "background": "makiba up printed: a line", "if_yes": "asked yes",
                    "if_no": "asked no", "recommend": "Yes.", "why": "asked why"}),
        );
        let question = if case == "up" {
            "makiba could not finish starting. Will you do what its messages say and start it again?"
        } else {
            "The key that signs your approvals needs you. Will you do what the start-up messages say?"
        };
        add(case, id, question, vec![], vec![], vec![]);
    }
    let id = org.stop("ended", "ended:1", "asked", json!({}));
    add(
        "ended",
        id,
        "Approved work #1 ended because makiba could not read the project. No new task starts in it; tasks already running go on. Should new work be proposed once the project can be read again?",
        range(),
        vec![],
        vec![],
    );
    for (case, key, what) in [
        ("spent_tasks", "budget_tasks:1", "the number of tasks"),
        ("spent_hours", "budget_hours:1", "the time"),
    ] {
        let id = org.stop("budget", key, "asked", json!({}));
        let question = format!(
            "Approved work #1 has used up {what} you allowed, and some work is left. No new task starts in it; tasks already running go on. Should new work be proposed for the rest?"
        );
        add(case, id, &question, range(), vec![], vec![]);
    }
    for (case, key, reason, why) in [
        (
            "pause_gate",
            "pause:1:9",
            "the merge gate refused two pull requests of the range in a row",
            "The check before merging refused two changes in a row",
        ),
        (
            "pause_launch",
            "pause:1:10",
            "two launches of the range failed in a row",
            "Starting a task failed twice in a row",
        ),
    ] {
        let asked = format!("Range 1 of project p is paused by makibad: {reason}.");
        let id = org.stop("pause", key, &asked, json!({}));
        let question = format!(
            "{why}, so makiba is no longer starting new tasks in approved work #1. Tasks already running go on. Should new tasks start again?"
        );
        let values = vec![
            ("n", "1".to_string()),
            ("cmd", "makiba range resume 1".to_string()),
        ];
        add(case, id, &question, values, vec![], vec![]);
    }
    let id = org.stop("budget", "fixes:r1-5:3", "asked", json!({"pr": PR}));
    add(
        "fixes",
        id,
        "The change o/p#7 has needed as many fixes as the limit you set. Should the work go on?",
        pr(),
        vec![],
        vec![],
    );
    let id = org.stop(
        "gate",
        "gate-read:o/p#7@aaaa",
        "asked",
        json!({"pr": PR, "unavailable": true}),
    );
    add(
        "gate_read",
        id,
        "makiba could not read o/p#7 from GitHub, so it was not checked. Should the merge be tried again later?",
        pr(),
        vec![],
        vec![],
    );
    let refused = "The check before merging refused o/p#7 (the reason is shown below). Should it go in as it is?";
    // The reason is in the question as it was asked, which stays in view.
    let reason = || vec!["asked".to_string()];
    let id = org.stop("gate", "gate:o/p#7@aaaa", "asked", json!({"pr": PR}));
    add("gate", id, refused, pr(), vec![], reason());
    let id = org.stop(
        "gate",
        "gate:o/p#7@bbbb#12ab",
        "asked",
        json!({"pr": PR, "pass": {"case_sum": "12ab"}, "verdict": "rejected"}),
    );
    // The command names the entry, not the range.
    assert_ne!(id, 1);
    let values = vec![("pr", PR.to_string()), ("id", id.to_string())];
    add("gate_pass", id, refused, values, vec![], reason());
    let id = org.stop(
        "gate",
        "language:o/p#7@aaaa",
        LANGUAGE_ASKED,
        json!({"pr": PR}),
    );
    add(
        "language",
        id,
        "o/p#7 changes the check on which languages may be used. Do you allow exactly the change shown below?",
        pr(),
        vec![],
        vec![LANGUAGE_ASKED.to_string()],
    );
    let id = org.stop(
        "tests",
        "tests:o/p#7@aaaa",
        "asked tests",
        json!({"pr": PR, "tests": [TEST_FILE], "helpers": []}),
    );
    add(
        "tests",
        id,
        "o/p#7 changes tests that already existed (listed below). Should it go in?",
        pr(),
        vec![TEST_FILE],
        vec![],
    );
    let id = org.stop(
        "tests",
        "tests:o/p#7@aaaa#cd",
        "asked helpers",
        json!({"pr": PR, "tests": [TEST_FILE], "helpers": [HELPER]}),
    );
    add(
        "test_files",
        id,
        "o/p#7 changes test files in a way only a person can judge (listed below). Should it go in?",
        pr(),
        vec![TEST_FILE],
        vec![HELPER.to_string()],
    );
    let id = org.stop(
        "decision",
        "ahead-dropped:r1-5:42:0",
        "asked",
        json!({"kind": "order", "ahead_task": TASK, "ahead_issue": 42}),
    );
    add(
        "ahead",
        id,
        "A task waits for the work on Issue #42, which will not arrive as things are. Should it go on without it?",
        vec![("n", "42".to_string())],
        vec![],
        vec![],
    );
    let (id, asked) = refused_step(org);
    add(
        "auto",
        id,
        "Claude Code's safety check refused a step of the work (shown whole below). Should the same step be tried once more?",
        vec![],
        vec![],
        asked.lines().map(String::from).collect(),
    );
    let asked = "Auto mode refused a step of task r1-5 again after your yes: Bash: ls. End?";
    let id = org.stop(
        "auto_mode",
        "auto_mode:r1-5:99",
        asked,
        json!({"again": true}),
    );
    add(
        "auto_again",
        id,
        "Claude Code's safety check refused the same step again (shown whole below). Should this task be ended and its work started again as a new task?",
        vec![],
        vec![],
        vec![asked.to_string()],
    );
    all
}

/// The entry the real pass writes for a refused step the worker reported, and its question.
fn refused_step(org: &Org) -> (i64, String) {
    let state = org.root.join("state");
    let records = state.join("git-hooks/auto-refused").join(TASK);
    std::fs::create_dir_all(&records).unwrap();
    // Refused at the epoch, so before the report whatever the clock says.
    let record = json!({"tool_use_id": "toolu_1", "at_ms": 0, "tool": "Bash", "step": STEP,
                        "reason": "[Some Kind]"});
    std::fs::write(records.join("toolu_1.json"), record.to_string()).unwrap();
    let run: i64 = org
        .w
        .conn()
        .query_row("SELECT id FROM runs", [], |r| r.get(0))
        .unwrap();
    let worker = issue_key(&org.w, Role::Worker, &format!("w-{TASK}"), Some(run), None).unwrap();
    issue_key(&org.w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let args = json!({"state": "blocked", "task": TASK,
                      "text": format!("Auto mode refused:\n```\n{STEP}\n```")});
    door.handle(Some(&worker), "report", args, None, true)
        .unwrap_or_else(|e| panic!("{:?}", e.kind));
    AutoRefused::new(&state).pass(&org.w).unwrap();
    org.w
        .conn()
        .query_row(
            "SELECT id, question FROM pending ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

/// The five parts of `c` in `lang`, from the wording files.
fn words(c: &Case, lang: &str) -> Vec<String> {
    let w = Words::new(lang);
    PARTS
        .iter()
        .map(|part| {
            let key = format!("own.{}.{part}", c.case);
            let text = w.fill(&key, &c.values);
            assert_ne!(text, key, "no words for {key}");
            assert!(!text.contains('{'), "{key} is not filled: {text}");
            text
        })
        .collect()
}

#[test]
fn every_question_of_makibads_own_is_worded_in_the_persons_language() {
    let org = Org::new();
    let all = cases(&org);
    let english = org.status();
    for c in &all {
        let p = by_id(&english["pending"], c.id);
        let plain = &p["plain"];
        assert_eq!(plain["question"], json!(c.question), "{}: {p}", c.case);
        for (part, text) in PARTS.iter().zip(words(c, "en")) {
            assert_eq!(plain[*part], json!(text), "{} {part}: {p}", c.case);
        }
        assert_eq!(plain["tests"], json!(c.tests), "{}: {p}", c.case);
        assert_eq!(plain["shown"], json!(c.shown), "{}: {p}", c.case);
        // The question and its context stay as they were written.
        assert_ne!(p["question"], plain["question"], "{p}");
        assert_ne!(p["context"]["if_yes"], plain["if_yes"], "{p}");
    }
    let pause = all.iter().find(|c| c.case == "pause_gate").unwrap().id;
    assert_eq!(
        by_id(&english["pending"], pause)["plain"]["if_yes"],
        json!("Answering alone starts nothing: use the command makiba range resume 1 yourself.")
    );

    org.language("ja");
    let japanese = org.status();
    for c in &all {
        let p = by_id(&japanese["pending"], c.id);
        for ((part, ja), en) in PARTS.iter().zip(words(c, "ja")).zip(words(c, "en")) {
            assert_ne!(ja, en, "{} {part} has no Japanese", c.case);
            assert_eq!(p["plain"][*part], json!(ja), "{} {part}: {p}", c.case);
            // The screen words it in its own language, whatever status was read in. What stays
            // in view comes after the question, from its second line on.
            for (read, lang, text) in [(&english, "ja", &ja), (&japanese, "en", &en)] {
                let e = model_entry(read, c.id, lang);
                let shown = e[*part].as_str().unwrap_or_default();
                let shown = shown.split('\n').next().unwrap_or_default();
                assert_eq!(shown, text, "{} {part}: {e}", c.case);
            }
        }
    }
    // The owner's Japanese, written as escapes (tools/check_language.py).
    let of = |case: &str, part: &str| {
        let id = all.iter().find(|c| c.case == case).unwrap().id;
        (id, by_id(&japanese["pending"], id)["plain"][part].clone())
    };
    assert_eq!(
        of("language", "if_yes").1,
        json!(
            "\u{3053}\u{306e}\u{5909}\u{66f4}\u{306e}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{3092}\u{8a8d}\u{3081}\u{307e}\u{3059}\u{3002}\u{6709}\u{52b9}\u{306a}\u{306e}\u{306f}\u{3042}\u{306a}\u{305f}\u{81ea}\u{8eab}\u{306e}\u{56de}\u{7b54}\u{3060}\u{3051}\u{3067}\u{3001}\u{7a93}\u{53e3}\u{304c}\u{4ee3}\u{308f}\u{308a}\u{306b}\u{4f1d}\u{3048}\u{305f}\u{56de}\u{7b54}\u{306f}\u{7121}\u{52b9}\u{3067}\u{3059}\u{3002}"
        )
    );
    let (id, if_yes) = of("gate_pass", "if_yes");
    assert_eq!(
        if_yes,
        json!(format!(
            "\u{56de}\u{7b54}\u{3060}\u{3051}\u{3067}\u{306f}\u{901a}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{3054}\u{81ea}\u{8eab}\u{3067} makiba pass {id} \u{3092}\u{5b9f}\u{884c}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}\u{7a93}\u{53e3}\u{304c}\u{3082}\u{3046}\u{4e00}\u{5ea6}\u{30de}\u{30fc}\u{30b8}\u{3092}\u{4f9d}\u{983c}\u{3057}\u{3001}\u{305d}\u{306e}\u{4e00}\u{56de}\u{3060}\u{3051}\u{901a}\u{308a}\u{307e}\u{3059}\u{3002}"
        ))
    );
}

#[test]
fn what_a_yes_is_about_stays_in_view_and_the_rest_one_step_away() {
    let org = Org::new();
    let all = cases(&org);
    let status = org.status();
    for c in &all {
        let p = by_id(&status["pending"], c.id);
        let asked = p["question"].as_str().unwrap();
        let background = p["context"]["background"].as_str().unwrap();
        let w = words(c, "en");

        // `makiba status`: the plain question, what stays in view, then the question as it was
        // asked (unless it is already in view) and the entry's own background.
        let mut want = vec![format!("  #{} escalated (task {TASK}): {}", c.id, w[0])];
        if !c.tests.is_empty() {
            want.push(format!("    {}", c.tests.join(", ")));
        }
        want.extend(c.shown.iter().map(|l| format!("    {l}")));
        let first = asked.lines().next().unwrap();
        if c.shown.first().map(String::as_str) != Some(first) {
            want.push(format!("    background: {first}"));
        }
        want.push(format!("    background: {background}"));
        want.push(format!("    if yes: {}", w[1]));
        want.push(format!("    if no: {}", w[2]));
        want.push(format!("    recommend: {} - {}", w[3], w[4]));
        assert_eq!(org.lines(c.id), want, "{}", c.case);

        // The screen: the same under the question, the rest in the folded background.
        let mut question = vec![w[0].clone()];
        if !c.tests.is_empty() {
            question.push(c.tests.join(", "));
        }
        question.extend(c.shown.clone());
        let e = model_entry(&status, c.id, "en");
        assert_eq!(e["question"], json!(question.join("\n")), "{}: {e}", c.case);
        assert_eq!(
            e["background"],
            json!(format!("{asked}\n{background}")),
            "{}: {e}",
            c.case
        );
    }
    // The refused step is whole, and once.
    let auto = all.iter().find(|c| c.case == "auto").unwrap();
    let text = org.lines(auto.id).join("\n");
    for line in STEP.lines().skip(1) {
        let line = format!("    {line}");
        assert_eq!(text.lines().filter(|l| *l == line).count(), 1, "{text}");
    }
}

/// Controls: what holds before the change too.
#[test]
fn another_entry_is_shown_as_it_was_asked() {
    let org = Org::new();
    // The secretary's question of a range task: `escalate` writes its line, never `by`.
    let secretary = org.entry(
        "question",
        "May it go on?",
        &json!({"stop_line": "decision", "range_id": 1, "to": "person", "background": "B"}),
    );
    // A merge entry of makibad is not one of these.
    let merge = org.entry(
        "merge",
        "Merge o/p#7 yourself on GitHub",
        &json!({"by": "makibad", "hand": true, "stop_line": "gate", "key": "gate:o/p#7@aaaa",
                "repo": "o/p", "pr": 7}),
    );
    // A stop that lacks what its words need.
    let lacking = org.stop("gate", "gate:o/p#7@aaaa", "asked", json!({}));
    let status = org.status();
    for id in [secretary, merge, lacking] {
        let p = by_id(&status["pending"], id);
        assert_eq!(p["plain"], Value::Null, "{p}");
    }
    assert_eq!(
        org.lines(secretary),
        [
            format!("  #{secretary} escalated (task {TASK}): May it go on?"),
            "    background: B".to_string(),
        ]
    );
}
