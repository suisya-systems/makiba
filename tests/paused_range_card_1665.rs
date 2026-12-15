//! Issue 1665: the card of a range `makibad` paused says why in one plain sentence and offers the
//! resume behind the typed range id; a refusal of the merge gate says its reason on the card.
//!
//! The rows hold what `belt::pause` and `belt::refused_stop` store. `makiba status` reads
//! `state.db` by itself, so no socket and no `makibad` is needed, and nothing waits on time.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// 2026-12-08T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_796_688_000_000;
const REFUSALS: &str = "the merge gate refused two pull requests of the range in a row";
const LAUNCHES: &str = "two launches of the range failed in a row";
const GATE_ASKED: &str = "The merge gate refused o/p#7 at aaaa: no review of this head. \
                          Should it land as it is?";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    /// Ranges 155 of project `p` and 156 of project `q`, both paused, and range 157 of project
    /// `r`, active; a run of range 155, and the conversation language `en`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        for (id, slug, status) in [
            (155, "p", "paused"),
            (156, "q", "paused"),
            (157, "r", "active"),
        ] {
            let repo = format!("https://github.com/o/{slug}");
            let project = w.ensure_project(slug, None, Some(&repo)).unwrap();
            w.conn()
                .execute(
                    "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                         brief_head, proposed_by, status, approved_by, approved_at)
                     VALUES (?1, ?2, '[5]', 1, 1, 'Brief head.', 'secretary', ?3, 'person',
                             '2026-12-07T00:00:00.000Z')",
                    rusqlite::params![id, project, status],
                )
                .unwrap();
        }
        w.upsert_run(&RunUpsert {
            task_id: "r155-5",
            project_slug: "p",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute("UPDATE runs SET range_id = 155", [])
            .unwrap();
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({"project": "", "key": "conversation_language", "value": "en"})),
            ..Default::default()
        })
        .unwrap();
        Org { _tmp: tmp, root, w }
    }

    /// The escalated stop `makibad` writes on `line` of range `range` under `key`.
    fn stop(&self, range: i64, line: &str, key: &str, question: &str, more: Value) -> i64 {
        let mut context = json!({
            "stop_line": line, "range_id": range, "to": "person", "by": "makibad", "key": key,
            "background": "asked background", "if_yes": "asked yes", "if_no": "asked no",
            "recommend": "asked recommend", "why": "asked why", "recommend_answer": "none",
        });
        for (k, v) in more.as_object().unwrap() {
            context[k] = v.clone();
        }
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (kind, question, context_json, status)
                 VALUES ('question', ?1, ?2, 'escalated')",
                rusqlite::params![question, context.to_string()],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// The stop of `makibad`'s pause of range `range` for `reason`.
    fn pause(&self, range: i64, reason: &str) -> i64 {
        let question = format!(
            "Range {range} of project p is paused by makibad: {reason}. Nothing of it still runs. \
             Nothing new goes in. Should it be resumed? Only you resume it: makiba range resume \
             {range}."
        );
        let key = format!("pause:{range}:9");
        self.stop(range, "pause", &key, &question, json!({}))
    }

    fn status(&self) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn card(status: &Value, id: i64, lang: &str) -> Value {
    // Alone: the entries of one pull request are one card (Issue 1681).
    let mut alone = status.clone();
    alone["pending"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] == id);
    let m = screen::model(&alone, NOW_MS, &Words::new(lang));
    m["answers"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id}: {m}"))
        .clone()
}

#[test]
fn a_paused_ranges_card_says_why_in_the_persons_language() {
    let org = Org::new();
    let refused = org.pause(155, REFUSALS);
    let failed = org.pause(156, LAUNCHES);
    let status = org.status();
    assert_eq!(
        card(&status, refused, "en")["question"],
        json!(
            "The check before merging refused two changes in a row, so makiba is no longer \
             starting new tasks in approved work #155. Tasks already running go on. Should new \
             tasks start again?"
        )
    );
    assert_eq!(
        card(&status, failed, "en")["question"],
        json!(
            "Starting a task failed twice in a row, so makiba is no longer starting new tasks in \
             approved work #156. Tasks already running go on. Should new tasks start again?"
        )
    );
    // The Japanese, written as escapes (tools/check_language.py): the sentence's own start, and
    // the end both share.
    let rest = |n: i64| {
        format!(
            "makiba \u{306f}\u{3001}\u{307e}\u{3068}\u{3081}\u{3066}\u{4efb}\u{305b}\u{305f}\u{4ed5}\u{4e8b} #{n} \u{3067}\u{65b0}\u{3057}\u{3044}\u{30bf}\u{30b9}\u{30af}\u{3092}\u{59cb}\u{3081}\u{308b}\u{306e}\u{3092}\u{6b62}\u{3081}\u{307e}\u{3057}\u{305f}\u{3002}\u{5b9f}\u{884c}\u{4e2d}\u{306e}\u{30bf}\u{30b9}\u{30af}\u{306f}\u{7d9a}\u{304d}\u{307e}\u{3059}\u{3002}\u{65b0}\u{3057}\u{3044}\u{30bf}\u{30b9}\u{30af}\u{306e}\u{958b}\u{59cb}\u{3092}\u{518d}\u{958b}\u{3057}\u{307e}\u{3059}\u{304b}?"
        )
    };
    assert_eq!(
        card(&status, refused, "ja")["question"],
        json!(format!(
            "\u{30de}\u{30fc}\u{30b8}\u{524d}\u{306e}\u{78ba}\u{8a8d}\u{3067} 2 \u{4ef6}\u{7d9a}\u{3051}\u{3066}\u{4e0d}\u{5408}\u{683c}\u{306b}\u{306a}\u{3063}\u{305f}\u{305f}\u{3081}\u{3001}{}",
            rest(155)
        ))
    );
    assert_eq!(
        card(&status, failed, "ja")["question"],
        json!(format!(
            "\u{30bf}\u{30b9}\u{30af}\u{306e}\u{8d77}\u{52d5}\u{306b} 2 \u{56de}\u{7d9a}\u{3051}\u{3066}\u{5931}\u{6557}\u{3057}\u{305f}\u{305f}\u{3081}\u{3001}{}",
            rest(156)
        ))
    );
    // The command is filled in where the words name it.
    for (id, n) in [(refused, 155), (failed, 156)] {
        assert_eq!(
            card(&status, id, "en")["if_yes"],
            json!(format!(
                "Answering alone starts nothing: use the command makiba range resume {n} yourself."
            ))
        );
        let ja = card(&status, id, "ja")["if_yes"].clone();
        let ja = ja.as_str().unwrap();
        assert!(ja.contains(&format!("makiba range resume {n}")), "{ja}");
    }
}

#[test]
fn a_paused_ranges_card_offers_the_resume_behind_the_typed_range_id() {
    let org = Org::new();
    let paused = org.pause(155, REFUSALS);
    let active = org.pause(157, LAUNCHES);
    let status = org.status();
    let e = card(&status, paused, "en");
    let resume = &e["resume"];
    assert_eq!(resume["words"], json!("Start new tasks again"), "{e}");
    assert_eq!(resume["line"], Value::Null, "{e}");
    assert_eq!(resume["confirm"]["act"], json!("resume"), "{e}");
    assert_eq!(resume["confirm"]["id"], json!("155"), "{e}");
    assert_eq!(
        screen::confirmed(resume, "155"),
        json!("makiba range resume 155")
    );
    assert_eq!(screen::confirmed(resume, "156"), Value::Null);
    assert_eq!(screen::confirmed(resume, ""), Value::Null);
    for id in ["155 --yes", "-1", "+155"] {
        let changed = json!({"confirm": {"act": "resume", "id": id}});
        assert_eq!(screen::confirmed(&changed, id), Value::Null, "{id}");
    }
    // Yes and no stay on the card, beside explain (Issue 2174).
    assert_eq!(
        e["lines"],
        json!({"yes": format!("makiba answer {paused} yes"),
               "no": format!("makiba answer {paused} no"),
               "explain": format!("makiba answer {paused} explain")})
    );
    // A range that is not paused has nothing to resume.
    let e = card(&status, active, "en");
    assert!(e.get("resume").is_none(), "{e}");
}

#[test]
fn a_refusal_of_the_merge_gate_says_its_reason_on_the_card() {
    let org = Org::new();
    let plain = org.stop(
        155,
        "gate",
        "gate:o/p#7@aaaa",
        GATE_ASKED,
        json!({"pr": "o/p#7"}),
    );
    let passable = org.stop(
        155,
        "gate",
        "gate:o/p#7@bbbb#12ab",
        GATE_ASKED,
        json!({"pr": "o/p#7", "pass": {"case_sum": "12ab"}, "verdict": "rejected"}),
    );
    let status = org.status();
    for id in [plain, passable] {
        assert_eq!(
            card(&status, id, "en")["question"],
            json!(format!(
                "The check before merging refused o/p#7 (the reason is shown below). Should it go \
                 in as it is?\n{GATE_ASKED}"
            ))
        );
        let e = card(&status, id, "ja");
        let question = e["question"].as_str().unwrap();
        let (sentence, reason) = question.split_once('\n').unwrap();
        // "(the reason is shown below)", and nothing sends the person to the background.
        assert!(
            sentence.contains(
                "\u{7406}\u{7531}\u{306f}\u{4e0b}\u{306b}\u{793a}\u{3057}\u{307e}\u{3059}"
            ),
            "{sentence}"
        );
        assert!(!sentence.contains("\u{80cc}\u{666f}"), "{sentence}");
        assert_eq!(reason, GATE_ASKED);
        assert!(e.get("resume").is_none(), "{e}");
    }
}
