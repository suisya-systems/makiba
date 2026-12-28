//! Declared test of Issue 1729: the screen model sends each setting a person may change, from the
//! settings the door itself knows: its words, its value now, its choices or its kind, and the
//! command that sets it; what loosens what is asked of the person is marked.
//!
//! No `makibad` runs here: the state is written with `StateWriter`, the person's `config` goes
//! through a door called in this process, and what a running `makibad` records at its start is
//! written by the test.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{NewEvent, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const PERSON_KEY: &str = "person-key-1729";
const LEVELS: [(&str, &str, &str); 3] = [
    ("every", "human", "stable"),
    ("flagged", "acceptance", "stable"),
    ("fewest", "acceptance", "early"),
];

struct Org {
    tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('person', 'person', ?1)",
                [sha256_hex(PERSON_KEY)],
            )
            .unwrap();
        for slug in ["acme", "loom"] {
            let url = format!("https://github.com/acme/{slug}");
            w.ensure_project(slug, None, Some(&url)).unwrap();
        }
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Org {
            tmp,
            db,
            door,
            secretary,
        }
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        setting: &str,
        value: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, String> {
        let args = json!({"action": action, "key": setting, "value": value, "project": project});
        self.door
            .handle(Some(key), "config", args, None, false)
            .map_err(|e| e.message)
    }

    fn set(&self, setting: &str, value: &str, project: Option<&str>) {
        self.config(PERSON_KEY, "set", setting, Some(value), project)
            .unwrap_or_else(|e| panic!("{setting} {value}: {e}"));
    }

    /// Carries out a line the model gave, word by word as a shell would for the plain words of a
    /// choice.
    fn run(&self, line: &str) {
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["makiba", "config", "set", key, value] => self.set(key, value, None),
            ["makiba", "config", "set", key, value, "--project", p] => {
                self.set(key, value, Some(p))
            }
            _ => panic!("{line}"),
        }
    }

    fn settings(&self, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        screen::model(&status, 0, &Words::new(lang))["settings"].clone()
    }

    fn entry(&self, lang: &str, project: Option<&str>, key: &str) -> Value {
        entries(&self.settings(lang))
            .into_iter()
            .find(|(p, e)| p.as_deref() == project && e["key"] == key)
            .unwrap_or_else(|| panic!("no entry of {key} of {project:?}"))
            .1
    }

    fn count(&self, table: &str) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .conn()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    /// The newest stored value of a project's setting.
    fn stored(&self, project: &str, key: &str) -> Value {
        self.config(PERSON_KEY, "get", key, None, Some(project))
            .unwrap()["value"]
            .clone()
    }

    /// The `dispatcher` row of pid 41, started an hour ago, its last beat `beat` ago; and one
    /// `dispatcher_started`, of `pid`, `at` ago, with `payload` beside its pid.
    fn makibad(&self, beat: &str, pid: i64, at: &str, mut payload: Value) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, base, base_version, subscribed)
                 VALUES (1, 41, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour'),
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1), 'stub', '0', 1)",
                [beat],
            )
            .unwrap();
        let when: String = w
            .conn()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [at],
                |r| r.get(0),
            )
            .unwrap();
        payload["pid"] = json!(pid);
        w.append_event(&NewEvent {
            kind: "dispatcher_started",
            actor: Some("makibad"),
            payload: Some(&payload),
            occurred_at: Some(&when),
            ..Default::default()
        })
        .unwrap();
    }
}

fn list(v: &Value) -> &[Value] {
    v.as_array().unwrap_or_else(|| panic!("no list: {v}"))
}

/// Every entry of the model's settings, with its group's project.
fn entries(settings: &Value) -> Vec<(Option<String>, Value)> {
    let mut out = Vec::new();
    for g in list(&settings["groups"]) {
        let project = g["project"].as_str().map(String::from);
        for e in list(&g["main"]).iter().chain(list(&g["rest"])) {
            out.push((project.clone(), e.clone()));
        }
    }
    out
}

fn keys(entries: &Value) -> Vec<&str> {
    list(entries)
        .iter()
        .map(|e| e["key"].as_str().unwrap())
        .collect()
}

/// Every string of `v` under a key that holds words.
fn words_of(v: &Value, out: &mut Vec<String>) {
    const HELD: [&str; 6] = [
        "name",
        "does",
        "words",
        "value_words",
        "hint_words",
        "confirm_words",
    ];
    match v {
        Value::Object(o) => {
            for (k, e) in o {
                match e.as_str() {
                    Some(s) if HELD.contains(&k.as_str()) => out.push(s.to_string()),
                    _ => words_of(e, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|e| words_of(e, out)),
        _ => {}
    }
}

#[test]
fn every_setting_the_door_knows_is_sent_with_its_words() {
    let org = Org::new();
    let said = org
        .config(PERSON_KEY, "get", "no_such_setting", None, None)
        .unwrap_err();
    let (_, known) = said
        .split_once("the settings are ")
        .expect("the door's list");
    let mut known: BTreeSet<String> = known.split(", ").map(String::from).collect();
    // Shown as the one setting `asking`, a mark that is no setting, and the paths the person
    // named for the secretary (Issue 2011), which have no screen row yet.
    for hidden in [
        "merge_approval_mode",
        "phase",
        "phase_seen",
        "secretary_read_paths",
    ] {
        assert!(known.remove(hidden), "{said}");
    }
    let settings = org.settings("en");
    let sent: BTreeSet<String> = entries(&settings)
        .iter()
        .map(|(_, e)| e["key"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(sent, known);

    for lang in ["en", "ja"] {
        let table = Words::keys(lang);
        for key in &sent {
            for row in [format!("setting.{key}"), format!("setting.{key}.does")] {
                assert!(table.contains(&row.as_str()), "{lang}: no row {row}");
            }
        }
    }
    // A missing row would read as its key, or as English in the Japanese model.
    let (mut en, mut ja) = (Vec::new(), Vec::new());
    words_of(&settings, &mut en);
    words_of(&org.settings("ja"), &mut ja);
    assert!(
        en.len() > 40 && en.len() == ja.len(),
        "{} {}",
        en.len(),
        ja.len()
    );
    for (e, j) in en.iter().zip(&ja) {
        assert_ne!(e, j);
        for w in [e, j] {
            assert!(
                !w.starts_with("setting") && !w.starts_with("asking."),
                "{w}"
            );
        }
    }
}

#[test]
fn the_groups_set_apart_what_a_person_changes_and_show_the_values() {
    let org = Org::new();
    org.set("conversation_language", "ja", None);
    org.set("allowed_repo_owners", "acme,loom", None);
    org.set("network_hosts", "example.com", Some("acme"));
    let s = org.settings("en");
    assert_eq!(s["words"]["open"], "Settings");
    assert_eq!(org.settings("ja")["words"]["open"], "\u{8a2d}\u{5b9a}");

    let groups = list(&s["groups"]);
    let of: Vec<&Value> = groups.iter().map(|g| &g["project"]).collect();
    assert_eq!(of, [&Value::Null, &json!("acme"), &json!("loom")]);
    let sorted = |v: &Value| -> Vec<String> {
        let mut k: Vec<String> = keys(v).iter().map(|s| s.to_string()).collect();
        k.sort();
        k
    };
    assert_eq!(
        sorted(&groups[0]["main"]),
        [
            "conversation_language",
            "max_concurrent_workers",
            "notify_command"
        ]
    );
    assert_eq!(
        sorted(&groups[0]["rest"]),
        [
            "allowed_repo_owners",
            "range_idle_minutes",
            "range_idle_person_minutes",
            "renew_idle_minutes",
            "review_design_rounds_max",
            "review_diff_rounds_max"
        ]
    );
    for g in &groups[1..] {
        assert_eq!(
            sorted(&g["main"]),
            [
                "artifact_language",
                "asking",
                "repository_mode",
                "triage_lane"
            ]
        );
        assert_eq!(
            sorted(&g["rest"]),
            [
                "network_hosts",
                "required_checks",
                "review_design_rounds_max",
                "review_diff_rounds_max"
            ]
        );
    }

    let e = org.entry("en", None, "conversation_language");
    assert_eq!(e["kind"], "choice");
    assert_eq!((&e["value"], &e["set"]), (&json!("ja"), &json!(true)));
    assert_eq!(e["value_words"], "Japanese");
    assert_eq!(e["name"], "The language makiba talks to you in");
    assert_eq!(e["does"], "The secretary writes to you in this language.");
    let j = org.entry("ja", None, "conversation_language");
    assert_eq!(j["value_words"], "\u{65e5}\u{672c}\u{8a9e}");

    let e = org.entry("en", None, "allowed_repo_owners");
    assert_eq!(
        (&e["kind"], &e["value"]),
        (&json!("list"), &json!("acme,loom"))
    );
    assert_eq!(e["value_words"], "acme,loom");
    assert_eq!(e["choices"], Value::Null);
    assert_eq!(
        org.entry("en", Some("acme"), "network_hosts")["value"],
        "example.com"
    );
    let e = org.entry("en", Some("loom"), "network_hosts");
    assert_eq!((&e["value"], &e["set"]), (&Value::Null, &json!(false)));
    assert_eq!(e["value_words"], "Not set");
    let e = org.entry("en", Some("acme"), "artifact_language");
    assert_eq!((&e["value"], &e["set"]), (&json!("en"), &json!(false)));
    assert_eq!(org.entry("en", None, "notify_command")["kind"], "path");
    let e = org.entry("en", None, "max_concurrent_workers");
    let confirm = json!({"act": "setting", "key": "max_concurrent_workers", "project": null});
    assert_eq!((&e["kind"], &e["confirm"]), (&json!("number"), &confirm));
    assert_eq!(e["hint_words"], "A whole number, 1 or more.");
}

#[test]
fn an_unset_conversation_language_is_not_the_reading_process_own() {
    let org = Org::new();
    for lang in ["C", "ja_JP.UTF-8"] {
        let out = Command::new(MAKIBA)
            .args(["screen", "model", "--lang", "en"])
            .env("MAKIBA_STATE_DIR", org.tmp.path())
            .env("MAKIBA_DOOR", "none")
            .env("LC_ALL", lang)
            .output()
            .unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let all = entries(&v["model"]["settings"]);
        let (_, e) = all
            .iter()
            .find(|(_, e)| e["key"] == "conversation_language")
            .unwrap();
        assert_eq!(e["value"], Value::Null, "{lang}");
        assert_eq!(e["value_words"], "Not set", "{lang}");
    }
}

#[test]
fn the_line_of_each_choice_sets_it() {
    let org = Org::new();
    let mut ran = 0;
    for (project, e) in entries(&org.settings("en")) {
        if e["choices"].is_null() {
            continue;
        }
        let key = e["key"].as_str().unwrap();
        for (i, choice) in list(&e["choices"]).iter().enumerate() {
            assert_eq!(choice["number"], json!(i + 1));
            org.run(choice["line"].as_str().unwrap());
            let now = org.entry("en", project.as_deref(), key);
            assert_eq!(now["value"], choice["value"], "{key}");
            assert_eq!(now["value_words"], choice["words"], "{key}");
            for c in list(&now["choices"]) {
                assert_eq!(c["now"], json!(c["value"] == choice["value"]), "{key}");
            }
            ran += 1;
        }
    }
    // The conversation language, and each project's level, language and triage lane.
    assert_eq!(ran, 2 + 2 * (3 + 2 + 2 + 2));
    assert_eq!(
        org.entry("en", Some("acme"), "asking")["choices"][1]["line"],
        "makiba config set asking flagged --project acme"
    );
}

#[test]
fn how_much_is_asked_is_set_by_its_levels() {
    let org = Org::new();
    for (level, mode, phase) in LEVELS {
        org.set("asking", level, Some("acme"));
        assert_eq!(org.stored("acme", "merge_approval_mode"), mode);
        assert_eq!(org.stored("acme", "phase"), phase);
        assert_eq!(org.stored("acme", "asking"), level);
        let e = org.entry("en", Some("acme"), "asking");
        assert_eq!((&e["value"], &e["set"]), (&json!(level), &json!(true)));
        assert_eq!(
            e["value_words"],
            Words::new("en").get(&format!("asking.{level}"))
        );
    }
    // Under the mode human the phase changes nothing.
    org.set("merge_approval_mode", "human", Some("acme"));
    assert_eq!(org.stored("acme", "phase"), "early");
    assert_eq!(org.entry("en", Some("acme"), "asking")["value"], "every");
    assert_eq!(
        org.entry("en", Some("loom"), "asking")["value"],
        Value::Null
    );

    let before = org.count("events WHERE kind = 'config_set'");
    let refused = |key: &str, value: &str, project: Option<&str>| {
        let r = org.config(key, "set", "asking", Some(value), project);
        assert!(r.is_err(), "{value} {project:?}: {r:?}");
    };
    refused(PERSON_KEY, "never", Some("acme"));
    refused(PERSON_KEY, "every", Some("nosuch"));
    refused(PERSON_KEY, "every", None);
    refused(&org.secretary, "fewest", Some("acme"));
    assert_eq!(org.count("events WHERE kind = 'config_set'"), before);
}

#[test]
fn what_only_makibad_knows_is_shown_only_while_it_runs() {
    let known = json!({"merge_approval_mode": "acceptance", "max_concurrent_workers": 7});
    let cases = [
        ("0 seconds", 41, "-30 minutes", known.clone(), true),
        ("-10 minutes", 41, "-30 minutes", known.clone(), false),
        ("0 seconds", 42, "-30 minutes", known.clone(), false),
        ("0 seconds", 41, "-2 hours", known, false),
        ("0 seconds", 41, "-30 minutes", json!({}), false),
    ];
    for (beat, pid, at, payload, seen) in cases {
        let org = Org::new();
        let case = format!("{beat} {pid} {at} {payload}");
        org.set("asking", "fewest", Some("acme"));
        org.makibad(beat, pid, at, payload);
        let level = org.entry("en", Some("loom"), "asking");
        let workers = org.entry("en", None, "max_concurrent_workers");
        assert_eq!(level["set"], false, "{case}");
        if seen {
            assert_eq!(level["value"], "flagged", "{case}");
            assert_eq!(workers["value"], 7, "{case}");
            assert_eq!(workers["value_words"], "7", "{case}");
        } else {
            for e in [level, workers] {
                assert_eq!(e["value"], Value::Null, "{case}");
                assert_eq!(e["value_words"], "Not known", "{case}");
            }
        }
        assert_eq!(
            org.entry("en", Some("acme"), "asking")["value"],
            "fewest",
            "{case}"
        );
    }
}

#[test]
fn what_loosens_what_is_asked_is_marked_with_its_words() {
    let org = Org::new();
    let mut marked = BTreeSet::new();
    for (_, e) in entries(&org.settings("en")) {
        let key = e["key"].as_str().unwrap().to_string();
        let mut check = |name: String, v: &Value| {
            assert_eq!(
                v["loosens"] == true,
                v["confirm_words"].is_string(),
                "{name}"
            );
            if v["loosens"] == true {
                marked.insert(name);
            }
        };
        check(key.clone(), &e);
        for c in e["choices"].as_array().into_iter().flatten() {
            check(format!("{key} {}", c["value"].as_str().unwrap()), c);
        }
    }
    let want = [
        "allowed_repo_owners",
        "asking fewest",
        "asking flagged",
        "network_hosts",
        "required_checks",
        "review_design_rounds_max",
        "review_diff_rounds_max",
        "triage_lane on",
    ];
    assert_eq!(marked, want.map(String::from).into());
    assert_eq!(
        org.entry("en", Some("acme"), "asking")["choices"][1]["confirm_words"],
        "Changes that pass CI and makiba's checks can then land without asking you."
    );
}

#[test]
fn a_typed_value_has_its_line_as_one_word() {
    let org = Org::new();
    let hosts = org.entry("en", Some("acme"), "network_hosts");
    assert_eq!(
        screen::confirmed(&hosts, "a.example.com, b.example.com"),
        "makiba config set network_hosts 'a.example.com, b.example.com' --project acme"
    );
    let owners = org.entry("en", None, "allowed_repo_owners");
    assert_eq!(
        screen::confirmed(&owners, "a'b; $(id)"),
        "makiba config set allowed_repo_owners 'a'\\''b; $(id)'"
    );
    let notify = org.entry("en", None, "notify_command");
    assert_eq!(
        screen::confirmed(&notify, ""),
        "makiba config set notify_command ''"
    );

    let null = |control: Value, typed: &str| {
        assert_eq!(
            screen::confirmed(&control, typed),
            Value::Null,
            "{control} {typed:?}"
        );
    };
    null(owners.clone(), "-x");
    null(owners, "a\nb");
    let of = |key: &str, project: Value| json!({"confirm": {"act": "setting", "key": key, "project": project}});
    null(of("asking", json!("acme")), "fewest");
    null(of("phase", json!("acme")), "early");
    null(of("max_concurrent_workers", Value::Null), "x");
    assert_eq!(
        screen::confirmed(&of("max_concurrent_workers", Value::Null), "3"),
        "makiba config set max_concurrent_workers '3'"
    );
    null(of("no_such_setting", Value::Null), "x");
    null(of("network_hosts", Value::Null), "example.com");
    null(of("allowed_repo_owners", json!("acme")), "acme");
    null(of("allowed_repo_owners", json!(1)), "acme");
    null(of("network_hosts", json!("a; id")), "example.com");
    null(of("network_hosts", json!("--help")), "example.com");
}

#[test]
fn reading_changes_nothing() {
    let org = Org::new();
    let tables = ["events", "commands", "messages"];
    let before = tables.map(|t| org.count(t));
    assert!(!entries(&org.settings("en")).is_empty());
    assert_eq!(tables.map(|t| org.count(t)), before);
}
