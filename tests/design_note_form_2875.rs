//! Issue 2875: `review` with kind design refuses, as usage and before a round is counted or a
//! reader runs, a note that lacks a part of its form: the list under `Files:`, the section Cut,
//! and, when `Files:` name a file the entry-words test lists, that test and both screen word files
//! or the line `Pending writers: none`. The refusal states each missing part's form in full. A note
//! with every part is read. A worker learns the form from the refusal of a one-word note, and its
//! rules say so.
//!
//! The door runs in this process on the stand-in base. It is made as makibad makes its own
//! (`Door::new`, with the readers named in the environment) and not with
//! `Door::with_review_programs`, whose door does not check the form: what is shown here is the
//! door a worker meets. One case goes through the entrance itself (`door::start`, which makibad
//! calls, over HTTP); it needs a local port, which a worker's sandbox refuses.

// source-scan: yes

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::channel::Hub;
use makiba::daemon::door::{self, Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const BODY: &str = "# Design\n\nThe reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it.\n";
const CUT: &str = "\n## Cut\n\nOne slice: one owner and its callers.\n";
const PLAIN: &str = "\nFiles:\n- src/plain.rs\n";
/// A line of a note whose stand-in reader leaves one Major.
const LEAVE_A_MAJOR: &str = "\nThe reader leaves one Major.\n";
const FIXES: &str = "\nFixes:\n- the Major on the missing case: the test adds that case\n";

/// What a refusal says of each part.
const FILES_FORM: [&str; 3] = [
    "a line `Files:` alone",
    "one line `- <path>` per file",
    "a folder as `<dir>/`",
];
const CUT_FORM: [&str; 12] = [
    "`## Cut`",
    "the concerns you found in the code, by the signals of a split",
    "These are judgments found in the code, not counts.",
    "A part that no declared test of its own can show, or that is useful only with the rest, stays with it.",
    "(1) two behaviours a user would notice that could each land and be useful alone",
    "(2) groups of assertions in the declared test that could fail for separate causes in other modules",
    "(3) two existing owners of separate duties extended, not one owner and its callers",
    "(4) a part that waits for another open task or carries a risk another task closes",
    "(5) a part that must change a test helper, `.github/`, the merge gate or the acceptance checker",
    "either \"one slice\" with the reason, or the split",
    "for each other slice that leaves a proposed Issue text (followup kind, `Follow-up of #N`)",
    "the map of each item of #N's definition of done to the slice that carries it",
];
const PENDING_FORM: [&str; 5] = [
    "`tests/entry_words_2138.rs`",
    "`roles/locale/screen/en.tsv`",
    "`roles/locale/screen/ja.tsv`",
    "the test's row and samples and the screen words in both languages",
    "`Pending writers: none` on a line of its own",
];

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The stand-in reader: it reads the note in the round's folder, where it runs, and answers with
/// one Major when the note asks for it (`LEAVE_A_MAJOR`).
const READER: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
major=0
if grep -q '^The reader leaves one Major.$' MAKIBA_DESIGN.md; then major=1; fi
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major='$major' minor=0"}}'
"#;

/// The root of the organization's folders, made once per process. The project's base holds an
/// entry-words test that lists `daemon/w.rs`, and a trust list, which the extra design round needs;
/// the readers are named in the environment.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for (path, text) in [
            (".github/trust-paths", "src/guard.rs\n"),
            ("src/plain.rs", "// plain\n"),
            ("src/daemon/w.rs", "// a writer\n"),
            (
                "tests/entry_words_2138.rs",
                "const INSERTS: [(&str, usize); 1] = [\n    (\"daemon/w.rs\", 1),\n];\n",
            ),
            ("roles/locale/screen/en.tsv", "a\tb\n"),
            ("roles/locale/screen/ja.tsv", "a\tb\n"),
        ] {
            let p = repo.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            git(&repo, &["add", path]);
        }
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        common::exe::write(&bin.join("codex"), READER);
        // A stand-in boundary that runs what follows `--`.
        common::exe::write(
            &bin.join("bwrap"),
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
        );
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_REVIEW_OTHER", bin.join("codex"));
            std::env::set_var("MAKIBA_REVIEW_SAME", bin.join("claude"));
            std::env::set_var("MAKIBA_REVIEW_BOUNDARY", bin.join("bwrap"));
        }
        root
    })
}

struct Org {
    task: String,
    state: PathBuf,
    door: Door,
    worker: String,
}

fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    Org {
        task: task.into(),
        state,
        door,
        worker,
    }
}

impl Org {
    fn design(&self, note: &str) -> Response {
        self.door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "design", "note": note}),
            None,
            true,
        )
    }

    /// The rounds started: a reader runs only in one that was started.
    fn started(&self) -> i64 {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.query_row(
            "SELECT count(*) FROM events WHERE kind = 'codex_round_started'
             AND json_extract(payload_json, '$.task') = ?1",
            [&self.task],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// `note` is refused as usage with no round started; the refusal states `has` and nothing of
    /// `not`.
    fn refused(&self, note: &str, has: &[&[&str]], not: &[&str]) {
        let before = self.started();
        let e = match self.design(note) {
            Err(e) => e,
            Ok(v) => panic!("the note was read: {v}\n{note}"),
        };
        assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
        assert!(e.message.contains("no round was spent"), "{}", e.message);
        for phrase in has.iter().copied().flatten() {
            assert!(
                e.message.contains(phrase),
                "{phrase:?} missing: {}",
                e.message
            );
        }
        for phrase in not {
            assert!(
                !e.message.contains(phrase),
                "{phrase:?} is said: {}",
                e.message
            );
        }
        assert_eq!(self.started(), before, "a refused note used a round");
    }

    fn read(&self, note: &str, round: i64) {
        let v = self
            .design(note)
            .unwrap_or_else(|e| panic!("refused: {e:?}\n{note}"));
        assert_eq!(v["verdict"], "passed", "{v}");
        assert_eq!(v["reader"], "codex", "{v}");
        assert_eq!(v["round"], round, "{v}");
        assert_eq!(self.started(), round);
    }
}

/// 1. A note with no list under `Files:` in its form is refused with that form alone.
#[test]
fn a_note_without_its_files_is_refused_with_their_form() {
    let o = org("nf1");
    for files in [
        "",
        "\nFiles: src/plain.rs\n",
        "\nFiles:\n\n- src/plain.rs\n",
        "\nFiles:\n- `src/plain.rs`\n",
        "\nFiles:\n- src/plain.rs\n\nFiles:\n- src/plain.rs\n",
    ] {
        o.refused(
            &format!("{BODY}{CUT}{files}"),
            &[&FILES_FORM],
            &[CUT_FORM[1], PENDING_FORM[3]],
        );
    }
}

/// 2. A note with no section Cut, or one with no text, is refused with the section's form and the
///    signals of a split.
#[test]
fn a_note_without_a_section_cut_is_refused_with_the_signals() {
    let o = org("nf2");
    for cut in [
        "",
        "\nThe Cut is one slice.\n",
        "\n## Cutover\n\nOne slice.\n",
        "\n## Cut\n",
        "\n## Cut\n\n## Tests\n\nOne test.\n",
        "\n**Cut**\n",
        "\n**Cut**: .\n",
        "\n## Cut\n\n**Cut**:\n",
        "\n**Cut**:\n\n## Cut\n",
    ] {
        o.refused(
            &format!("{BODY}{PLAIN}{cut}"),
            &[&CUT_FORM],
            &[FILES_FORM[0], PENDING_FORM[3]],
        );
    }
    // An empty section is not filled by the part of the note that follows it.
    for opener in ["## Cut", "**Cut**:"] {
        for (label, files) in [
            ("Files:\n- src/plain.rs\n", ""),
            ("Fixes:\n- a fix\n", PLAIN),
            ("Pending writers: none\n", PLAIN),
            ("Lessons: none matched\n", PLAIN),
            ("**Cut**:\n\nFiles:\n- src/plain.rs\n", ""),
        ] {
            o.refused(
                &format!("{BODY}\n{opener}\n\n{label}{files}"),
                &[&CUT_FORM],
                &[FILES_FORM[0], PENDING_FORM[3]],
            );
        }
    }
}

/// 3. A note whose `Files:` name a file the entry-words test lists, without that test and both
///    screen word files and without the line, is refused with both ways and what is missing.
#[test]
fn a_note_on_a_pending_writer_is_refused_with_the_form() {
    let o = org("nf3");
    o.refused(
        &format!("{BODY}{CUT}\nFiles:\n- src/daemon/w.rs\n"),
        &[&PENDING_FORM, &["src/daemon/w.rs"]],
        &[FILES_FORM[1], CUT_FORM[1]],
    );
    o.refused(
        &format!(
            "{BODY}{CUT}\nFiles:\n- src/daemon/w.rs\n- tests/entry_words_2138.rs\n- roles/locale/screen/en.tsv\n"
        ),
        &[&PENDING_FORM, &["lack roles/locale/screen/ja.tsv"]],
        &[],
    );
}

/// 4. A note that lacks more than one part is told each in one refusal.
#[test]
fn one_refusal_states_every_missing_part() {
    let o = org("nf4");
    o.refused(BODY, &[&FILES_FORM, &CUT_FORM], &[]);
}

/// 5. A note with every part is read, in each accepted form.
#[test]
fn a_note_with_every_part_is_read() {
    let o = org("nf5");
    o.read(&format!("{BODY}{CUT}{PLAIN}"), 1);
    o.read(
        &format!(
            "{BODY}\n**Cut**: one slice, one owner.\n\nPending writers: none\n\nFiles:\n- src/daemon/w.rs\n"
        ),
        2,
    );
    o.read(
        &format!(
            "{BODY}{CUT}\nFiles:\n- src/daemon/w.rs\n- tests/entry_words_2138.rs\n- roles/locale/screen/en.tsv\n- roles/locale/screen/ja.tsv\n"
        ),
        3,
    );
}

/// 6. A one-word note is refused with the whole form, and the rules a worker reads say to ask so.
#[test]
fn a_worker_learns_the_form_from_a_one_word_note() {
    let o = org("nf6");
    o.refused("form", &[&FILES_FORM, &CUT_FORM, &PENDING_FORM], &[]);
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let phrase = "`review` states the form of a design note: before you write one, call it with `kind` design and the `note` `form`";
    assert!(text.contains(phrase), "the rules lack {phrase:?}");
}

/// Every `.rs` file under `dir`, with its text.
fn sources(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&p).unwrap();
            out.push((p, text));
        }
    }
}

/// 7. The one door that does not check the form is made only by a test: nothing under `src/` names
///    `with_review_programs` but its definition.
#[test]
fn no_door_of_makibad_is_made_without_the_check() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let named: Vec<(&Path, usize)> = files
        .iter()
        .map(|(p, t)| {
            (
                p.strip_prefix(&src).unwrap(),
                t.matches("with_review_programs").count(),
            )
        })
        .filter(|(_, n)| *n > 0)
        .collect();
    assert_eq!(named, [(Path::new("daemon/door.rs"), 1)]);
}

/// 8. The check holds past the last round too: a note without its section Cut starts nothing and
///    uses up neither the extra round nor the answer `fix-unread`, which the mended note gets.
#[test]
fn past_the_last_round_a_note_without_its_form_uses_nothing_up() {
    let o = org("nf8");
    let whole = format!("{BODY}{LEAVE_A_MAJOR}{CUT}{FIXES}{PLAIN}");
    let lacks = format!("{BODY}{LEAVE_A_MAJOR}{FIXES}{PLAIN}");
    for round in 1..=3 {
        o.read(&whole, round);
    }
    o.refused(&lacks, &[&CUT_FORM], &[]);
    o.read(&whole, 4);
    o.refused(&lacks, &[&CUT_FORM], &[]);
    let v = o.design(&whole).unwrap();
    assert_eq!(v["verdict"], "fix-unread", "{v}");
    o.refused(&lacks, &[&CUT_FORM], &[]);
    let e = o.design(&whole).unwrap_err();
    assert!(e.message.contains("REVIEW_ROUND_DENIED"), "{e:?}");
    assert_eq!(o.started(), 4);
}

/// 10. The floor of 200 bytes at its edge, on a worker's door: a whole note of that length is
///     read, and one a byte shorter is refused with the whole form.
#[test]
fn a_whole_note_of_two_hundred_bytes_is_read() {
    let o = org("nf10");
    let of = |len: usize| {
        let (head, tail) = (
            "# Design\n\n## Cut\n\nOne slice: ",
            "\n\nFiles:\n- src/plain.rs",
        );
        format!("{head}{}{tail}", "a".repeat(len - head.len() - tail.len()))
    };
    o.refused(&of(199), &[&FILES_FORM, &CUT_FORM, &PENDING_FORM], &[]);
    o.read(&of(200), 1);
}

/// 11. The entrance makibad opens for its agents (`door::start`) checks the form: over HTTP, as a
///     worker calls it, a note without its section Cut is refused and starts no round, and the
///     whole note is read.
#[test]
fn makibads_own_entrance_refuses_a_note_without_its_form() {
    let o = org("nf11");
    let config = door::Config {
        socket: None,
        port: 0,
        person_key: root().join("config/makiba/person.key"),
        agent: "fake".into(),
    };
    let running = door::start(
        &config,
        &o.state.join("state.db"),
        Arc::new(Stub::new()),
        Hub::new(|_| None),
    )
    .unwrap();
    // Whether the answer is a tool error, and its text.
    let review = |note: &str| -> (bool, String) {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params":
            {"name": "review", "arguments": {"kind": "design", "note": note}}})
        .to_string();
        let mut s = TcpStream::connect(running.addr).unwrap();
        write!(
            s,
            "POST {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            door::MCP_PATH,
            running.addr,
            o.worker,
            body.len()
        )
        .unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        let answer = all.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        let answer: Value =
            serde_json::from_str(answer).unwrap_or_else(|e| panic!("not JSON: {all:?}: {e}"));
        let result = &answer["result"];
        (
            result["isError"] == json!(true),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("no tool result: {answer}"))
                .to_string(),
        )
    };
    let (error, text) = review(&format!("{BODY}{PLAIN}"));
    assert!(error, "the note was read: {text}");
    assert!(
        text.contains("the design note lacks a part of its form; no round was spent"),
        "{text}"
    );
    assert_eq!(o.started(), 0);
    let (error, text) = review(&format!("{BODY}{CUT}{PLAIN}"));
    assert!(!error, "{text}");
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(o.started(), 1);
}
