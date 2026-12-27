//! Declared test of Issue 2907: each question of a task whose Issue came from a request for new work
//! says so beside the question, on every surface the person reads it on, and an ordinary task's
//! question does not. Nothing of it is in the stored entry, its version, or what a merge's approval
//! binds.
//!
//! The entries are written into a made ledger in the shape the door writes them, the requests are
//! handed over through the door, and a filing or a read of GitHub is recorded as the door records
//! it. What the person sees is read with the real program. No makibad and no network. Only
//! `merge_approve_says_it_outside_what_the_person_signs` needs a local port, for the stand-in door
//! that takes the approval. Every name and number is made up.

mod common;

use common::stand_in;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::params;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
/// The repository of the project `loom`.
const REPO: &str = "example-org/loom";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const APPROVAL: &str = "makiba-acceptance-approval v1\nrepo example-org/loom\npr 73\n";
/// The Issue filed for request 1, and one that no request is behind.
const ASKED: i64 = 5;
const ORDINARY: i64 = 6;

/// The sentence of a request that the program `source` handed over.
fn sentence(lang: &str, source: &str) -> String {
    match lang {
        "ja" => format!(
            "\u{3053}\u{306e}\u{4f5c}\u{696d}\u{306f}\u{3001}{source} \
             \u{304b}\u{3089}\u{5c4a}\u{3044}\u{305f}\u{4f9d}\u{983c}\u{304c}\u{3082}\u{3068}\
             \u{306b}\u{306a}\u{3063}\u{3066}\u{3044}\u{307e}\u{3059}\u{3002}"
        ),
        _ => format!("This work came from a request sent through {source}."),
    }
}

/// What asks the person, each kind once: a design, a blocked report, a worker's permission prompt,
/// a merge to approve and a merge by hand.
const KINDS: [&str; 5] = ["design", "blocked", "prompt", "merge", "hand"];

/// The folder of the projects' clones, for this process and the programs it starts.
fn repos() -> &'static Path {
    static REPOS: OnceLock<tempfile::TempDir> = OnceLock::new();
    REPOS
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            // SAFETY: every test comes here first, before it starts a thread of its own, and no
            // other variable is set in this process.
            unsafe { std::env::set_var("MAKIBA_REPOS_DIR", dir.path()) };
            dir
        })
        .path()
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    secretary: String,
}

impl Org {
    /// An organization that talks `lang`, with the project `loom`.
    fn new(lang: &str) -> Org {
        repos();
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir(root.join("state")).unwrap();
        let db = root.join("state/state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("loom", None, Some(&format!("https://github.com/{REPO}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let org = Org {
            _tmp: tmp,
            root,
            w,
            door,
            person,
            secretary,
        };
        org.event(
            "config_set",
            json!({"project": "", "key": "conversation_language", "value": lang}),
        );
        org
    }

    fn event(&self, kind: &str, payload: Value) {
        self.w
            .conn()
            .execute(
                "INSERT INTO events (actor, kind, payload_json) VALUES ('makibad', ?1, ?2)",
                [kind, &payload.to_string()],
            )
            .unwrap();
    }

    // ---- requests ----

    /// The next request, handed over by the program `source`. A test's requests are 1, 2, 3 and on.
    fn request(&self, n: u32, source: &str) {
        let args = json!({"key": format!("{n:032x}"), "from": source, "words_by": "person",
                          "text": "Make the page faster."});
        self.door
            .handle(Some(&self.person), "request", args, None, false)
            .unwrap_or_else(|e| panic!("request: {e:?}"));
    }

    /// The secretary filed Issue `number` of `repo` under the name of request `id`.
    fn filed(&self, id: i64, repo: &str, number: i64) {
        self.w
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, idem, status, result_json, finished_at)
                 VALUES ('secretary', 'issue', ?1, ?2, 'done', ?3,
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![
                    json!({"action": "create", "repo": repo}).to_string(),
                    format!("makiba-request-{id}-{number}"),
                    json!({"ok": true, "result": {"repo": repo, "number": number}}).to_string()
                ],
            )
            .unwrap();
    }

    /// What a read of GitHub records of Issue `number`: the requests and Issues its lines name.
    fn read_of(&self, number: i64, requests: &[i64], follows: &[i64]) {
        let follows: Vec<String> = follows.iter().map(|n| format!("{REPO}#{n}")).collect();
        self.event(
            "issue_origin_recorded",
            json!({"repo": REPO, "number": number, "requests": requests, "follows": follows,
                   "whole": true}),
        );
    }

    /// Request 1 of the program sample-dm, and Issue `ASKED` filed for it.
    fn asked(&self) {
        self.request(1, "sample-dm");
        self.filed(1, REPO, ASKED);
    }

    // ---- entries ----

    /// A task of `project` on its Issue `issue`.
    fn task(&self, task: &str, project: &str, issue: Option<i64>) {
        let reference = issue.map(|n| format!("{project}#{n}"));
        let refs: Vec<&str> = reference.iter().map(String::as_str).collect();
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: project,
                title: Some("Faster page"),
                status: Some("in_use"),
                issue_refs: (!refs.is_empty()).then_some(&refs[..]),
                ..Default::default()
            })
            .unwrap();
    }

    fn entry(&self, task: &str, kind: &str, question: &str, context: &Value, prompt: bool) -> i64 {
        let status = if kind == "merge" && context["hand"].is_null() {
            "open"
        } else {
            "escalated"
        };
        let screen = prompt.then_some(question);
        self.w
            .conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json, prompt_text, prompt_sum,
                                      status)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, ?3, ?4, ?5,
                         CASE WHEN ?5 IS NOT NULL THEN 'sum' END, ?6)",
                params![task, kind, question, context.to_string(), screen, status],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    /// An entry of `kind` (one of `KINDS`) of the task `task`, in the shape the door writes it.
    fn ask(&self, task: &str, kind: &str, lang: &str) -> i64 {
        let mut parts = json!({"background": "The page reads twice.\nIt need not.",
            "if_yes": "It is built.", "if_no": "It stays.", "recommend": "Yes.", "why": "Less work."});
        match kind {
            "design" => {
                parts["edits_tests"] = json!(["tests/page.rs"]);
                parts["plain"] = json!({"question": "May the page read once?", "if_yes": "y",
                    "if_no": "n", "recommend": "r", "why": "w", "language": lang});
                let question = "Is the design approved?\nIt edits tests/page.rs.";
                self.entry(task, "question", question, &parts, false)
            }
            "blocked" => {
                let question = "The host is refused.\nMay the task go on without it?";
                self.entry(task, "question", question, &parts, false)
            }
            "prompt" => {
                let question = "w-page asks for permission:\nrun the step?";
                self.entry(task, "prompt", question, &json!({}), true)
            }
            "merge" => {
                let context = json!({"repo": REPO, "pr": 73, "head": HEAD, "method": "squash",
                    "reason": "passed", "warnings": ["a test was edited"], "approval": APPROVAL,
                    "text": format!("Merge pull request {REPO}#73\nApproval to sign:\n{APPROVAL}")});
                self.entry(task, "merge", "Merge it?", &context, false)
            }
            "hand" => {
                let context = json!({"repo": REPO, "pr": 74, "head": HEAD, "hand": true,
                    "cause": "told", "reason": "The check cannot run."});
                self.entry(task, "merge", "Merge it by hand?", &context, false)
            }
            _ => panic!("no kind {kind}"),
        }
    }

    // ---- what the person reads ----

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(MAKIBA);
        c.args(args)
            .env("HOME", &self.root)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_REPOS_DIR", repos())
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("LANG", "C")
            .env("TZ", "UTC")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("MAKIBA_ACTOR")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null());
        c
    }

    fn printed(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        // `status` prints its answer and ends with 1 while no makibad runs, as here.
        let no_makibad = args[0] == "status" && out.status.code() == Some(1);
        assert!(
            out.status.success() || (no_makibad && out.stderr.is_empty()),
            "makiba {args:?}: {:?} {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    /// The row of entry `id` in `makiba status --json`.
    fn row(&self, id: i64) -> Value {
        let all: Value = serde_json::from_str(&self.printed(&["status", "--json"])).unwrap();
        found(&all["pending"], id)
    }

    /// `{request, source}` of each request the row of entry `id` names.
    fn named(&self, id: i64) -> Vec<(i64, String)> {
        let row = self.row(id);
        row["from_requests"]
            .as_array()
            .unwrap_or_else(|| panic!("no from_requests: {row}"))
            .iter()
            .map(|r| {
                let source = r["source"].as_str().unwrap().to_string();
                (r["request"].as_i64().unwrap(), source)
            })
            .collect()
    }

    /// The lines `makiba status` prints of entry `id`.
    fn lines(&self, id: i64) -> Vec<String> {
        let text = self.printed(&["status"]);
        let first = format!("  #{id} ");
        let mut lines = text.lines().skip_while(|l| !l.starts_with(&first));
        let mut out = vec![
            lines
                .next()
                .unwrap_or_else(|| panic!("no #{id}: {text}"))
                .to_string(),
        ];
        out.extend(
            lines
                .take_while(|l| l.starts_with("    "))
                .map(String::from),
        );
        out
    }

    /// The card of entry `id`, of `kind`, on a screen in `lang`, without its ages.
    fn card(&self, id: i64, kind: &str, lang: &str) -> Value {
        let all: Value =
            serde_json::from_str(&self.printed(&["screen", "model", "--lang", lang])).unwrap();
        let model = &all["model"];
        let mut card = found(
            match kind {
                "merge" => &model["merges"],
                "hand" => &model["hand_merges"],
                _ => &model["answers"]["entries"],
            },
            id,
        );
        card["age_s"].take();
        card["row"]["age_words"].take();
        card
    }

    /// The stored row of entry `id`.
    fn stored(&self, id: i64) -> (String, String, String) {
        self.w
            .conn()
            .query_row(
                "SELECT question, context_json, status FROM pending WHERE id = ?1",
                [id],
                |r| r.try_into(),
            )
            .unwrap()
    }
}

fn found(list: &Value, id: i64) -> Value {
    list.as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == json!(id))
        .unwrap_or_else(|| panic!("no entry {id}: {list}"))
        .clone()
}

/// Where a card of `kind` says it: the text the sentence stands after, and what is between.
fn place<'a>(card: &'a mut Value, kind: &str) -> (&'a mut Value, &'static str) {
    match kind {
        "merge" => (&mut card["card"]["gate_words"], " \u{b7} "),
        "hand" => (&mut card["row"]["detail"], " \u{b7} "),
        _ => (&mut card["question"], "\n"),
    }
}

/// Every kind of entry, in each language of the conversation and of the screen: the sentence is
/// added on each surface in its own language, and nothing else changes there, so the question and
/// its background stay whole.
#[test]
fn each_kind_of_question_says_that_the_work_came_from_a_request() {
    for (talk, screen) in [("en", "en"), ("ja", "ja"), ("en", "ja"), ("ja", "en")] {
        let org = Org::new(talk);
        let ids = KINDS.map(|kind| {
            org.task(kind, "loom", Some(ASKED));
            (kind, org.ask(kind, kind, talk))
        });
        let before = ids.map(|(kind, id)| {
            let version = org.row(id)["version"].clone();
            let card = org.card(id, kind, screen);
            (org.stored(id), version, org.lines(id), card)
        });
        org.asked();
        for ((kind, id), (stored, version, mut lines, mut card)) in ids.into_iter().zip(before) {
            let at = format!("{kind}, conversation {talk}, screen {screen}");
            let row = org.row(id);
            assert_eq!(
                row["from_requests"],
                json!([{"request": 1, "source": "sample-dm", "words": sentence(talk, "sample-dm")}]),
                "{at}"
            );
            assert_eq!(row["version"], version, "{at}");
            assert_eq!(org.stored(id), stored, "{at}");

            lines.insert(1, format!("    {}", sentence(talk, "sample-dm")));
            assert_eq!(org.lines(id), lines, "{at}");

            let (text, between) = place(&mut card, kind);
            let said = text.as_str().unwrap_or_else(|| panic!("no words: {at}"));
            *text = json!(format!("{said}{between}{}", sentence(screen, "sample-dm")));
            if card["plain"].is_object() {
                card["plain"]["question"] = card["question"].clone();
            }
            card["from_requests"] = json!([{"request": 1, "source": "sample-dm"}]);
            assert_eq!(org.card(id, kind, screen), card, "{at}");
        }
    }
}

/// The question of an ordinary Issue's task, and of a task with no Issue, says nothing of the kind,
/// although a request is held and an Issue was filed for it.
#[test]
fn an_ordinary_question_does_not_say_it() {
    for lang in ["en", "ja"] {
        let org = Org::new(lang);
        org.asked();
        for (issue, tasks) in [(Some(ORDINARY), "ordinary"), (None, "no-issue")] {
            for kind in KINDS {
                // A pull request waits on one card alone: the entries of the last task are closed.
                org.w
                    .conn()
                    .execute("UPDATE pending SET status = 'withdrawn'", [])
                    .unwrap();
                let task = format!("{tasks}-{kind}");
                org.task(&task, "loom", issue);
                let id = org.ask(&task, kind, lang);
                assert_eq!(org.row(id)["from_requests"], json!([]), "{task}");
                assert_eq!(
                    org.card(id, kind, lang)["from_requests"],
                    json!([]),
                    "{task}"
                );
                let said = sentence(lang, "sample-dm");
                assert!(!org.printed(&["status"]).contains(&said), "{task}");
                let model = org.printed(&["screen", "model", "--lang", lang]);
                assert!(!model.contains(&said), "{task}");
            }
        }
    }
}

/// A follow-up of a request's Issue came from that request too. Two programs are named each, one
/// that handed over two requests once.
#[test]
fn a_follow_up_says_it_and_each_program_is_named_once() {
    let org = Org::new("en");
    org.asked();
    org.request(2, "other-dm");
    org.request(3, "sample-dm");
    org.read_of(8, &[], &[ASKED]);
    org.read_of(9, &[2, 3], &[8]);
    org.read_of(ASKED, &[], &[]);
    org.task("follow-up", "loom", Some(8));
    org.task("of-three", "loom", Some(9));
    let follow_up = org.ask("follow-up", "blocked", "en");
    let of_three = org.ask("of-three", "blocked", "en");

    assert_eq!(org.named(follow_up), [(1, "sample-dm".to_string())]);
    let said = |line: &String| line.contains("came from a request");
    assert_eq!(org.lines(follow_up).iter().filter(|l| said(l)).count(), 1);

    assert_eq!(
        org.named(of_three),
        [
            (1, "sample-dm".to_string()),
            (2, "other-dm".to_string()),
            (3, "sample-dm".to_string())
        ]
    );
    let both = ["other-dm", "sample-dm"].map(|s| sentence("en", s));
    let lines: Vec<String> = org.lines(of_three).into_iter().filter(said).collect();
    assert_eq!(lines, both.clone().map(|s| format!("    {s}")));
    let card = org.card(of_three, "blocked", "en");
    let question = card["question"].as_str().unwrap();
    assert!(question.ends_with(&format!("?\n{}\n{}", both[0], both[1])));
}

/// An origin that no read has given yet is no known request: the list is empty and nothing is said.
#[test]
fn an_origin_not_read_yet_is_not_said() {
    let org = Org::new("en");
    org.asked();
    org.read_of(8, &[], &[40]);
    org.task("unread", "loom", Some(8));
    let id = org.ask("unread", "blocked", "en");
    assert_eq!(org.named(id), []);
    let text = org.printed(&["status"]);
    assert!(!text.to_lowercase().contains("this work came"), "{text}");
}

/// A ledger from before the tables of the requests is read as before.
#[test]
fn a_ledger_without_the_requests_tables_answers() {
    let org = Org::new("en");
    org.task("old", "loom", Some(ASKED));
    let id = org.ask("old", "blocked", "en");
    org.w
        .conn()
        .execute_batch("DROP TABLE person_request_issues; DROP TABLE person_requests;")
        .unwrap();
    assert_eq!(org.named(id), []);
    assert!(org.lines(id)[0].contains("The host is refused."));
    assert_eq!(org.card(id, "blocked", "en")["from_requests"], json!([]));
}

/// A project whose recorded URL names no repository of GitHub has the one its clone names, as a
/// dispatch finds it: in the person's own read. The read through the door, which holds the door's
/// lock and a write transaction, asks no clone.
#[test]
fn a_clone_names_the_repository_in_the_persons_read_alone() {
    let org = Org::new("en");
    org.request(1, "sample-dm");
    let elsewhere = "https://example.com/example-org/elsewhere";
    for (slug, url, issue) in [("no-url", None, 11), ("elsewhere", Some(elsewhere), 12)] {
        let clone = repos().join(slug);
        let clone = clone.to_str().unwrap();
        let github = format!("https://github.com/example-org/{slug}.git");
        for args in [
            vec!["init", "-q", clone],
            vec!["-C", clone, "config", "remote.origin.url", &github],
        ] {
            let out = Command::new("git")
                .args(&args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_COMMON_DIR")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        org.w.ensure_project(slug, None, url).unwrap();
        org.filed(1, &format!("example-org/{slug}"), issue);
        org.task(slug, slug, Some(issue));
        let id = org.ask(slug, "blocked", "en");

        assert_eq!(org.named(id), [(1, "sample-dm".to_string())], "{slug}");
        assert_eq!(
            org.lines(id)[1],
            format!("    {}", sentence("en", "sample-dm")),
            "{slug}"
        );
        let through_the_door = org
            .door
            .handle(Some(&org.secretary), "status", json!({}), None, true)
            .unwrap_or_else(|e| panic!("status: {e:?}"));
        let row = found(&through_the_door["pending"], id);
        assert_eq!(row["from_requests"], json!([]), "{slug}");
    }
}

/// `makiba merge approve` prints the entry's text as stored, then the sentence, before it asks.
/// Without the request the same is printed but for that line.
#[test]
fn merge_approve_prints_it_after_the_text_and_before_the_question() {
    for lang in ["en", "ja"] {
        let org = Org::new(lang);
        org.task("page", "loom", Some(ASKED));
        let id = org.ask("page", "merge", lang);
        let context: Value = serde_json::from_str(&org.stored(id).1).unwrap();
        let text = context["text"].as_str().unwrap();
        // No answer on standard input is no approval: the command ends there and calls no door.
        let preview = || {
            let args = ["merge", "approve", &id.to_string()];
            let out = org.command(&args).output().unwrap();
            assert!(!out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        let before = preview();
        assert!(before.starts_with(text), "{before}");
        org.asked();
        let after = preview();
        let line = format!("{}\n", sentence(lang, "sample-dm"));
        let at = after
            .find(&line)
            .unwrap_or_else(|| panic!("not said: {after}"));
        assert!(at >= text.len(), "{after}");
        assert!(after[at..].contains("[y/N]"), "{after}");
        assert_eq!(after.replacen(&line, "", 1), before);
    }
}

/// `makiba merge approve` prints the sentence after the entry's text. The sum it sends is that of
/// the stored text, and the signature that of the stored approval text.
#[test]
fn merge_approve_says_it_outside_what_the_person_signs() {
    for lang in ["en", "ja"] {
        let org = Org::new(lang);
        org.asked();
        org.task("page", "loom", Some(ASKED));
        let id = org.ask("page", "merge", lang);
        let context: Value = serde_json::from_str(&org.stored(id).1).unwrap();
        let text = context["text"].as_str().unwrap();
        let key = org.root.join("approval.key");
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "t", "-f"])
            .arg(&key)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(made.status.success(), "ssh-keygen: {made:?}");

        let sock = org.root.join("door.sock");
        let door = stand_in::listen(&sock);
        let mut child = org
            .command(&["merge", "approve", &id.to_string(), "--yes"])
            .env("MAKIBA_DOOR", &sock)
            .env_remove("MAKIBA_PERSON_KEY")
            .env(stand_in::ENV.0, stand_in::ENV.1)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The cap only stops a hang: the program calls the door, or ends.
        let until = Instant::now() + Duration::from_secs(60);
        let sent = loop {
            if let Some(s) = door.try_accept() {
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                let mut w = &s;
                writeln!(w, "{}", json!({"ok": true, "result": "approved"})).unwrap();
                break Some(serde_json::from_str::<Value>(&line).unwrap());
            }
            if child.try_wait().unwrap().is_some() {
                break None;
            }
            assert!(Instant::now() < until, "watchdog: makiba never ended");
            std::thread::sleep(Duration::from_millis(20));
        };
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        let sent = sent.unwrap_or_else(|| panic!("nothing reached the door: {out:?}"));

        let after = said
            .strip_prefix(text)
            .unwrap_or_else(|| panic!("the text is not printed first: {said}"));
        let line = sentence(lang, "sample-dm");
        assert_eq!(after.lines().filter(|l| *l == line).count(), 1, "{said}");
        assert_eq!(sent["args"]["shown"], json!(sha256_hex(text)), "{sent}");
        let signed = makiba::cli::sign_approval(&key, APPROVAL).unwrap();
        assert_eq!(sent["args"]["signature"], json!(signed), "{sent}");
    }
}
