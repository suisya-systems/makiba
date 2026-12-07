//! Issue 1553: a worker's permission request reaches the person in plain words.
//!
//! An entry made from a worker's prompt, recognized or not, is shown by `makiba status` and the
//! screen's model in the person's language, saying what is asked and what yes and no do, and shows
//! no more of the terminal than the first line of its question, as before. The rows here have the
//! shape `daemon::prompts` writes. `makiba status` reads `state.db` by itself, so no socket and no
//! `makibad` is needed, and nothing waits on time.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const TASK: &str = "r1-5";
/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;
const PARTS: [&str; 5] = ["question", "if_yes", "if_no", "recommend", "why"];
/// What was on the worker's terminal: none of it may be shown.
const SCREEN: [&str; 3] = [
    "private-screen-line-4c1e",
    "Do you want to proceed?",
    "1. Yes",
];

/// The owner's words, in the order of `PARTS`; the Japanese is written as escapes
/// (tools/check_language.py).
const RECOGNIZED_EN: [&str; 5] = [
    "A worker asks your permission for one step of its work (task r1-5). The step is not shown here: read the whole request in that worker's terminal first. Do you allow it?",
    "That one step is allowed, this time only. If the request has changed by then, nothing is pressed.",
    "makiba presses the key that cancels the request, and does not check what the worker does next. If the request has changed by then, nothing is pressed.",
    "No recommendation.",
    "makiba does not judge whether a step is safe.",
];
const RECOGNIZED_JA: [&str; 5] = [
    "\u{4f5c}\u{696d}\u{8005}\u{304c}\u{3001}\u{4f5c}\u{696d}\u{4e2d}\u{306e}\u{4e00}\u{3064}\u{306e}\u{64cd}\u{4f5c}\u{306b}\u{3064}\u{3044}\u{3066}\u{8a31}\u{53ef}\u{3092}\u{6c42}\u{3081}\u{3066}\u{3044}\u{307e}\u{3059}\u{ff08}\u{30bf}\u{30b9}\u{30af} r1-5\u{ff09}\u{3002}\u{64cd}\u{4f5c}\u{306e}\u{5185}\u{5bb9}\u{306f}\u{3053}\u{3053}\u{306b}\u{306f}\u{51fa}\u{307e}\u{305b}\u{3093}\u{3002}\u{5148}\u{306b}\u{3001}\u{305d}\u{306e}\u{4f5c}\u{696d}\u{8005}\u{306e}\u{7aef}\u{672b}\u{3067}\u{8981}\u{6c42}\u{306e}\u{5168}\u{6587}\u{3092}\u{78ba}\u{8a8d}\u{3057}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}\u{8a31}\u{53ef}\u{3057}\u{307e}\u{3059}\u{304b}?",
    "\u{305d}\u{306e}\u{64cd}\u{4f5c}\u{3092}\u{4eca}\u{56de}\u{3060}\u{3051}\u{8a31}\u{53ef}\u{3057}\u{307e}\u{3059}\u{3002}\u{305d}\u{308c}\u{307e}\u{3067}\u{306b}\u{8981}\u{6c42}\u{304c}\u{5909}\u{308f}\u{3063}\u{3066}\u{3044}\u{308c}\u{3070}\u{3001}\u{4f55}\u{3082}\u{62bc}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}",
    "\u{8981}\u{6c42}\u{3092}\u{53d6}\u{308a}\u{6d88}\u{3059}\u{30ad}\u{30fc}\u{3092}\u{62bc}\u{3057}\u{307e}\u{3059}\u{3002}\u{305d}\u{306e}\u{5f8c}\u{306e}\u{4f5c}\u{696d}\u{8005}\u{306e}\u{52d5}\u{304d}\u{306f}\u{3001}makiba \u{306f}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{305b}\u{3093}\u{3002}\u{305d}\u{308c}\u{307e}\u{3067}\u{306b}\u{8981}\u{6c42}\u{304c}\u{5909}\u{308f}\u{3063}\u{3066}\u{3044}\u{308c}\u{3070}\u{3001}\u{4f55}\u{3082}\u{62bc}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}",
    "\u{63a8}\u{5968}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}",
    "\u{64cd}\u{4f5c}\u{304c}\u{5b89}\u{5168}\u{304b}\u{3069}\u{3046}\u{304b}\u{306f}\u{3001}makiba \u{306f}\u{5224}\u{65ad}\u{3057}\u{307e}\u{305b}\u{3093}\u{3002}",
];
const UNKNOWN_EN: [&str; 5] = [
    "A worker shows a permission request that makiba does not recognize (task r1-5). A yes or no here does not answer it: read the whole request in that worker's terminal and answer it there yourself.",
    "Nothing is pressed. Your yes only goes to the worker as a message; this question leaves your list and the request stays.",
    "Nothing is pressed, the same as yes. This question leaves your list and the worker keeps waiting.",
    "Give neither answer here.",
    "makiba presses a key only for a request it recognizes.",
];
const UNKNOWN_JA: [&str; 5] = [
    "\u{4f5c}\u{696d}\u{8005}\u{306e}\u{7aef}\u{672b}\u{306b}\u{3001}makiba \u{304c}\u{5bfe}\u{5fdc}\u{3057}\u{3066}\u{3044}\u{306a}\u{3044}\u{5f62}\u{306e}\u{8a31}\u{53ef}\u{306e}\u{78ba}\u{8a8d}\u{304c}\u{51fa}\u{3066}\u{3044}\u{307e}\u{3059}\u{ff08}\u{30bf}\u{30b9}\u{30af} r1-5\u{ff09}\u{3002}\u{3053}\u{3053}\u{3067}\u{300c}\u{306f}\u{3044}\u{300d}\u{300c}\u{3044}\u{3044}\u{3048}\u{300d}\u{3092}\u{7b54}\u{3048}\u{3066}\u{3082}\u{3001}\u{78ba}\u{8a8d}\u{3078}\u{306e}\u{56de}\u{7b54}\u{306b}\u{306f}\u{306a}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{305d}\u{306e}\u{4f5c}\u{696d}\u{8005}\u{306e}\u{7aef}\u{672b}\u{3067}\u{5168}\u{6587}\u{3092}\u{8aad}\u{307f}\u{3001}\u{305d}\u{3053}\u{3067}\u{3054}\u{81ea}\u{8eab}\u{3067}\u{7b54}\u{3048}\u{3066}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
    "\u{4f55}\u{3082}\u{62bc}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{56de}\u{7b54}\u{306f}\u{4f5c}\u{696d}\u{8005}\u{3078}\u{306e}\u{30e1}\u{30c3}\u{30bb}\u{30fc}\u{30b8}\u{306b}\u{306a}\u{308b}\u{3060}\u{3051}\u{3067}\u{3001}\u{3053}\u{306e}\u{8cea}\u{554f}\u{306f}\u{4e00}\u{89a7}\u{304b}\u{3089}\u{6d88}\u{3048}\u{3001}\u{78ba}\u{8a8d}\u{306f}\u{6b8b}\u{308a}\u{307e}\u{3059}\u{3002}",
    "\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{540c}\u{3058}\u{3067}\u{3001}\u{4f55}\u{3082}\u{62bc}\u{3055}\u{308c}\u{307e}\u{305b}\u{3093}\u{3002}\u{3053}\u{306e}\u{8cea}\u{554f}\u{306f}\u{4e00}\u{89a7}\u{304b}\u{3089}\u{6d88}\u{3048}\u{3001}\u{4f5c}\u{696d}\u{8005}\u{306f}\u{5f85}\u{3061}\u{7d9a}\u{3051}\u{307e}\u{3059}\u{3002}",
    "\u{3053}\u{3053}\u{3067}\u{306f}\u{3001}\u{3069}\u{3061}\u{3089}\u{3082}\u{7b54}\u{3048}\u{306a}\u{3044}\u{3067}\u{304f}\u{3060}\u{3055}\u{3044}\u{3002}",
    "makiba \u{304c}\u{30ad}\u{30fc}\u{3092}\u{62bc}\u{3059}\u{306e}\u{306f}\u{3001}\u{5f62}\u{304c}\u{5206}\u{304b}\u{308b}\u{78ba}\u{8a8d}\u{3060}\u{3051}\u{3067}\u{3059}\u{3002}",
];

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

/// An escalated entry made from a prompt, the first line of its question and its words.
struct Entry {
    id: i64,
    case: &'static str,
    first: &'static str,
    en: [&'static str; 5],
    ja: [&'static str; 5],
}

impl Org {
    /// The run `TASK` of project `p`, and the conversation language `en`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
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

    /// The row `daemon::prompts` writes, put to the person: the question holds the screen under
    /// its first line, and `prompt_text` is set.
    fn prompt(&self, kind: &str, first: &str, sum: Option<&str>) -> i64 {
        let text = SCREEN.join("\n");
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, prompt_text, prompt_sum, status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, ?3, ?4, ?5, 'escalated')",
                rusqlite::params![TASK, kind, format!("{first}\n{text}"), text, sum],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// The two entries: a recognized prompt and one that is not.
    fn entries(&self) -> [Entry; 2] {
        let recognized = "w-r1-5 asks for permission:";
        let unknown = "w-r1-5 shows a permission prompt makiba does not recognize, so no key is \
                       pressed for it. Its screen:";
        [
            Entry {
                id: self.prompt("prompt", recognized, Some("sum")),
                case: "permission",
                first: recognized,
                en: RECOGNIZED_EN,
                ja: RECOGNIZED_JA,
            },
            Entry {
                id: self.prompt("question", unknown, None),
                case: "permission_unknown",
                first: unknown,
                en: UNKNOWN_EN,
                ja: UNKNOWN_JA,
            },
        ]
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
}

/// The lines of the status text about entry `id`, from its own line to the next entry's.
fn lines(text: &str, id: i64) -> Vec<String> {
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

fn by_id(list: &Value, id: i64) -> Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id}: {list}"))
        .clone()
}

fn unseen(shown: &str) {
    for line in SCREEN {
        assert!(!shown.contains(line), "{line:?} is shown: {shown}");
    }
}

#[test]
fn a_permission_request_is_worded_in_the_persons_language_and_shows_no_more_of_the_terminal() {
    let org = Org::new();
    let all = org.entries();
    for lang in ["en", "ja"] {
        org.language(lang);
        let status = org.status();
        let text = org.cli(&["status"]);
        unseen(&status.to_string());
        unseen(&text);
        for e in &all {
            let want = if lang == "ja" { e.ja } else { e.en };
            let p = by_id(&status["pending"], e.id);
            let plain = &p["plain"];
            for (part, words) in PARTS.iter().zip(want) {
                assert_eq!(plain[*part], json!(words), "{} {part}: {p}", e.case);
            }
            assert_eq!(plain["fixed"], json!({"case": e.case, "task": TASK}), "{p}");
            assert_eq!(plain["tests"], json!([]), "{p}");
            assert_eq!(plain["shown"], json!([]), "{p}");
            // The entry itself is as before: its first line, and no context.
            assert_eq!(p["question"], json!(e.first), "{p}");
            for part in ["background", "if_yes", "if_no", "recommend", "why"] {
                assert_eq!(p["context"][part], Value::Null, "{p}");
            }
            assert_eq!(
                lines(&text, e.id),
                [
                    format!("  #{} escalated (task {TASK}): {}", e.id, want[0]),
                    format!("    background: {}", e.first),
                    format!("    if yes: {}", want[1]),
                    format!("    if no: {}", want[2]),
                    format!("    recommend: {} - {}", want[3], want[4]),
                ],
                "{}",
                e.case
            );
        }
        // The screen words it in its own language, whatever status was read in.
        for (screen_lang, here) in [("en", false), ("ja", true)] {
            let w = Words::new(screen_lang);
            let model = screen::model(&status, NOW_MS, &w);
            unseen(&model.to_string());
            for e in &all {
                let want = if here { e.ja } else { e.en };
                let card = by_id(&model["answers"]["entries"], e.id);
                for (part, words) in PARTS.iter().zip(want) {
                    assert_eq!(card[*part], json!(words), "{} {part}: {card}", e.case);
                }
                assert_eq!(card["background"], json!(e.first), "{card}");
                assert_eq!(
                    card["heading"],
                    json!(format!("{} \u{b7} T", w.get("answer.kind_permission"))),
                    "{card}"
                );
                assert_eq!(
                    card["lines"],
                    json!({"yes": format!("makiba answer {} yes", e.id),
                           "no": format!("makiba answer {} no", e.id)}),
                    "{card}"
                );
            }
        }
    }
}

/// Control: what holds before the change too.
#[test]
fn an_agents_question_without_plain_words_is_shown_as_it_was_asked() {
    let org = Org::new();
    org.w
        .conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'question', 'May it go on?',
                     'escalated')",
            [TASK],
        )
        .unwrap();
    let id = org.w.conn().last_insert_rowid();
    let p = by_id(&org.status()["pending"], id);
    assert_eq!(p["plain"], Value::Null, "{p}");
    assert_eq!(p["question"], json!("May it go on?"), "{p}");
}
