//! Issue 902: the cut of a review answer's text (`bounded_text` in src/daemon/review.rs, Issue
//! 743) at the exact 64 KiB bound and inside a multi-byte character.
//!
//! An answer of at most 64 KiB is kept whole. A longer one loses its first bytes and starts with
//! the notice `(the answer's first N bytes were cut)` and a newline, the notice counted inside the
//! bound; the room for the notice is reserved with the answer's own length in it, and the cut
//! point moves forward to the next character boundary. The test of Issue 743
//! (tests/review_answer_turn.rs) cuts an ASCII answer far over the bound; these tests pin the
//! three lengths around the bound and a cut that falls inside a character.
//!
//! `bounded_text` is private and runs on every answer of a review round, so the tests reach it as
//! a worker does: through the door's `review` tool, built like tests/review_answer_turn.rs (the
//! door in this process on the stand-in base, the readers stand-in scripts named to the door with
//! `Door::with_review_programs`, a stand-in boundary that runs what follows `--`). The other
//! reader reads the diff and says two messages, a pad and the findings line; the answer's text is
//! the two joined with a blank line, so its length is set to the byte.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The person key of this process's organization.
const PERSON_KEY: &str = "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
/// The findings line, in the reader's last message.
const FINDINGS: &str = "FINDINGS: blocker=0 major=0 minor=0";
/// The bound of an answer's text.
const ANSWER_MAX: usize = 64 * 1024;
/// A character of three bytes in UTF-8.
const WIDE: char = '\u{3042}';

/// The codex line of a command that read the diff.
const READ_DIFF: &str = r#"printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'"#;

/// What the "same" stand-in does: it reads once and answers.
const SAME_OK: &str = r#"cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// A codex stand-in body: it reads the diff, sets `pad` with `make_pad`, then says `$pad` and
/// `last` as two `agent_message`s.
fn other_says_pad(make_pad: &str, last: &str) -> String {
    let mut b = format!("{READ_DIFF}\npad=$({make_pad})\n");
    for m in ["$pad", last] {
        b.push_str(&format!(
            r#"printf '%s\n' "{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"{m}\"}}}}""#
        ));
        b.push('\n');
    }
    b
}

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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(
            root.as_path(),
            &["init", "-q", "--bare", &origin.to_string_lossy()],
        );
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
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

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the stand-ins: the other reader logged in, the same model answering.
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
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, &other_says_pad("true", FINDINGS));
    stand_in(&same, 0, SAME_OK);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
    }

    /// One diff round, on a new commit of `file`, whose other reader says a pad made by `make_pad` and then `last`; the
    /// round must pass with the other reader, and its answer's text is returned.
    fn answer(&self, file: &str, make_pad: &str, last: &str) -> String {
        self.commit(file);
        stand_in(&self.other, 0, &other_says_pad(make_pad, last));
        let v = self.review(json!({"kind": "diff"})).unwrap();
        assert_eq!(v["verdict"], "passed", "{}", head_of(&v.to_string()));
        assert_eq!(v["reader"], "codex", "{}", head_of(&v.to_string()));
        v["text"].as_str().unwrap().to_string()
    }
}

/// The first bytes of a long text, for a failure message.
fn head_of(s: &str) -> &str {
    let mut end = s.len().min(300);
    while !s.is_char_boundary(end) {
        end += 1;
    }
    &s[..end]
}

/// The shell text that makes `n` ASCII bytes.
fn ascii_pad(n: usize) -> String {
    format!("head -c {n} /dev/zero | tr '\\000' x")
}

/// The answer the reader gives with an ASCII pad of the length that makes it `total` bytes.
fn ascii_answer(total: usize) -> (String, String) {
    let n = total - 2 - FINDINGS.len();
    (ascii_pad(n), format!("{}\n\n{FINDINGS}", "x".repeat(n)))
}

/// The notice the cut reserves its room with, for an answer of `len` bytes: the notice is counted
/// inside the bound, its number with as many digits as the answer's length.
fn reserved(len: usize) -> usize {
    format!("(the answer's first {len} bytes were cut)\n").len()
}

/// The cut text's notice and the number it states.
fn notice_of(text: &str) -> (usize, &str) {
    let (first, rest) = text
        .split_once('\n')
        .unwrap_or_else(|| panic!("no notice line: {}", head_of(text)));
    let n = first
        .strip_prefix("(the answer's first ")
        .and_then(|s| s.strip_suffix(" bytes were cut)"))
        .unwrap_or_else(|| panic!("the first line is not the cut notice: {first}"));
    (
        n.parse()
            .unwrap_or_else(|_| panic!("the notice's number does not read: {first}")),
        rest,
    )
}

/// 1. An answer one byte under the bound reaches the worker whole, with no notice.
#[test]
fn an_answer_one_byte_under_the_bound_is_kept_whole() {
    let o = org("c1");
    let (pad, answer) = ascii_answer(ANSWER_MAX - 1);
    assert_eq!(answer.len(), ANSWER_MAX - 1);
    let text = o.answer("a.txt", &pad, FINDINGS);
    assert_eq!(text.len(), answer.len(), "{}", head_of(&text));
    assert!(text == answer, "the answer changed: {}", head_of(&text));
}

/// 2. An answer of exactly 64 KiB reaches the worker whole, with no notice.
#[test]
fn an_answer_at_the_bound_is_kept_whole() {
    let o = org("c2");
    let (pad, answer) = ascii_answer(ANSWER_MAX);
    assert_eq!(answer.len(), ANSWER_MAX);
    let text = o.answer("a.txt", &pad, FINDINGS);
    assert_eq!(text.len(), answer.len(), "{}", head_of(&text));
    assert!(text == answer, "the answer changed: {}", head_of(&text));
}

/// 3. An answer one byte over the bound is cut from its start: the notice states the bytes cut,
///    which are the reserved notice's room and no more, the rest is the answer from there, and
///    the whole fits the bound.
#[test]
fn an_answer_one_byte_over_the_bound_is_cut() {
    let o = org("c3");
    let total = ANSWER_MAX + 1;
    let (pad, answer) = ascii_answer(total);
    let text = o.answer("a.txt", &pad, FINDINGS);
    assert!(text.len() <= ANSWER_MAX, "{} bytes", text.len());
    let (n, rest) = notice_of(&text);
    assert_eq!(n, total - (ANSWER_MAX - reserved(total)), "bytes cut");
    assert!(rest == &answer[n..], "the rest is not the answer's end");
    assert!(text.ends_with(FINDINGS), "the findings line is lost");
}

/// 4. A cut point inside a three-byte character moves forward to the character's end: the notice
///    states the bytes cut up to that boundary, the rest is the answer from there, whole
///    characters only, and the whole fits the bound. The last message carries 0, 1 or 2 more
///    bytes, which moves the cut point against the characters; the test checks that it met a
///    point inside a character and one on a boundary.
#[test]
fn a_cut_inside_a_multi_byte_character_moves_to_its_end() {
    let o = org("c4");
    let chars = 22_000;
    let pad = format!("yes {WIDE} | head -n {chars} | tr -d '\\n'");
    let mut inside = 0;
    let mut on_boundary = 0;
    for extra in 0..3 {
        let last = format!("{}{FINDINGS}", "y".repeat(extra));
        let answer = format!("{}\n\n{last}", WIDE.to_string().repeat(chars));
        let total = answer.len();
        assert!(total > ANSWER_MAX, "{total}");
        let point = total - (ANSWER_MAX - reserved(total));
        assert!(point < chars * WIDE.len_utf8(), "the point is past the pad");
        let expected = (point..).find(|&at| answer.is_char_boundary(at)).unwrap();
        if expected == point {
            on_boundary += 1;
        } else {
            inside += 1;
        }
        let text = o.answer(&format!("a{extra}.txt"), &pad, &last);
        assert!(text.len() <= ANSWER_MAX, "{extra}: {} bytes", text.len());
        let (n, rest) = notice_of(&text);
        assert_eq!(n, expected, "{extra}: bytes cut (the point was {point})");
        assert!(
            rest == &answer[n..],
            "{extra}: the rest is not the answer's end"
        );
        assert!(
            rest.starts_with(WIDE),
            "{extra}: the rest starts inside a character"
        );
        assert!(
            text.ends_with(FINDINGS),
            "{extra}: the findings line is lost"
        );
    }
    assert_eq!((inside, on_boundary), (2, 1), "the cases were not met");
}
