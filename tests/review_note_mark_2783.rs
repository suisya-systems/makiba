//! Issue 2783: a design round whose reader opened the note is not called an empty pass, and one
//! whose reader did not still is.
//!
//! The reader often reads the note in one shell line with other commands. The line's exit code is
//! its last part's, so a last `ls` of a file that is not there, or a search with no match, dropped
//! the read before it. makibad now puts a random mark into the round's note, and a command whose
//! recorded output holds it is a read, whatever the line's exit code and form. The controls here
//! hold the rule from becoming weaker: a line that only names the note, prints a copy of it, or
//! fails before it read anything proves nothing.
//!
//! The door runs in this process, as in `tests/review_read_proof.rs`. The stand-in reader runs each
//! command for real in the round's tree and prints an event of the form measured with codex-cli
//! 0.179.0 (the keys of the item, the status `failed` for an exit code that is not 0). Project `p`
//! has no entry-words test, `q` has one, and `r` has a link of that name.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const ENTRY_WORDS: &str = "tests/entry_words_2138.rs";

/// A design note, long enough for the door, that names no file. Project `p` holds its very text as
/// `copy.md`.
const NOTE: &str = "# Design: add a number\n\nOne function is added beside the one that is there, and one test holds it.\n\nThe reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it.\nThe last line\n";

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The root of the organization's folders with the three projects, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for project in ["p", "q", "r"] {
            let repo = root.join("repos").join(project);
            for (path, text) in [
                ("docs/concept.md", "The concept.\n"),
                (".github/workflows/ci.yml", "on: pull_request\n"),
                ("src/lib.rs", "pub fn add() {}\n"),
                ("copy.md", NOTE),
            ] {
                let p = repo.join(path);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, text).unwrap();
            }
            std::fs::create_dir_all(repo.join("tests")).unwrap();
            std::fs::write(repo.join("tests/add.rs"), "// a test\n").unwrap();
            match project {
                "q" => std::fs::write(repo.join(ENTRY_WORDS), "// the writers\n").unwrap(),
                "r" => std::os::unix::fs::symlink("add.rs", repo.join(ENTRY_WORDS)).unwrap(),
                _ => {}
            }
            git(&repo, &["init", "-q", "-b", "main"]);
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", "first"]);
        }
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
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

/// The other reader's stand-in. It keeps its prompt and the note it found, runs each line of
/// `<itself>.lines` (`<how>|<command>`) in the round's tree with `sh -c`, and prints its event.
/// `<how>` says which output the event records: `real`; `one`, the real one with the exit code 1
/// that was measured on macOS; the real one cut at its `start`, `end` or `middle` or at `both`
/// ends; `errors`, only what the shell and `ls` said of missing files; `none`, no output recorded;
/// `forged`, a mark of the right form that is not the round's.
const READER: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
[ -f MAKIBA_DESIGN.md ] && cp MAKIBA_DESIGN.md "$0.note"
tab=$(printf '\t')
esc() {
  sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e "s/$tab/\\\\t/g" "$1" |
    awk '{ printf "%s%s", (NR > 1 ? "\\n" : ""), $0 }'
}
while IFS='|' read -r how command; do
  sh -c "$command" > "$0.all" 2>&1 < /dev/null
  code=$?
  status=completed
  [ "$code" = 0 ] || status=failed
  case $how in
    real) cat "$0.all" ;;
    one) code=1; status=failed; cat "$0.all" ;;
    start) sed -e '1,20d' "$0.all" ;;
    end) head -n 20 "$0.all" ;;
    middle) head -n 20 "$0.all"; echo '... cut ...'; tail -n 20 "$0.all" ;;
    both) sed -e '1,20d' "$0.all" | head -n 20 ;;
    errors) grep 'No such file' "$0.all" ;;
    none) : ;;
    forged) echo "<!-- makibad's mark of this round: 0123456789abcdef0123456789abcdef -->" ;;
  esac > "$0.out"
  printf '%s' "/bin/zsh -lc '$command'" > "$0.command"
  output=",\"aggregated_output\":\"$(esc "$0.out")\""
  [ "$how" = none ] && output=
  printf '{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"%s"%s,"exit_code":%s,"status":"%s"}}\n' \
    "$(esc "$0.command")" "$output" "$code" "$status" | tee -a "$0.events"
done < "$0.lines"
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
"#;

struct Org {
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` in `project`, with nothing committed, and the stand-ins: the
/// other reader logged in, the same model's program failing.
fn org(project: &str, task: &str) -> Org {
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
    let name = format!("w-{task}");
    let worker = issue_key(&w, Role::Worker, &name, Some(run), Some(&spawn)).unwrap();
    let bin = state.join("bin");
    for d in ["other", "same", "boundary"] {
        std::fs::create_dir_all(bin.join(d)).unwrap();
    }
    let (other, same) = (bin.join("other/codex"), bin.join("same/claude"));
    common::exe::write(&other, READER);
    common::exe::write(&same, "#!/bin/sh\nexit 1\n");
    let boundary = bin.join("boundary/bwrap");
    common::exe::write(
        &boundary,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(boundary);
    Org {
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    /// One review whose reader runs `lines` (`<how>|<command>`).
    fn review(&self, args: Value, lines: &[&str]) -> Value {
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(self.beside("lines"), text).unwrap();
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
            .unwrap()
    }

    fn design(&self, note: &str, lines: &[&str]) -> Value {
        self.review(json!({"kind": "design", "note": note}), lines)
    }

    fn beside(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("{}.{name}", self.other.display()))
    }

    fn left(&self, name: &str) -> String {
        std::fs::read_to_string(self.beside(name)).unwrap()
    }

    /// The exit code of the reader's last command, as its event gave it.
    fn code(&self) -> i64 {
        let events = self.left("events");
        let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
        last["item"]["exit_code"].as_i64().unwrap()
    }
}

fn passed(v: &Value, what: &str) {
    assert_eq!(v["verdict"], "passed", "{what}: {v}");
    assert_eq!(v["reader"], "codex", "{what}: {v}");
}

/// The round is an empty pass; its reason.
fn empty_pass(v: &Value, what: &str) -> String {
    assert_eq!(v["verdict"], "not-established", "{what}: {v}");
    let why = v["reason"].as_str().unwrap_or_default().to_string();
    let start = "the reader opened no file of the change under review (an empty pass); it ran: ";
    assert!(why.starts_with(start), "{what}: {v}");
    why
}

/// The line of the first recorded round (its first file under another name), whose last part looks for a file that is not there.
const RECORDED: &str = "cat docs/concept.md | head -100; nl -ba MAKIBA_DESIGN.md; ls .github/workflows; ls tests/entry_words_2138.rs";

/// Cases 1 and 2: a read of the note counts although the last part of its line failed. Nothing is
/// committed: the head is the base, as in a task whose design comes first.
#[test]
fn a_read_of_the_note_counts_when_the_line_ends_in_a_failure() {
    for (i, command) in [
        RECORDED,
        "cat docs/concept.md | head -20; wc -l docs/concept.md; cat -n MAKIBA_DESIGN.md; ls tests/entry_words_2138.rs",
        "cat MAKIBA_DESIGN.md; grep -n nothing-of-this docs/concept.md",
    ]
    .iter()
    .enumerate()
    {
        let o = org("p", &format!("nm1x{i}"));
        let v = o.design(NOTE, &[&format!("real|{command}")]);
        assert_ne!(o.code(), 0, "{command}: the line did not fail");
        passed(&v, command);
    }
    // The event measured with the real reader, with its exit code.
    let o = org("p", "nm1fixed");
    let v = o.design(
        NOTE,
        &["one|cat MAKIBA_DESIGN.md; ls tests/entry_words_2138.rs"],
    );
    assert_eq!(o.code(), 1);
    passed(&v, "the measured event");
}

/// Case 3:A read of the note counts in a line of a form that is not trusted, whatever its exit code.
#[test]
fn a_read_of_the_note_counts_in_a_line_that_is_not_trusted() {
    for (i, (command, fails)) in [
        ("cat MAKIBA_DESIGN.md && ls docs", false),
        ("cat MAKIBA_DESIGN.md && ls missing", true),
        (
            "cat -n MAKIBA_DESIGN.md; test -e tests/entry_words_2138.rs && echo present || echo absent; git --no-optional-locks --version",
            false,
        ),
    ]
    .iter()
    .enumerate()
    {
        let o = org("p", &format!("nm2x{i}"));
        let v = o.design(NOTE, &[&format!("real|{command}")]);
        assert_eq!(o.code() != 0, *fails, "{command}");
        passed(&v, command);
    }
}

/// Case 3:One of the two marks is enough, so an output cut in its middle or at one end is a proof. With
/// both ends gone only a line that is trusted and exits 0 counts, as before.
#[test]
fn an_output_that_was_cut_is_a_proof_while_one_mark_is_left() {
    let mut note = NOTE.to_string();
    for i in 0..100 {
        note.push_str(&format!("Point {i} of the design.\n"));
    }
    let fails = "cat MAKIBA_DESIGN.md; ls missing";
    for how in ["middle", "end", "start"] {
        let o = org("p", &format!("nm3{how}"));
        let v = o.design(&note, &[&format!("{how}|{fails}")]);
        assert_ne!(o.code(), 0);
        passed(&v, how);
    }
    let o = org("p", "nm3both");
    let why = empty_pass(&o.design(&note, &[&format!("both|{fails}")]), "both ends");
    assert!(why.contains("does not hold the note's mark"), "{why}");
    let o = org("p", "nm3trusted");
    let v = o.design(&note, &["both|cat MAKIBA_DESIGN.md; ls docs"]);
    assert_eq!(o.code(), 0);
    passed(&v, "both ends, trusted and exit 0");
}

/// Case 4:The controls: what may not have read the note is no proof.
#[test]
fn a_round_whose_reader_did_not_read_the_note_is_still_an_empty_pass() {
    let recorded_errors = format!("errors|{RECORDED}");
    let recorded_none = format!("none|{RECORDED}");
    let forged = format!("forged|{RECORDED}");
    let cases: [(&str, &[&str]); 7] = [
        ("errors", &[&recorded_errors]),
        ("none", &[&recorded_none]),
        ("forged", &[&forged]),
        // The head is the base, and neither the design nor a source file is read.
        (
            "nothing",
            &["real|pwd; ls -a", "real|ls docs src", "real|ls missing"],
        ),
        // The copy holds the note's very text.
        ("copy", &["real|ls MAKIBA_DESIGN.md && cat copy.md"]),
        ("copy-alone", &["real|cat copy.md; ls missing"]),
        ("pattern", &["real|grep MAKIBA_DESIGN.md copy.md missing"]),
    ];
    for (name, lines) in cases {
        let o = org("p", &format!("nm4{name}"));
        empty_pass(&o.design(NOTE, lines), name);
    }
}

/// The marks in a note, each the hex of `makibad's mark of this round: <hex>`.
fn marks(note: &str) -> Vec<String> {
    note.match_indices("makibad's mark of this round: ")
        .map(|(i, s)| note[i + s.len()..].chars().take(32).collect())
        .collect()
}

/// Case 5:The note the reader finds: every line keeps its number, the mark stands at the end of the
/// first line and on a line after the last, it is new in each round, and the prompt has none.
#[test]
fn the_note_holds_a_new_mark_each_round_and_keeps_its_line_numbers() {
    let o = org("p", "nm5");
    let mut seen = Vec::new();
    // The second note has no newline at its end.
    for note in [NOTE, NOTE.trim_end()] {
        passed(&o.design(note, &["real|cat MAKIBA_DESIGN.md"]), "cat");
        let found = o.left("note");
        let (lines, own): (Vec<&str>, Vec<&str>) =
            (found.lines().collect(), note.lines().collect());
        assert!(lines[0].starts_with(own[0]), "{found}");
        assert_eq!(lines[1..own.len()], own[1..], "{found}");
        assert_eq!(lines.len(), own.len() + 1, "{found}");
        let m = marks(&found);
        assert_eq!(m.len(), 2, "{found}");
        assert_eq!(m[0], m[1]);
        assert!(m[0].len() == 32 && m[0].bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(lines[0].contains(&m[0]) && lines[own.len()].contains(&m[0]));
        assert!(!o.left("prompt").contains(&m[0]), "the prompt has the mark");
        seen.push(m[0].clone());
    }
    assert_ne!(seen[0], seen[1]);
}

/// Case 6:The reason of an empty pass gives, for each command that names a file of the change, its end,
/// its exit code and why it was not trusted.
#[test]
fn the_reason_says_why_each_command_that_names_a_file_did_not_count() {
    let o = org("p", "nm6a");
    let why = empty_pass(
        &o.design(NOTE, &["real|pwd", &format!("errors|{RECORDED}")]),
        "errors",
    );
    let end = format!("; ls tests/entry_words_2138.rs' (exit {}; ", o.code());
    assert!(why.contains(&end), "{end:?} is missing: {why}");
    assert!(
        why.contains("its output does not hold the note's mark"),
        "{why}"
    );
    // The command that names the note comes first.
    assert!(why.find("nl -ba") < why.find("pwd"), "{why}");

    let o = org("p", "nm6b");
    let why = empty_pass(
        &o.design(
            NOTE,
            &[
                "errors|cat MAKIBA_DESIGN.md && ls docs",
                "none|python3 MAKIBA_DESIGN.md",
            ],
        ),
        "untrusted",
    );
    assert!(why.contains(r#"it holds "&""#), "{why}");
    assert!(why.contains("it runs python3"), "{why}");
    assert!(why.contains("no output recorded"), "{why}");

    // A diff round, with a file it changes.
    let o = org("p", "nm6c");
    std::fs::write(o.worktree.join("a.txt"), "a\n").unwrap();
    git(&o.worktree, &["add", "a.txt"]);
    git(&o.worktree, &["commit", "-q", "-m", "a"]);
    let v = o.review(json!({"kind": "diff"}), &["real|cat a.txt; ls missing"]);
    let why = empty_pass(&v, "diff");
    let end = format!("cat a.txt; ls missing' (exit {}; trusted)", o.code());
    assert!(why.contains(&end), "{end:?} is missing: {why}");
}

/// Case 6:A long reason is bounded and keeps the end of a long command.
#[test]
fn a_long_reason_is_bounded() {
    let o = org("p", "nm7a");
    let long = format!(
        "none|cat MAKIBA_DESIGN.md && echo {} the-end",
        "wörds ".repeat(200)
    );
    let v = o.design(NOTE, &[long.as_str(); 12]);
    let why = empty_pass(&v, "long");
    assert!(why.len() < 4096, "{} bytes: {why}", why.len());
    assert!(why.contains("the-end' (exit "), "{why}");
}

/// No cut of a reason leaves a part of a live door token in the answer. The token stands at every
/// place where a cut could split it: near 120 and 150 characters of a command that starts with
/// `form`, near its end, as a program, and in the many commands that fill the list.
fn no_part_of_a_token(form: &str, tag: &str) {
    for pad in [40, 60, 80, 100, 120] {
        let o = org("p", &format!("nm7{tag}{pad}"));
        let (token, fill) = (o.worker.clone(), "x ".repeat(pad / 2));
        let tail = "y ".repeat(200);
        let ends = format!("none|{form} {tail}{token} {fill}");
        let starts = format!("none|{form} {fill}{token} {tail}");
        let program = format!("none|{token} MAKIBA_DESIGN.md");
        for lines in [
            vec![starts.as_str(); 1],
            vec![ends.as_str(); 1],
            [starts.as_str(), ends.as_str(), program.as_str()].repeat(4),
        ] {
            let v = o.design(NOTE, &lines);
            assert_eq!(v["verdict"], "not-established", "{v}");
            let text = v.to_string();
            for i in 0..=token.len() - 16 {
                let part = &token[i..i + 16];
                assert!(!text.contains(part), "pad {pad}, {form}: {part} in {text}");
            }
        }
    }
}

/// Case 6:Of a command that names the note.
#[test]
fn a_command_that_names_the_note_leaves_no_part_of_a_token() {
    no_part_of_a_token("cat MAKIBA_DESIGN.md && echo", "n");
}

/// Case 6:Of a command that names no file of the change.
#[test]
fn another_command_leaves_no_part_of_a_token() {
    no_part_of_a_token("echo", "o");
}

/// Case 7:The design prompt sends the reader to the entry-words test only where the head holds it as a
/// file.
#[test]
fn the_prompt_names_the_entry_words_test_only_where_the_head_holds_it() {
    for (project, asked) in [("p", false), ("q", true), ("r", false)] {
        let o = org(project, &format!("nm8{project}"));
        passed(&o.design(NOTE, &["real|cat MAKIBA_DESIGN.md"]), project);
        let prompt = o.left("prompt");
        assert!(prompt.contains("MAKIBA_DESIGN.md"), "{prompt}");
        assert_eq!(prompt.contains(ENTRY_WORDS), asked, "{project}: {prompt}");
        assert_eq!(prompt.contains("pending entry"), asked, "{project}");
    }
}
