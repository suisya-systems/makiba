//! Issue 1552: the merge entries say in plain words what yes and no do.
//!
//! A merge to approve, one that asks for the person's signature and a hand-merge request are
//! shown by `makiba status` in the person's language from fixed words, and the screen's model
//! sends what yes and no do beside each. What is stored, what is signed and the approve control
//! are as before, and an entry that lacks what its words need is shown as it was asked.
//!
//! The rows hold the context their writers store (`door::merge_entry_context`,
//! `belt::hand_merge`). `makiba status` reads `state.db` by itself, so no socket and no
//! `makibad` is needed, and nothing waits on time. The Japanese is written as escapes:
//! tools/check_language.py allows none here.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;
const REPO: &str = "o/r";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const APPROVAL: &str = "approval words to sign\n";
const REASON: &str = "passed: reason words of the gate";
const TOLD: &str = "It changes the program of a runbook.";

const MERGE_YES: [&str; 2] = [
    "makiba checks it once more and then merges it, or puts it in GitHub's merge queue. If that check finds something new, or the check or GitHub refuses it, nothing is merged.",
    "makiba \u{304c}\u{3082}\u{3046}\u{4e00}\u{5ea6}\u{78ba}\u{8a8d}\u{3057}\u{3066}\u{304b}\u{3089}\u{3001}\u{30de}\u{30fc}\u{30b8}\u{3059}\u{308b}\u{304b} GitHub \u{306e}\u{30de}\u{30fc}\u{30b8}\u{30ad}\u{30e5}\u{30fc}\u{306b}\u{5165}\u{308c}\u{307e}\u{3059}\u{3002}\u{78ba}\u{8a8d}\u{3067}\u{65b0}\u{3057}\u{3044}\u{6307}\u{6458}\u{304c}\u{51fa}\u{305f}\u{5834}\u{5408}\u{3084}\u{3001}\u{78ba}\u{8a8d}\u{304b} GitHub \u{3067}\u{65ad}\u{3089}\u{308c}\u{305f}\u{5834}\u{5408}\u{306f}\u{3001}\u{4f55}\u{3082}\u{30de}\u{30fc}\u{30b8}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}",
];
const MERGE_NO: [&str; 2] = [
    "Nothing is merged, and the secretary is told not to ask again for this version unless you say so. To refuse: {cmd}",
    "\u{4f55}\u{3082}\u{30de}\u{30fc}\u{30b8}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{7a93}\u{53e3}\u{306b}\u{306f}\u{3001}\u{6307}\u{793a}\u{304c}\u{306a}\u{3044}\u{9650}\u{308a}\u{3053}\u{306e}\u{30d0}\u{30fc}\u{30b8}\u{30e7}\u{30f3}\u{306b}\u{3064}\u{3044}\u{3066}\u{6539}\u{3081}\u{3066}\u{5c0b}\u{306d}\u{306a}\u{3044}\u{3088}\u{3046}\u{4f1d}\u{3048}\u{307e}\u{3059}\u{3002}\u{65ad}\u{308b}\u{306b}\u{306f}: {cmd}",
];
/// What the model says of a refusal: the same, without the command.
const MERGE_NO_SCREEN: [&str; 2] = [
    "Nothing is merged, and the secretary is told not to ask again for this version unless you say so.",
    "\u{4f55}\u{3082}\u{30de}\u{30fc}\u{30b8}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{7a93}\u{53e3}\u{306b}\u{306f}\u{3001}\u{6307}\u{793a}\u{304c}\u{306a}\u{3044}\u{9650}\u{308a}\u{3053}\u{306e}\u{30d0}\u{30fc}\u{30b8}\u{30e7}\u{30f3}\u{306b}\u{3064}\u{3044}\u{3066}\u{6539}\u{3081}\u{3066}\u{5c0b}\u{306d}\u{306a}\u{3044}\u{3088}\u{3046}\u{4f1d}\u{3048}\u{307e}\u{3059}\u{3002}",
];
const SIGN_YES: [&str; 2] = [
    "It could not pass one required check because of what it changes, so you sign for it with your approval key. The secretary then has the check tried again, and once it passes, it can be merged without asking you again. If makiba finds that your signature is no longer needed, approving merges it at once.",
    "\u{5909}\u{66f4}\u{306e}\u{5185}\u{5bb9}\u{4e0a}\u{3001}\u{5fc5}\u{9808}\u{306e}\u{78ba}\u{8a8d}\u{306e}\u{4e00}\u{3064}\u{306b}\u{5408}\u{683c}\u{3067}\u{304d}\u{306a}\u{304b}\u{3063}\u{305f}\u{305f}\u{3081}\u{3001}\u{627f}\u{8a8d}\u{7528}\u{306e}\u{9375}\u{3067}\u{7f72}\u{540d}\u{3057}\u{307e}\u{3059}\u{3002}\u{305d}\u{306e}\u{5f8c}\u{3001}\u{7a93}\u{53e3}\u{304c}\u{78ba}\u{8a8d}\u{3092}\u{3084}\u{308a}\u{76f4}\u{3055}\u{305b}\u{3001}\u{5408}\u{683c}\u{3059}\u{308c}\u{3070}\u{3001}\u{6539}\u{3081}\u{3066}\u{5c0b}\u{306d}\u{308b}\u{3053}\u{3068}\u{306a}\u{304f}\u{30de}\u{30fc}\u{30b8}\u{3067}\u{304d}\u{308b}\u{3088}\u{3046}\u{306b}\u{306a}\u{308a}\u{307e}\u{3059}\u{3002}\u{7f72}\u{540d}\u{304c}\u{3082}\u{3046}\u{5fc5}\u{8981}\u{306a}\u{3044}\u{3068} makiba \u{304c}\u{5224}\u{65ad}\u{3057}\u{305f}\u{5834}\u{5408}\u{306f}\u{3001}\u{627f}\u{8a8d}\u{3059}\u{308b}\u{3068}\u{3059}\u{3050}\u{306b}\u{30de}\u{30fc}\u{30b8}\u{3055}\u{308c}\u{307e}\u{3059}\u{3002}",
];
const HAND_YES: [&str; 2] = [
    "Once merged, work goes on by itself.",
    "\u{30de}\u{30fc}\u{30b8}\u{3059}\u{308c}\u{3070}\u{81ea}\u{52d5}\u{3067}\u{6b21}\u{306b}\u{9032}\u{307f}\u{307e}\u{3059}\u{3002}",
];
const HAND_NO: [&str; 2] = [
    "Nothing is merged. This request takes no answer: if you do not want the change, tell the secretary.",
    "\u{4f55}\u{3082}\u{30de}\u{30fc}\u{30b8}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{3053}\u{306e}\u{4f9d}\u{983c}\u{306b}\u{306f}\u{56de}\u{7b54}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3002}\u{3053}\u{306e}\u{5909}\u{66f4}\u{3092}\u{53d6}\u{308a}\u{8fbc}\u{307e}\u{306a}\u{3044}\u{5834}\u{5408}\u{306f}\u{3001}\u{7a93}\u{53e3}\u{306b}\u{4f1d}\u{3048}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
];
const MERGE_ASK: [&str; 2] = [
    "Should {pr} be merged?",
    "{pr} \u{3092}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3059}\u{304b}?",
];
const SIGN_ASK: [&str; 2] = [
    "Should {pr} be merged with your signature?",
    "{pr} \u{3092}\u{7f72}\u{540d}\u{3064}\u{304d}\u{3067}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{307e}\u{3059}\u{304b}?",
];
const HAND_ASK: [&str; 2] = [
    "Please merge {pr} yourself on GitHub.",
    "{pr} \u{306f}\u{3054}\u{81ea}\u{8eab}\u{3067} GitHub \u{3067}\u{30de}\u{30fc}\u{30b8}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
];
const NO_TEST: [&str; 2] = [
    "It declares no acceptance test, so makiba cannot land it.",
    "\u{53d7}\u{3051}\u{5165}\u{308c}\u{30c6}\u{30b9}\u{30c8}\u{306e}\u{5ba3}\u{8a00}\u{304c}\u{306a}\u{3044}\u{305f}\u{3081}\u{3001}makiba \u{3067}\u{306f}\u{30de}\u{30fc}\u{30b8}\u{3067}\u{304d}\u{307e}\u{305b}\u{3093}\u{3002}",
];
const TWO_WARNINGS: [&str; 2] = ["2 warnings", "\u{8b66}\u{544a} 2 \u{4ef6}"];

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            title: Some("Task title words"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        Org { _tmp: tmp, root, w }
    }

    fn event(&self, kind: &str, payload: Value) {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                ..Default::default()
            })
            .unwrap();
    }

    fn language(&self, code: &str) {
        self.event(
            "config_set",
            json!({"project": "", "key": "conversation_language", "value": code}),
        );
    }

    fn title(&self, pr: i64) {
        self.event(
            "pr_read",
            json!({"repo": REPO, "pr": pr, "head_oid": HEAD, "title": format!("Title {pr}"),
                   "merge_state": "ready"}),
        );
    }

    fn entry(&self, status: &str, question: &str, context: &Value) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'merge', ?1, ?2, ?3)",
                rusqlite::params![question, context.to_string(), status],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// A merge to approve, as the door stores it.
    fn merge(&self, pr: i64, warnings: &[&str], approval: Option<&str>) -> i64 {
        self.title(pr);
        let mut context = json!({
            "repo": REPO, "pr": pr, "head": HEAD, "method": "squash", "mode": "human",
            "gate_event": 0, "reason": REASON, "warnings": warnings,
            "requested_by": "secretary", "text_sum": "0".repeat(64), "text": "text words",
        });
        if let Some(a) = approval {
            context["approval"] = json!(a);
        }
        let question = format!("Merge {REPO}#{pr} at {} by squash?", &HEAD[..12]);
        self.entry("open", &question, &context)
    }

    /// A hand-merge request, as `belt::hand_merge` stores it.
    fn hand(&self, pr: i64, cause: &str, reason: &str) -> i64 {
        self.title(pr);
        let context = json!({"hand": true, "repo": REPO, "pr": pr, "head": HEAD,
                             "cause": cause, "reason": reason});
        self.entry("escalated", &hand_question(pr), &context)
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

    fn model(&self, lang: &str) -> Value {
        screen::model(&self.status(), NOW_MS, &Words::new(lang))
    }

    /// Every stored value of the pending entries.
    fn stored(&self) -> Vec<(i64, String, String, String)> {
        let mut st = self
            .w
            .conn()
            .prepare("SELECT id, status, question, context_json FROM pending ORDER BY id")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn hand_question(pr: i64) -> String {
    format!(
        "Merge {REPO}#{pr} at {} yourself on GitHub: why words https://github.com/{REPO}/pull/{pr}",
        &HEAD[..12]
    )
}

fn by_id(list: &Value, id: i64) -> Value {
    list.as_array()
        .unwrap_or_else(|| panic!("no list for entry {id}: {list}"))
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id}: {list}"))
        .clone()
}

fn filled(words: &str, pr: i64, id: i64) -> String {
    words
        .replace("{pr}", &format!("{REPO}#{pr}"))
        .replace("{cmd}", &format!("makiba merge refuse {id}"))
}

struct Case {
    id: i64,
    pr: i64,
    case: &'static str,
    hand: bool,
    ask: [&'static str; 2],
    yes: [&'static str; 2],
    no: [&'static str; 2],
    shown: [Vec<String>; 2],
}

/// A merge to approve, a signing one, and a hand-merge request of each cause.
fn cases(org: &Org) -> Vec<Case> {
    let both = |en: &str, ja: &str| [en.to_string(), ja.to_string()];
    let shown = |pr: i64, more: Option<[String; 2]>| -> [Vec<String>; 2] {
        [0, 1].map(|l| {
            let mut lines = vec![format!("Title {pr}")];
            lines.extend(more.as_ref().map(|m| m[l].clone()));
            lines
        })
    };
    let mut all = vec![
        Case {
            id: org.merge(11, &["first warning", "second warning"], None),
            pr: 11,
            case: "merge",
            hand: false,
            ask: MERGE_ASK,
            yes: MERGE_YES,
            no: MERGE_NO,
            shown: shown(11, Some(both(TWO_WARNINGS[0], TWO_WARNINGS[1]))),
        },
        Case {
            id: org.merge(12, &[], Some(APPROVAL)),
            pr: 12,
            case: "merge_sign",
            hand: false,
            ask: SIGN_ASK,
            yes: SIGN_YES,
            no: MERGE_NO,
            shown: shown(12, None),
        },
    ];
    let causes = [
        "no_test",
        "tests_edited",
        "protected_path",
        "approved_changed",
        "told",
    ];
    for (pr, cause) in (21..).zip(causes) {
        let why = match cause {
            "told" => both(TOLD, TOLD),
            "no_test" => both(NO_TEST[0], NO_TEST[1]),
            _ => ["en", "ja"].map(|l| Words::new(l).get(&format!("hand.{cause}"))),
        };
        all.push(Case {
            id: org.hand(pr, cause, TOLD),
            pr,
            case: "hand",
            hand: true,
            ask: HAND_ASK,
            yes: HAND_YES,
            no: HAND_NO,
            shown: shown(pr, Some(why)),
        });
    }
    all
}

#[test]
fn status_gives_each_merge_entry_its_plain_words_in_the_persons_language() {
    let org = Org::new();
    let all = cases(&org);
    let before = org.stored();
    for (l, lang) in ["en", "ja"].into_iter().enumerate() {
        org.language(lang);
        let status = org.status();
        for c in &all {
            let p = by_id(&status["pending"], c.id);
            let want = json!({
                "fixed": {"case": c.case, "n": null, "pr": format!("{REPO}#{}", c.pr), "id": c.id},
                "tests": [],
                "shown": c.shown[l],
                "question": filled(c.ask[l], c.pr, c.id),
                "if_yes": c.yes[l],
                "if_no": filled(c.no[l], c.pr, c.id),
                "recommend": null,
                "why": null,
            });
            assert_eq!(p["plain"], want, "{lang}: {p}");
            let asked = p["question"].as_str().unwrap();
            let mut lines = vec![format!(
                "  #{} {} (task t1): {}",
                c.id,
                if c.hand { "escalated" } else { "open" },
                filled(c.ask[l], c.pr, c.id)
            )];
            lines.extend(c.shown[l].iter().map(|s| format!("    {s}")));
            lines.push(format!("    background: {asked}"));
            lines.push(format!("    if yes: {}", c.yes[l]));
            lines.push(format!("    if no: {}", filled(c.no[l], c.pr, c.id)));
            assert_eq!(org.lines(c.id), lines, "{lang}");
        }
    }
    assert_eq!(org.stored(), before, "reading changed an entry");
}

#[test]
fn the_model_sends_what_yes_and_no_do_and_keeps_the_rest() {
    let org = Org::new();
    let all = cases(&org);
    for (l, lang) in ["en", "ja"].into_iter().enumerate() {
        let m = org.model(lang);
        for c in &all {
            let words = if c.hand {
                by_id(&m["hand_merges"], c.id)
            } else {
                by_id(&m["merges"], c.id)["card"].clone()
            };
            assert_eq!(words["if_yes_words"], json!(c.yes[l]), "{lang}: {words}");
            let no = if c.hand { c.no } else { MERGE_NO_SCREEN };
            assert_eq!(words["if_no_words"], json!(no[l]), "{lang}: {words}");
            if c.hand {
                continue;
            }
            let e = by_id(&m["merges"], c.id);
            let approval = (c.case == "merge_sign").then_some(APPROVAL);
            assert_eq!(e["approval"], json!(approval), "{e}");
            assert_eq!(e["reason"], json!(REASON), "{e}");
            assert_eq!(e["head"], json!(HEAD), "{e}");
            assert_eq!(e["method"], json!("squash"), "{e}");
            assert_eq!(e["approve"]["line"], Value::Null, "{e}");
            assert_eq!(
                screen::confirmed(&e["approve"], &c.id.to_string()),
                json!(format!("makiba merge approve {}", c.id))
            );
        }
    }
}

#[test]
fn an_entry_that_lacks_what_its_words_need_is_shown_as_it_was_asked() {
    let org = Org::new();
    let base = |more: Value| {
        let mut c = json!({"repo": REPO, "pr": 7, "head": HEAD});
        for (k, v) in more.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    };
    // No printed text: not an entry the door wrote.
    let no_text = org.entry("open", "no text", &base(json!({})));
    // A hand request is never read as a merge to approve, whatever else it holds.
    let held = json!({"hand": true, "text": "text words", "approval": APPROVAL});
    let no_cause = org.entry("escalated", "no cause", &base(held.clone()));
    let mut odd = base(held);
    odd["cause"] = json!("another");
    let unknown = org.entry("escalated", "unknown cause", &odd);
    let no_line = org.entry(
        "escalated",
        "told, no line",
        &base(json!({"hand": true, "cause": "told"})),
    );
    let status = org.status();
    for id in [no_text, no_cause, unknown, no_line] {
        let p = by_id(&status["pending"], id);
        assert_eq!(p["plain"], Value::Null, "{p}");
        let first = &org.lines(id)[0];
        assert!(first.ends_with(p["question"].as_str().unwrap()), "{first}");
    }
    let m = org.model("en");
    let card = by_id(&m["merges"], no_text)["card"].clone();
    for words in [
        card,
        by_id(&m["hand_merges"], no_cause),
        by_id(&m["hand_merges"], unknown),
        by_id(&m["hand_merges"], no_line),
    ] {
        for key in ["if_yes_words", "if_no_words"] {
            assert_eq!(words.get(key), Some(&Value::Null), "{key}: {words}");
        }
    }
}
