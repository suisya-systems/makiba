//! The check of a test commit when it is made (Issue 322, line L-K9), run by the git hook
//! `commit-msg` after the secret scanner (`git_hook`), and the one place of the scan that says
//! whether a test target starts `makibad` other than through `tests/common/makibad.rs` (Issue
//! 312; `tests/knowledge_isolation.rs` runs the same functions over every target).
//!
//! A declared-test commit cannot change once anything past it is pushed, so its flaws are refused
//! before it exists. A message that declares `Acceptance-Test` (a line starting with that key, or
//! a trailer git reads under it) is refused when:
//!
//! 1. it has more such lines than git reads as trailers (`git interpret-trailers --parse`), as on
//!    pull request 308, where a blank line before `Co-Authored-By` left the key out of the block;
//! 2. the run's project has a `prepare-commit-msg` or `commit-msg` hook of its own: it runs after
//!    git wrote the commit's tree, so what it stages is in the index read here and not in the
//!    commit (and a `commit-msg` hook may add the declaration itself);
//! 3. a declared path names no file the commit adds or changes against HEAD (nor a folder holding
//!    one). Git tells the hook nothing of `--amend`, so an amend is judged against the commit it
//!    amends: an amend that does not change the declared file again is refused, and the refusal
//!    names the remedy (`git reset --soft HEAD~1`, then commit again);
//! 4. a declared Rust test target, as the index holds it, starts makibad directly, as on pull
//!    requests 315 and 316. Only a test that names makiba (its crate or binary) is scanned: the
//!    rule is makiba's own, and another project's test may well say "daemon";
//! 5. the acceptance checker's `--test-commit` mode refuses it (Issue 2318): a path the commit
//!    changes that it neither declares (`Acceptance-Test`, `Acceptance-Kept`) nor may change as a
//!    test helper, such as an existing test it deletes. The push refuses such a commit (Issue
//!    1490), and by then it is made; so the hook runs the push's own runner
//!    (`gate::test_commit_refusals`) on a throwaway commit object of the index's tree, with HEAD
//!    as parent and the trailers git reads from the message. Known limit: git tells the hook
//!    nothing of `--amend`, so an amend is judged with the commit it amends as parent, and a path
//!    that commit already changed is not seen here; the push still refuses it.
//!
//! Issue 2401: a message that declares `Acceptance-Build` (a build manifest the test commit
//! changes) is read too: it is refused when it has more such lines than git reads as trailers, and
//! otherwise goes to rule 5, where the checker judges each value (a build manifest by file name
//! that the commit adds or modifies, beside an `Acceptance-Test`).
//!
//! Issue 2635: a commit that passes is also read for ignored tests (`#[ignore]`) in the Rust files
//! it declares or keeps, and a note on standard error names each and says what follows at the
//! head (`ignored_note`). It refuses nothing. As rules 1 to 5, it is held only where git runs
//! `commit-msg` (`git commit`): a test commit made by `git am`, a cherry-pick, a revert or a
//! rebase's pick gets no note.
//!
//! Lines below git's own scissors block (its scissors line followed by its comment "Do not modify
//! or remove the line above.", written when git opens the editor itself) are not counted, since
//! git drops them; a scissors line written by hand cuts nothing, since git keeps it and what is
//! below it in a commit made with `-F`, and the push counts a key line there
//! (`daemon::gate::stray_trailer`; Issue 532). After any scissors line with git's comment
//! character, the lines from the first `diff --git` line on are not counted either, so the `-v`
//! diff below the block of a translated git (whose comment is another text) is not counted (Issue
//! 988). Known limits: a `-F` message that copies git's whole block by hand, or that has a
//! scissors line written by hand followed by a `diff --git` line, is cut here and kept by git, so
//! a key line below the cut passes here and is refused at the push; git's block is not recognised
//! under a translated git, with `core.commentChar=auto` when it picks a character other than `#`,
//! or where git cuts at a hand-written line (`-e` with `-F` and `--cleanup=scissors`), and then
//! the lines below it (above a diff, under a translated git) are counted, so the hook may refuse
//! a commit git would cut.
//!
//! A message with no such line and no such trailer is not read further. What cannot be read
//! refuses, as the scanner does.

use super::Refusal;
use super::git_hook::{PROJECT_KEY, git, staged};
use std::path::Path;

/// The line this check holds: the test-first proof of the acceptance gate.
const LINE: crate::lines::Id = crate::lines::L_K9;

/// The trailer key, as the merge gate reads it.
const KEY: &str = crate::daemon::gate::TRAILER;

/// Issue 2401: the trailer key of a build manifest the test commit declares.
const BUILD_KEY: &str = crate::daemon::gate::BUILD_TRAILER;

/// What git's scissors line holds after the comment character.
const CUT: &str = " ------------------------ >8 ------------------------";

/// What the line git writes after its scissors line holds after the comment character. Only a
/// scissors line followed by it is git's own, and git drops it and all below; git keeps a
/// scissors line written by hand in a commit made with `-F` (Issue 532). A translated git writes
/// it in another language, and `kept` then cuts at the diff below the block (Issue 988).
const CUT_NOTE: &str = " Do not modify or remove the line above.";

/// Why each refusal matters, said once.
const FINAL: &str = "a test commit cannot change once anything past it is pushed";

/// Whether `rel` (a path from the repository's root) is a Cargo test target: `tests/<name>.rs`,
/// or `tests/<name>/main.rs`, `tests/common/main.rs` included, as Cargo discovers them and as the
/// `run` column of `tests/fixtures/test_classes.tsv` says (Issue 2313).
pub fn is_test_target(rel: &str) -> bool {
    let Some(r) = rel.strip_prefix("tests/") else {
        return false;
    };
    match r.split_once('/') {
        None => r.ends_with(".rs") && r.len() > 3,
        Some((dir, rest)) => rest == "main.rs" && !dir.is_empty(),
    }
}

/// Every line of the Rust source `text` that starts makibad directly, with its 1-based number and
/// its code: a call of `makiba::daemon::run*` or `main`, or of the binary's `daemon` or `up`, or an
/// import of those functions. Code only: what follows `//` on a line is left out.
pub fn direct_starts(text: &str) -> Vec<(usize, String)> {
    let direct = [
        "daemon::run(",
        "daemon::run_with(",
        "daemon::run_until(",
        "daemon::main(",
        "\"daemon\"",
        "arg(\"up\")",
        "args([\"up\"",
        "args(&[\"up\"",
        "makiba(&[\"up\"",
    ];
    let mut found = Vec::new();
    let mut in_use = false;
    for (i, line) in text.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        let code = code.trim();
        // `use makiba::daemon::{..., run_until, ...}` and its continuation lines.
        if code.starts_with("use makiba::daemon::") || code.starts_with("use makiba::daemon;") {
            in_use = !code.ends_with(';');
        }
        let imported = (code.starts_with("use makiba::daemon::") || in_use)
            && ["run", "run_with", "run_until", "main"].iter().any(|f| {
                code.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .any(|w| w == *f)
            });
        if code.ends_with(';') {
            in_use = false;
        }
        if imported || direct.iter().any(|p| code.contains(p)) {
            found.push((i + 1, code.to_string()));
        }
    }
    found
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The value of a line that starts with the key (case aside, spaces allowed before the colon).
fn key_value(line: &str) -> Option<&str> {
    key_value_of(line, KEY)
}

/// The value of a line that starts with `key`, read as `key_value` reads the test key.
fn key_value_of<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let t = line.trim_start();
    let head = t.get(..key.len())?;
    if !head.eq_ignore_ascii_case(key) {
        return None;
    }
    let rest = t[key.len()..].trim_start_matches([' ', '\t']);
    rest.strip_prefix(':').map(str::trim)
}

/// A declared path as the merge gate and the acceptance checker read it: trimmed, empty and `.`
/// segments dropped; nothing left is `.`.
fn normalized(value: &str) -> String {
    let parts: Vec<&str> = value
        .trim()
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

/// Whether `file` is `path` or inside it.
fn under(file: &str, path: &str) -> bool {
    file == path
        || file
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The lines of `message` git keeps: those above git's own scissors block, when there is one
/// with git's comment character (`#`, or `core.commentChar`): the scissors line followed by
/// git's comment `CUT_NOTE` with the same character. A scissors line without it, or with another
/// character, cuts nothing by itself. After any scissors line with git's comment character, the
/// lines from the first `diff --git` line on are left out too, so the `-v` diff below a
/// translated git's block, whose comment is not `CUT_NOTE`, is not counted (Issue 988).
fn kept(message: &str) -> Vec<&str> {
    let configured = git(&["config", "--get", "core.commentChar"])
        .map(text)
        .unwrap_or_default();
    let configured = configured.trim();
    let lines: Vec<&str> = message.lines().collect();
    let comment = |c: &str| c == "#" || (!configured.is_empty() && c == configured);
    let scissors = |i: usize| lines[i].strip_suffix(CUT).is_some_and(comment);
    let gits_own = |i: usize| {
        lines[i].strip_suffix(CUT).is_some_and(|c| {
            comment(c)
                && lines
                    .get(i + 1)
                    .and_then(|next| next.strip_suffix(CUT_NOTE))
                    .is_some_and(|n| n == c)
        })
    };
    let first_scissors = (0..lines.len()).find(|&i| scissors(i));
    let diff_after_scissors =
        |i: usize| first_scissors.is_some_and(|s| s < i) && lines[i].starts_with("diff --git ");
    let end = (0..lines.len())
        .find(|&i| gits_own(i) || diff_after_scissors(i))
        .unwrap_or(lines.len());
    lines[..end].to_vec()
}

/// The trailer lines git reads in the message file `file` (`--no-divider`: a commit's trailers
/// read none), as `git interpret-trailers --parse` prints them: in the repository's own separator,
/// so git reads them back under the same configuration.
fn parsed_trailers(file: &str) -> Result<String, String> {
    Ok(text(git(&[
        "interpret-trailers",
        "--parse",
        "--no-divider",
        file,
    ])?))
}

/// The values git reads under the key in the message file `file`, with the repository's own
/// separators.
fn read_values(file: &str) -> Result<Vec<String>, String> {
    Ok(values(&parsed_trailers(file)?))
}

/// The values under the key in `parsed`, the output of `parsed_trailers`.
fn values(parsed: &str) -> Vec<String> {
    values_of(parsed, KEY)
}

/// The values under `key` in `parsed`, read as `values` reads the test key.
fn values_of(parsed: &str, key: &str) -> Vec<String> {
    parsed
        .lines()
        .filter_map(|l| {
            let end = l
                .find(|c: char| !(c.is_alphanumeric() || c == '-'))
                .unwrap_or(l.len());
            let rest = l[end..].trim_start();
            let sep = rest.chars().next()?;
            l[..end]
                .eq_ignore_ascii_case(key)
                .then(|| rest[sep.len_utf8()..].trim().to_string())
        })
        .collect()
}

/// The line the design check holds (Issue 337).
const DESIGN_LINE: crate::lines::Id = crate::lines::L_K13;

/// Issue 337 (line L-K13): a commit is refused while `makibad`'s marker
/// `<hooks path>/design-wait/<task>` exists, the task being the name of the run's git folder
/// `<state>/git/<task>`. The marker holds the reason: the task was dispatched design-first and the
/// person has not said yes to its design (`push::design_wait`); or, Issue 2812, its kept change
/// touches the project's hold list and no design of it is approved yet. A commit whose message
/// declares a test (a line starting with the key, spaces or a tab allowed before the colon, case aside; or a
/// trailer git reads under it) is refused as a test commit before its design's yes. Issue 2463:
/// any other commit is refused too, merge commits included: one made while the design waits would
/// come before the test commit, which the push then refuses (line L-K9, `gate::check_first` wants
/// the test commit's parent in the base), and the branch must be rebuilt. With no commit of its
/// own the branch takes the base in by a fast-forward, which makes no commit and runs no hook.
/// Run before `check`, so its refusal is the one shown, and from `prepare-commit-msg` and
/// `applypatch-msg` as well (`git_hook`), which git runs for the commits that run no `commit-msg`
/// (cherry-pick, revert, a rebase's picks, `git am`). A commit where the hooks path or the git
/// folder cannot be read is refused too. The push holds the declared test's side of the line
/// outside the worker's git, which reads its own command line and environment.
pub fn design_wait(file: &str, message: &[u8]) -> Result<(), Refusal> {
    let message = String::from_utf8_lossy(message);
    let written = kept(&message)
        .into_iter()
        .find(|l| key_value(l).is_some())
        .map(|l| l.trim().to_string());
    let declared = match written {
        Some(l) => Some(l),
        None => {
            let unread = |why: String| Refusal::new(DESIGN_LINE, "the commit message", why);
            if read_values(file).map_err(unread)?.is_empty() {
                None
            } else {
                Some(format!("{KEY} (a trailer)"))
            }
        }
    };
    let line = declared.clone().unwrap_or_else(|| "the commit".to_string());
    let cannot = |why: String| {
        let what = match declared {
            Some(_) => "the commit declares a test, and whether its design is approved",
            None => "whether the task's design is approved, before which no commit of it is made,",
        };
        Refusal::new(
            DESIGN_LINE,
            line.clone(),
            format!("{what} cannot be read ({why}); {FINAL}"),
        )
    };
    let hooks = text(git(&["config", "--get", "core.hooksPath"]).map_err(&cannot)?);
    let common =
        text(git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]).map_err(&cannot)?);
    let task = Path::new(common.trim_end_matches('\n'))
        .file_name()
        .ok_or_else(|| cannot(format!("the git folder {common:?} has no name")))?
        .to_string_lossy()
        .into_owned();
    let marker = Path::new(hooks.trim_end_matches('\n'))
        .join(crate::daemon::prepare::DESIGN_WAIT)
        .join(&task);
    if !marker_present(&marker).map_err(&cannot)? {
        return Ok(());
    }
    let why = std::fs::read_to_string(&marker).unwrap_or_else(|e| {
        format!("task {task} waits for the person's approval of its design ({e})")
    });
    if declared.is_none() {
        return Err(Refusal::new(
            DESIGN_LINE,
            line,
            format!(
                "{}; no commit of the task is made before the design is approved: one made now would come before the test commit, the push refuses a test commit that is not the branch's first (line L-K9), and the branch would have to be rebuilt. Keep a design or a document the person is to read in .makiba-keep/ and give its text in the blocked report; commit it after the test commit (or after the yes, where the task makes no test commit). git merge of the base still goes, as a fast-forward that makes no commit",
                why.trim()
            ),
        ));
    }
    // Issue 2812: the reason of a task held for the hold list says itself who may approve.
    let wait = if why.contains(crate::daemon::design_approval::HOLD_NEXT) {
        ""
    } else {
        ": report the design and wait for the person's yes to its pending entry of stop kind design"
    };
    Err(Refusal::new(
        DESIGN_LINE,
        line,
        format!(
            "{}; the test commit is not made before the design is approved{wait}; {FINAL}",
            why.trim()
        ),
    ))
}

/// Check the commit whose message file is `file`, holding `message`.
pub fn check(file: &str, message: &[u8]) -> Result<(), Refusal> {
    let cannot = |why: String| Refusal::new(LINE, "the commit message", why);
    let message = String::from_utf8_lossy(message);
    // The lines of the key, as written, with their numbers.
    let written: Vec<(usize, &str, &str)> = kept(&message)
        .into_iter()
        .enumerate()
        .filter_map(|(i, l)| key_value(l).map(|v| (i + 1, l.trim(), v)))
        .collect();
    let parsed = parsed_trailers(file).map_err(cannot)?;
    let read = values(&parsed);
    // Issue 2401: the build manifests the commit declares; a message that declares only them
    // goes on to rule 5, where the acceptance checker refuses a declaration with no test.
    let build_written = kept(&message)
        .into_iter()
        .filter(|l| key_value_of(l, BUILD_KEY).is_some())
        .count();
    let build_read = values_of(&parsed, BUILD_KEY).len();
    if written.is_empty() && read.is_empty() && build_written == 0 && build_read == 0 {
        return Ok(());
    }
    if build_written > build_read {
        return Err(Refusal::new(
            LINE,
            format!("{BUILD_KEY} ({build_written} lines, {build_read} read)"),
            format!(
                "the commit message has an {BUILD_KEY} line that git does not read as a trailer, so the commit would not declare the build manifest it names: put {BUILD_KEY}, {KEY} and Co-Authored-By in one last paragraph with no blank line between them (git interpret-trailers --parse shows what git reads); {FINAL}"
            ),
        ));
    }

    // 1. Every line of the key is a trailer git reads.
    if written.len() > read.len() {
        let mut left = read.clone();
        let mut stray = Vec::new();
        for (n, line, value) in &written {
            match left.iter().position(|r| r == value) {
                Some(at) => {
                    left.remove(at);
                }
                None => stray.push((*n, *line)),
            }
        }
        if stray.is_empty() {
            stray = written.iter().map(|(n, l, _)| (*n, *l)).collect();
        }
        let numbers: Vec<String> = stray.iter().map(|(n, _)| n.to_string()).collect();
        let lines: Vec<&str> = stray.iter().map(|(_, l)| *l).collect();
        return Err(Refusal::new(
            LINE,
            lines.join("; "),
            format!(
                "the commit message has an {KEY} line that git does not read as a trailer (line {}), so the commit would declare no test: put {KEY} and Co-Authored-By in one last paragraph with no blank line between them (git interpret-trailers --parse shows what git reads); {FINAL}",
                numbers.join(", ")
            ),
        ));
    }

    // 2. No project hook runs after git wrote the commit's tree: prepare-commit-msg before both
    // checks, commit-msg between the scanner's two. What either stages is in the index read here
    // and not in the commit, and a commit-msg hook may also add the declaration itself.
    if let Ok(dir) = git(&["config", "--get", PROJECT_KEY]) {
        let dir = text(dir);
        for name in ["prepare-commit-msg", "commit-msg"] {
            let hook = Path::new(dir.trim_end_matches('\n')).join(name);
            if is_executable(&hook) {
                let shown = hook.display().to_string();
                return Err(Refusal::new(
                    LINE,
                    shown.clone(),
                    format!(
                        "the project's {name} hook {shown} runs after git wrote the commit's tree and may stage what the commit does not hold, so the declared tests cannot be read as committed: make the test commit where that hook is not run, or ask the person; {FINAL}"
                    ),
                ));
            }
        }
    }

    // 3. Every declared path is a file the commit adds or changes, or a folder holding one.
    let changed: Vec<String> = staged()
        .map_err(cannot)?
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    // A declaration the merge gate rejects (`gate::find_manifest`) is refused before it is
    // normalized: an absolute path, a `..` segment, a backslash, a leading `-`.
    if let Some(v) = read.iter().find(|v| {
        v.starts_with('/')
            || v.split('/').any(|s| s == "..")
            || v.contains('\\')
            || v.starts_with('-')
    }) {
        return Err(Refusal::new(
            LINE,
            format!("{KEY}: {v}"),
            format!(
                "the commit declares {v:?}, a path the merge gate rejects (absolute, with a .. segment, a backslash or a leading -): declare the test file by its path from the repository's root, such as tests/<name>.rs; {FINAL}"
            ),
        ));
    }
    let declared: Vec<String> = read.iter().map(|v| normalized(v)).collect();
    if let Some(d) = declared
        .iter()
        .find(|d| !changed.iter().any(|f| under(f, d)))
    {
        return Err(Refusal::new(
            LINE,
            format!("{KEY}: {d}"),
            format!(
                "the commit declares {d}, which it neither adds nor changes: declare the test file this commit adds, or add it in this commit. The check reads the index against HEAD, so an amend that does not change the declared file again is refused: to change a test commit already made, run git reset --soft HEAD~1 and commit again; {FINAL}"
            ),
        ));
    }

    // 4. No declared Rust test starts makibad directly, as the index holds it. The rule is
    // makiba's own: only a test that names the makiba crate or binary is scanned, so a test of
    // another project that says "daemon" is not refused.
    let index = git(&["ls-files", "-z"]).map_err(cannot)?;
    let index = text(index);
    for path in index
        .split('\0')
        .filter(|p| is_test_target(p) && declared.iter().any(|d| under(p, d)))
    {
        let source = git(&["cat-file", "blob", &format!(":{path}")]).map_err(cannot)?;
        let source = text(source);
        if !source.contains("makiba") {
            continue;
        }
        if let Some((n, code)) = direct_starts(&source).into_iter().next() {
            return Err(Refusal::new(
                LINE,
                format!("{path}:{n}: {code}"),
                format!(
                    "the declared test {path} starts makibad directly (line {n}): start it through tests/common/makibad.rs (daemon, up, run, run_with, run_until), the rule of tests/knowledge_isolation.rs; {FINAL}"
                ),
            ));
        }
    }

    // 5. The commit changes nothing the acceptance checker's `--test-commit` mode refuses, judged
    // by the push's own runner on a throwaway commit of what is about to be made (Issue 2318).
    let sha = throwaway_commit(&parsed).map_err(cannot)?;
    let refused =
        crate::daemon::gate::test_commit_refusals(Path::new("."), &sha).map_err(|e| cannot(e.0))?;
    if !refused.is_empty() {
        let paths = refused.join(", ");
        return Err(Refusal::new(
            LINE,
            paths.clone(),
            format!(
                "the test commit changes {paths}, which it neither declares ({KEY}, {}, or {BUILD_KEY} for a build manifest it adds or modifies beside an {KEY}) nor may change as a test helper (a file under tests/common/ or tests/fixtures/ that is not a test target), or declares as {BUILD_KEY} what is no such manifest, so the push, CI and the merge gate would refuse it (Issue 1490): leave each such path out of this commit (git reset -q -- <path> puts a deleted or changed file back in the index as HEAD holds it) or declare it, then commit again; {FINAL}",
                crate::daemon::gate::KEPT_TRAILER
            ),
        ));
    }

    // Issue 2635: said, never refused.
    let mut protected = declared;
    protected.extend(
        values_of(&parsed, crate::daemon::gate::KEPT_TRAILER)
            .iter()
            .map(|v| normalized(v)),
    );
    if let Some(note) = ignored_note(&index, &protected) {
        eprintln!("{note}");
    }
    Ok(())
}

/// Issue 2635: what the worker is told when a Rust file under one of `protected` (the paths the
/// commit declares or keeps), as the index holds it, has an ignored test; `None` when none has.
/// The acceptance check fails at a head whose declared or kept Cargo target ignores a test, and by
/// then the file may not change. Some tests are ignored on purpose, so this is a note and the
/// commit goes on; a file that cannot be read is named in it, never a refusal.
fn ignored_note(index: &str, protected: &[String]) -> Option<String> {
    let mut tests = Vec::new();
    let mut unread = Vec::new();
    for path in index
        .split('\0')
        .filter(|p| p.ends_with(".rs") && protected.iter().any(|d| under(p, d)))
    {
        let source = git(&["cat-file", "blob", &format!(":{path}")]).ok();
        match source.and_then(|s| ignored_tests(&text(s))) {
            Some(found) => tests.extend(found.into_iter().map(|(line, name)| match name {
                Some(name) => format!("{path}:{line} ({name})"),
                None => format!("{path}:{line}"),
            })),
            None => unread.push(path),
        }
    }
    let mut said = Vec::new();
    if !tests.is_empty() {
        said.push(format!(
            "this test commit declares or keeps a file that holds an ignored test: {}. Where Cargo builds such a test into a declared or kept target and reports it ignored, the acceptance check fails at the head, and the file cannot change once this commit is pushed. The pull request then needs the person's signed approval, which is possible only when another test of that target passes and none fails: a target whose every test is ignored cannot be approved (docs/acceptance-check.md in makiba). To avoid that, before you report the commit: git reset --soft HEAD~1, take the ignored test out into a test file this commit neither holds nor declares (it is committed later, with the change), and commit again. When the test belongs here, change nothing and say so in your report",
            tests.join(", ")
        ));
    }
    if !unread.is_empty() {
        said.push(format!(
            "whether {} holds an ignored test could not be read",
            unread.join(", ")
        ));
    }
    (!said.is_empty()).then(|| {
        format!(
            "makiba: note of hook commit-msg (nothing is refused): {}",
            said.join("; ")
        )
    })
}

/// Every `#[ignore]` of the Rust source `source`, also one a `cfg_attr` gives, with its 1-based
/// line and the name of the function it stands on when one follows. Read as tokens, so a comment
/// or a string holding the words is none, and one inside a macro call is found. `None` when the
/// source does not lex. Known limit: an attribute a macro makes itself is not seen.
fn ignored_tests(source: &str) -> Option<Vec<(usize, Option<String>)>> {
    use proc_macro2::{Delimiter, TokenStream, TokenTree};

    /// Whether the attribute with these tokens inside its brackets ignores a test.
    fn ignores(attribute: &[TokenTree]) -> bool {
        match attribute {
            [TokenTree::Ident(i), ..] if i == "ignore" => true,
            [TokenTree::Ident(i), TokenTree::Group(g)] if i == "cfg_attr" => {
                let inner: Vec<TokenTree> = g.stream().into_iter().collect();
                // The condition, then the attributes it gives.
                inner
                    .split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ','))
                    .skip(1)
                    .any(ignores)
            }
            _ => false,
        }
    }

    fn walk(stream: TokenStream, out: &mut Vec<(usize, Option<String>)>) {
        let tokens: Vec<TokenTree> = stream.into_iter().collect();
        for (i, token) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = token else {
                continue;
            };
            let attribute = group.delimiter() == Delimiter::Bracket
                && i > 0
                && matches!(&tokens[i - 1], TokenTree::Punct(p) if p.as_char() == '#');
            if !attribute {
                walk(group.stream(), out);
                continue;
            }
            let inner: Vec<TokenTree> = group.stream().into_iter().collect();
            if ignores(&inner) {
                // The item's own `fn`, before its body or the end of another item.
                let mut rest = tokens[i + 1..].iter().take_while(|t| {
                    !matches!(t, TokenTree::Group(g) if g.delimiter() == Delimiter::Brace)
                        && !matches!(t, TokenTree::Punct(p) if p.as_char() == ';')
                });
                let name = rest
                    .find(|t| matches!(t, TokenTree::Ident(i) if i == "fn"))
                    .and_then(|_| rest.next())
                    .and_then(|t| match t {
                        TokenTree::Ident(name) => Some(name.to_string()),
                        _ => None,
                    });
                out.push((group.span_open().start().line, name));
            }
        }
    }

    let mut out = Vec::new();
    walk(source.parse().ok()?, &mut out);
    Some(out)
}

/// A commit object of the commit about to be made, referenced by no ref: the index's tree, HEAD as
/// its parent, and a message whose trailers are `parsed` (git's own `--parse` lines, so the
/// checker reads the declarations the commit will hold), given on standard input. Its id.
fn throwaway_commit(parsed: &str) -> Result<String, String> {
    let tree = text(git(&["write-tree"])?).trim().to_string();
    let head = text(git(&["rev-parse", "--verify", "HEAD^{commit}"])?)
        .trim()
        .to_string();
    use std::io::Write;
    use std::process::{Command, Stdio};
    // The message goes on standard input, which `git commit-tree` reads with no -m or -F.
    let mut child = Command::new("git")
        .args(["commit-tree", &tree, "-p", &head, "--no-gpg-sign"])
        .env("GIT_AUTHOR_NAME", "makiba")
        .env("GIT_AUTHOR_EMAIL", "makiba@example.com")
        .env("GIT_COMMITTER_NAME", "makiba")
        .env("GIT_COMMITTER_EMAIL", "makiba@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let message = format!("throwaway test commit\n\n{parsed}");
    let wrote = child
        .stdin
        .take()
        .ok_or("git commit-tree has no standard input")?
        .write_all(message.as_bytes());
    let out = child
        .wait_with_output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    wrote.map_err(|e| format!("cannot write the message to git commit-tree: {e}"))?;
    Ok(text(out.stdout).trim().to_string())
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether the design marker `marker` is there; an error reading it (a folder that cannot be
/// searched, an I/O error) is an error, never "absent", so the check refuses rather than lets a
/// test commit through.
fn marker_present(marker: &Path) -> Result<bool, String> {
    marker
        .try_exists()
        .map_err(|e| format!("the marker {}: {e}", marker.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_that_cannot_be_read_is_an_error_not_absent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let wait = dir.path().join("design-wait");
        std::fs::create_dir(&wait).unwrap();
        assert_eq!(marker_present(&wait.join("t")), Ok(false));
        std::fs::write(wait.join("t"), "why").unwrap();
        assert_eq!(marker_present(&wait.join("t")), Ok(true));
        // A folder that cannot be searched: whether the marker is there cannot be known.
        std::fs::set_permissions(&wait, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = marker_present(&wait.join("t"));
        let searchable = std::fs::read_dir(&wait).is_ok();
        std::fs::set_permissions(&wait, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root searches any folder; for anyone else the read is refused.
        if !searchable {
            assert!(unreadable.is_err(), "{unreadable:?}");
        }
    }

    #[test]
    fn targets_keys_and_paths_are_read_as_the_gate_reads_them() {
        assert!(is_test_target("tests/a.rs"));
        assert!(is_test_target("tests/a/main.rs"));
        assert!(is_test_target("tests/common/main.rs"));
        assert!(!is_test_target("tests/a/b.rs"));
        assert!(!is_test_target("tests/test_a.py"));
        assert!(!is_test_target("src/a.rs"));
        assert_eq!(key_value("Acceptance-Test: tests/a.rs"), Some("tests/a.rs"));
        assert_eq!(
            key_value("  acceptance-test :\ttests/a.rs"),
            Some("tests/a.rs")
        );
        assert_eq!(key_value("Acceptance-Tests: x"), None);
        assert_eq!(key_value("No Acceptance-Test: x"), None);
        assert_eq!(normalized("./tests//a.rs"), "tests/a.rs");
        assert_eq!(normalized("./"), ".");
        assert!(under("tests/a/main.rs", "tests/a"));
        assert!(!under("tests/ab.rs", "tests/a"));
    }
}
