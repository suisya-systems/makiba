//! Issue 2431: a change that holds only words or comments since the last clear diff round gets one
//! short review by makibad itself past the round cap, without asking the person. "Words or
//! comments only" is decided by program (`words_only::classify`) from the diff between the last
//! round's head and the new head: word files from the base's own word list, comment-only Rust
//! changes by their tokens, and anything else (code, a test, a trust path, a declared test, an
//! added file, an unreadable list) counts as code, so the round is refused as before.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the reader is a stand-in script this test writes, which answers
//! what the test put in its reply file, keeps its last prompt and copies out the short diff when
//! the round's folder holds one (the shape of tests/review_extension_2414.rs). The classifier's
//! path cases call it directly on a scratch repository. Nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::words_only::{Kind, classify};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const PERSON_KEY: &str = "6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A plain library file: no test item.
const LIB: &str = "// The answer.\npub fn answer() -> u8 {\n    let s = \"a // b\";\n    s.len() as u8\n}\n\n/// Doubles.\npub fn double(n: u8) -> u8 {\n    n * 2\n}\n";

/// A library file holding a unit test.
const UNIT: &str = "// Unit.\npub fn one() -> u8 {\n    1\n}\n\n#[cfg(test)]\nmod t {\n    #[test]\n    fn one_is_one() {\n        assert_eq!(super::one(), 1);\n    }\n}\n";

/// The base every project here starts from: a trust list, a word list (with `word_paths` as its
/// text), word files, a trusted word file, Rust files and a test.
fn base_files(repo: &Path, word_paths: &str) {
    write(repo, ".github/trust-paths", "# trust\ntrusted/\n");
    write(repo, ".makiba/word-paths", word_paths);
    write(
        repo,
        ".claude/rules/words.md",
        "---\npaths: \"words/**\"\n---\n\nMARK-WORDS: every row has its key.\n",
    );
    write(repo, "words/en.tsv", "key\thello\n");
    write(repo, "words/ja.tsv", "key\tkonnichiwa\n");
    write(repo, "words/tool.sh", "echo hi\n");
    write(repo, "trusted/t.tsv", "key\tvalue\n");
    write(repo, "src/lib.rs", LIB);
    write(repo, "src/unit.rs", UNIT);
    write(repo, "tests/a.rs", "// A test.\n#[test]\nfn a() {}\n");
    write(repo, "file.txt", "first\n");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "base"]);
}

const WORD_PATHS: &str = "# words\nwords/\ntrusted/\n";

/// The root of the organization's folders, made once per process, with the project `p` (a good
/// word list) and `q` (a word list with an unreadable line).
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for (project, list) in [("p", WORD_PATHS), ("q", "words/*\n")] {
            let repo = root.join("repos").join(project);
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            base_files(&repo, list);
            let origin = root.join(format!("origin-{project}.git"));
            git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
            git(
                &repo,
                &["remote", "add", "origin", &origin.to_string_lossy()],
            );
            git(&repo, &["push", "-q", "origin", "main"]);
            git(&repo, &["fetch", "-q", "origin"]);
        }
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
        }
        root
    })
}

/// The "other" stand-in: it keeps its last argument (the prompt), copies out the round's short
/// diff when there is one (else removes the copy), and prints the reply the test wrote.
const OTHER: &str = r#"for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
if [ -f MAKIBA_SHORT.diff ]; then cp MAKIBA_SHORT.diff "$0.short"; else rm -f "$0.short"; fi
cat "$0.reply""#;

/// The "same" stand-in, which no round here should reach.
const SAME: &str = r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

fn stand_in(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

const CLEAN: &str = "FINDINGS: blocker=0 major=0 minor=0";
const MAJOR: &str =
    "[Major] words/en.tsv:1 - a finding - a fix\nFINDINGS: blocker=0 major=1 minor=0";
const FULL: &str = "MAKIBA_REVIEW.diff";
const SHORT: &str = "MAKIBA_SHORT.diff";

fn org(task: &str, project: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers").join(project).join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos").join(project),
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
            project_slug: project,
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
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, OTHER);
    stand_in(&same, SAME);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    let o = Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
    };
    o.reply(CLEAN, FULL);
    o
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    /// What the reader answers next: `text` as its final message, after a read of `file`.
    fn reply(&self, text: &str, file: &str) {
        let mut out = json!({"type": "item.completed", "item": {"type": "command_execution",
                "command": format!("cat {file}"), "exit_code": 0, "status": "completed"}})
        .to_string();
        out.push('\n');
        out.push_str(
            &json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}})
                .to_string(),
        );
        out.push('\n');
        std::fs::write(self.other.with_extension("reply"), out).unwrap();
    }

    fn diff(&self) -> Response {
        self.door.handle(
            Some(&self.worker),
            "review",
            json!({"kind": "diff"}),
            None,
            true,
        )
    }

    fn round(&self) -> Value {
        self.diff()
            .unwrap_or_else(|e| panic!("round refused: {e:?}"))
    }

    fn denied(&self) {
        match self.diff() {
            Err(e) if e.kind == ErrorKind::Conflict => {
                assert!(e.message.contains("REVIEW_ROUND_DENIED"), "{}", e.message)
            }
            other => panic!("expected REVIEW_ROUND_DENIED, got {other:?}"),
        }
    }

    fn prompt(&self) -> String {
        std::fs::read_to_string(self.other.with_extension("prompt")).unwrap()
    }

    fn short(&self) -> Option<String> {
        std::fs::read_to_string(self.other.with_extension("short")).ok()
    }

    /// A commit writing `text` to `name` in the worktree; its id.
    fn commit(&self, name: &str, text: &str) -> String {
        write(&self.worktree, name, text);
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        self.head()
    }

    fn head(&self) -> String {
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, &self.task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect()
    }

    fn short_events(&self) -> Vec<Value> {
        self.events("review_round_extended")
            .into_iter()
            .filter(|e| e["form"] == "words-only")
            .collect()
    }

    fn pending(&self) -> i64 {
        self.conn()
            .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
            .unwrap()
    }

    /// Five diff rounds on five code commits, the last answering `last`: the cap is spent.
    fn spend_cap(&self, last: &str) -> String {
        for n in 1..=5 {
            self.commit(&format!("code{n}.txt"), "x\n");
            if n == 5 {
                self.reply(last, FULL);
            }
            let r = self.round();
            assert_eq!(r["round"], n, "{r}");
        }
        self.head()
    }
}

#[test]
fn a_words_change_past_the_cap_gets_one_short_round_unasked() {
    let o = org("ws1", "p");
    // An attribute the branch set before the reviewed head, which would show the word file as
    // binary, does not hide its words from the short round.
    o.commit(".gitattributes", "*.tsv -diff\n");
    let h5 = o.spend_cap(CLEAN);
    let h6 = o.commit("words/en.tsv", "key\thello there\n");
    o.reply(CLEAN, SHORT);
    let r = o.round();
    assert_eq!(r["round"], 6, "{r}");
    assert_eq!(r["verdict"], "passed", "{r}");
    assert_eq!(r["extension"]["form"], "words-only", "{r}");
    assert_eq!(
        r["extension"]["paths"],
        json!([{"path": "words/en.tsv", "kind": "word"}]),
        "{r}"
    );
    assert!(r.get("tests").is_none(), "{r}");

    let e = o.short_events();
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!(e[0]["round"], 6, "{e:?}");
    assert_eq!(e[0]["fix"]["from"], json!(h5), "{e:?}");
    assert_eq!(e[0]["fix"]["to"], json!(h6), "{e:?}");
    assert_eq!(
        e[0]["paths"],
        json!([{"path": "words/en.tsv", "kind": "word"}]),
        "{e:?}"
    );

    let p = o.prompt();
    assert!(p.contains(SHORT), "{p}");
    assert!(p.contains("alone"), "{p}");
    // The path rules of the words are asked about in the short round too.
    assert!(p.contains("MAKIBA_RULES.md"), "{p}");
    assert!(!p.contains("TESTS:"), "{p}");
    let d = o
        .short()
        .expect("the round's folder held MAKIBA_SHORT.diff");
    assert!(d.contains("+key\thello there"), "{d}");
    assert!(
        !d.contains("code5.txt"),
        "only the change since round 5: {d}"
    );
    assert_eq!(o.pending(), 0, "the person is not asked");

    // A comment of a plain Rust file is next: round 7, kind comment.
    o.commit(
        "src/lib.rs",
        &LIB.replace("// The answer.", "// The answer, said again."),
    );
    let r = o.round();
    assert_eq!(r["round"], 7, "{r}");
    assert_eq!(
        r["extension"]["paths"],
        json!([{"path": "src/lib.rs", "kind": "comment"}]),
        "{r}"
    );
}

#[test]
fn a_code_change_past_the_cap_is_still_refused() {
    let o = org("ws2", "p");
    o.spend_cap(CLEAN);
    o.commit("src/lib.rs", &LIB.replace("n * 2", "n * 3"));
    o.denied();
    assert!(o.short_events().is_empty());
}

#[test]
fn words_after_a_round_with_a_major_are_refused() {
    let o = org("ws3", "p");
    o.spend_cap(MAJOR);
    o.commit("words/en.tsv", "key\tfixed\n");
    o.denied();
    assert!(o.short_events().is_empty());
}

#[test]
fn a_major_in_a_short_round_stops_the_next_one() {
    let o = org("ws4", "p");
    o.spend_cap(CLEAN);
    o.commit("words/en.tsv", "key\tone\n");
    o.reply(MAJOR, SHORT);
    let r = o.round();
    assert_eq!(r["extension"]["form"], "words-only", "{r}");
    o.commit("words/en.tsv", "key\ttwo\n");
    o.denied();
    assert_eq!(o.short_events().len(), 1);
}

#[test]
fn a_task_has_at_most_three_short_rounds() {
    let o = org("ws5", "p");
    o.spend_cap(CLEAN);
    o.reply(CLEAN, SHORT);
    for n in 1..=3 {
        o.commit("words/en.tsv", &format!("key\t{n}\n"));
        o.round();
    }
    o.commit("words/en.tsv", "key\tfour\n");
    o.denied();
    assert_eq!(o.short_events().len(), 3);
}

#[test]
fn an_unreadable_word_list_counts_as_code() {
    let o = org("ws6", "q");
    o.spend_cap(CLEAN);
    o.commit("words/en.tsv", "key\tthere\n");
    o.denied();
    assert!(o.short_events().is_empty());
}

/// A scratch repository with the base files; its base commit.
fn scratch(word_paths: &str) -> (PathBuf, String) {
    let repo = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    base_files(&repo, word_paths);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    (repo, base)
}

/// A case: what it is, and the change it makes in a repository.
type Change<'a> = (&'a str, &'a dyn Fn(&Path));

/// `classify` of one commit on the scratch repository that `change` makes, from `base` to it.
fn classify_change(change: &dyn Fn(&Path)) -> Option<Vec<(String, Kind)>> {
    let (repo, base) = scratch(WORD_PATHS);
    change(&repo);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "change"]);
    let to = git(&repo, &["rev-parse", "HEAD"]);
    let g = || {
        let mut c = Command::new("git");
        c.arg("-C").arg(&repo);
        c
    };
    classify(&repo, &g, &base, &base, &to)
}

#[test]
fn word_files_and_comments_are_told_from_code_by_program() {
    let words = classify_change(&|r| {
        write(r, "words/en.tsv", "key\thi\n");
        write(r, "words/ja.tsv", "key\tyaa\n");
    });
    assert_eq!(
        words,
        Some(vec![
            ("words/en.tsv".to_string(), Kind::Word),
            ("words/ja.tsv".to_string(), Kind::Word)
        ])
    );
    let comment = classify_change(&|r| {
        write(
            r,
            "src/lib.rs",
            &LIB.replace("// The answer.", "/* Changed. */\n// Twice."),
        )
    });
    assert_eq!(
        comment,
        Some(vec![("src/lib.rs".to_string(), Kind::Comment)])
    );

    let code: [Change; 12] = [
        ("a word file holding a NUL byte", &|r| {
            write(r, "words/en.tsv", "key\0hi\n")
        }),
        ("code", &|r| {
            write(r, "src/lib.rs", &LIB.replace("n * 2", "n * 4"))
        }),
        ("a doc comment", &|r| {
            write(
                r,
                "src/lib.rs",
                &LIB.replace("/// Doubles.", "/// Triples."),
            )
        }),
        ("a // inside a string", &|r| {
            write(r, "src/lib.rs", &LIB.replace("a // b", "a // c"))
        }),
        ("a comment of a test file", &|r| {
            write(r, "tests/a.rs", "// Another test.\n#[test]\nfn a() {}\n")
        }),
        ("a comment of a file holding unit tests", &|r| {
            write(r, "src/unit.rs", &UNIT.replace("// Unit.", "// Units."))
        }),
        ("a trusted word file", &|r| {
            write(r, "trusted/t.tsv", "key\tother\n")
        }),
        ("a listed file that is a program", &|r| {
            write(r, "words/tool.sh", "echo bye\n")
        }),
        ("an added word file", &|r| {
            write(r, "words/fr.tsv", "key\tsalut\n")
        }),
        ("a removed word file", &|r| {
            std::fs::remove_file(r.join("words/ja.tsv")).unwrap()
        }),
        ("words and code", &|r| {
            write(r, "words/en.tsv", "key\thi\n");
            write(r, "file.txt", "second\n");
        }),
        ("nothing", &|_| {}),
    ];
    for (what, change) in code {
        assert_eq!(classify_change(change), None, "{what} counts as code");
    }
}

#[test]
fn a_declared_test_is_never_words() {
    let (repo, base) = scratch(WORD_PATHS);
    write(&repo, "words/en.tsv", "key\tdeclared\n");
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "test\n\nAcceptance-Test: words/en.tsv",
        ],
    );
    let from = git(&repo, &["rev-parse", "HEAD"]);
    write(&repo, "words/en.tsv", "key\tdeclared again\n");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "words"]);
    let to = git(&repo, &["rev-parse", "HEAD"]);
    let g = || {
        let mut c = Command::new("git");
        c.arg("-C").arg(&repo);
        c
    };
    assert_eq!(classify(&repo, &g, &base, &from, &to), None);
}

#[test]
fn a_change_whose_from_is_not_its_ancestor_is_code() {
    let (repo, base) = scratch(WORD_PATHS);
    write(&repo, "words/en.tsv", "key\tleft\n");
    git(&repo, &["commit", "-q", "-am", "left"]);
    let left = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "right", &base]);
    write(&repo, "words/en.tsv", "key\tright\n");
    git(&repo, &["commit", "-q", "-am", "right"]);
    let right = git(&repo, &["rev-parse", "HEAD"]);
    let g = || {
        let mut c = Command::new("git");
        c.arg("-C").arg(&repo);
        c
    };
    assert_eq!(classify(&repo, &g, &base, &left, &right), None);
}
