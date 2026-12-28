//! The worker's Bash writes of a tracked file (Issue 2006, step S-27), checked by
//! `makiba hook worker-boundary` when the tool is Bash.
//!
//! A worker changes a file git tracks only with the Edit or Write tool, which load the
//! repository's path rules; and it never makes its keep folder (`.makiba-keep/`) where makibad
//! did not, since git would not ignore that folder. This module refuses the Bash forms it can
//! name, in strict accepted forms (the curated lesson text-hook-exceptions-do-not-converge): a
//! write position whose path it cannot read is refused, not guessed.
//!
//! Refused (each reason names the Edit or Write tool):
//! - an output redirection whose target names a tracked file (or a folder holding one), or
//!   cannot be read;
//! - `tee`, `sed` and `perl` in place, `cp`, `mv`: such a path among their file words;
//! - `patch`, and `git apply` outside `git apply [-R] <patch in the keep folder>` and its
//!   read-only forms; a git command naming an alias or the `GIT_CONFIG` variables;
//! - git's plumbing that writes from given content (`PLUMBING`, `update-index --cacheinfo` or
//!   `--index-info`, `hash-object -w`), wherever it stands;
//! - inline code of python, node, perl and ruby that names a tracked file;
//! - shell bodies (`bash -c`, `eval`, heredocs fed to a shell) read again as command lines; a
//!   shell or interpreter reading its code from standard input (not node's test runner in its
//!   exact form, `node --test` with its listed options and the files or patterns it reads, on
//!   the worker's own line that runs only `cd` and node, with neither NODE_V8_COVERAGE nor
//!   NODE_OPTIONS set or settable);
//!   `xargs` feeding a writer;
//! - a node call whose environment, inherited or spelled anywhere in the command, sets a `NODE_`
//!   variable outside `NODE_ENV_HARMLESS` (Issue 2485);
//! - where the keep folder is missing: `mkdir` of it, and the write forms above aimed at it.
//!
//! Out of reach (not refused): programs not listed (`awk -i inplace`, `dd`, `truncate`,
//! `install`, `ln`, `rsync`, `rm`), formatters and git's own subcommands, code run from a file,
//! inline code that builds a path, a git alias in a config file, and a link made earlier in the
//! same command line; node's environment set where the hook cannot read it (a sourced file, a
//! function, a name built entirely by an expansion or an ANSI-C escape, a program that runs node
//! itself: npm, npx, a script whose first line names node), and the environment doors of other
//! programs (python's `PYTHONPATH`, perl's `PERL5OPT`, ruby's `RUBYOPT`, bash's `BASH_ENV`, git's
//! `GIT_EXTERNAL_DIFF` and the like, `LD_PRELOAD`). What these write is held below the shell by
//! `tracked_files.rs`, which restores a tracked file a Bash call changed and removes a new file no
//! file tool wrote (Issue 2364), inside the sandbox's write list.

use super::Refusal;
use super::words::{self, Word};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

/// The keep folder at the worktree's root, which only makibad makes.
pub const KEEP: &str = ".makiba-keep";

/// The step every refusal here names.
const LINE: crate::lines::Id = crate::lines::S_27;

/// How deep shell bodies are read again.
const DEPTH: usize = 3;

/// How many folders a line's relative paths may be read in before its folder counts as
/// unreadable (each relative `cd` may double them).
const MAX_CWDS: usize = 16;

/// How long the hook waits for git's list of tracked files.
const GIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];
/// Programs whose later words may be a command line they run (rule 9).
const RUNNERS: &[&str] = &[
    "bash", "sh", "zsh", "dash", "ksh", "eval", "su", "runuser", "script", "watch", "flock",
];
/// Programs that, fed by `xargs`, may write a file named on standard input (rule 10).
const WRITERS: &[&str] = &[
    "sed", "perl", "tee", "cp", "mv", "patch", "git", "node", "nodejs", "ruby", "bash", "sh",
    "zsh", "dash", "ksh", "eval", "mkdir",
];

/// git's subcommands that write objects, refs or the index from content the command gives, refused
/// whole (`update-index` and `hash-object` only in their writing forms, in `Ctx::git`).
const PLUMBING: &[&str] = &[
    "commit-tree",
    "update-ref",
    "replace",
    "mktree",
    "read-tree",
    "fast-import",
];

/// The refusal of a write under the missing keep folder (`shown` is what was matched).
pub fn keep_refusal(shown: &str) -> Refusal {
    Refusal::new(
        LINE,
        shown.to_string(),
        format!(
            "the keep folder {KEEP}/ is missing and only makibad makes it (git would not ignore yours); keep it under $TMPDIR instead and say in your report that a relaunch loses it"
        ),
    )
}

fn tracked_refusal(shown: &str, rel: &str) -> Refusal {
    Refusal::new(
        LINE,
        shown.to_string(),
        format!(
            "it writes {rel}, which git tracks; change a tracked file only with the Edit or Write tool (they load the repository's path rules), never through Bash (to copy one out: cat <file> > $TMPDIR/<name>)"
        ),
    )
    .at(rel.to_string())
}

fn unreadable(shown: &str, what: &str) -> Refusal {
    Refusal::new(
        LINE,
        shown.to_string(),
        format!(
            "cannot read where {what} writes; change a tracked file only with the Edit or Write tool, and in Bash write only to literal paths or under $TMPDIR"
        ),
    )
}

fn code_refusal(shown: &str, rel: &str) -> Refusal {
    Refusal::new(
        LINE,
        shown.to_string(),
        format!(
            "the inline code names {rel}, which git tracks; read it with the Read tool or cat, and change it only with the Edit or Write tool"
        ),
    )
    .at(rel.to_string())
}

/// Issue 2006: whether the Bash command of `payload` may run.
pub fn check(payload: &Value) -> Result<(), Refusal> {
    let root = std::env::var("CLAUDE_PROJECT_DIR").unwrap_or_default();
    if root.is_empty() {
        return Err(Refusal::new(
            crate::lines::L_K4,
            "CLAUDE_PROJECT_DIR unset",
            "CLAUDE_PROJECT_DIR is not set, so the agent's folder is not known",
        ));
    }
    let root = super::worker_boundary::resolve(Path::new(&root));
    let cwd = super::worker_boundary::payload_cwd("Bash", payload, &root.display().to_string())?;
    let var = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| Path::new(v).is_absolute())
    };
    let mut tmps = Vec::new();
    for t in ["TMPDIR", "CLAUDE_CODE_TMPDIR"]
        .iter()
        .filter_map(|n| var(n))
    {
        // The shared folder is left aside: a link there is held by `tracked_files.rs`.
        tmps.extend(super::command_tmp(Path::new(&t)).own);
    }
    let command = super::command(payload);
    let ctx = Ctx {
        node_env: node_env_unlisted(&command, inherited_names()),
        keep_missing: std::fs::symlink_metadata(root.join(KEEP)).is_err(),
        root,
        cwd: PathBuf::from(cwd),
        home: var("HOME").map(PathBuf::from),
        tmps,
        cdpath: std::env::var("CDPATH").is_ok_and(|v| !v.is_empty()),
        tracked: OnceLock::new(),
    };
    // A document run has no repository and nothing tracked (`MAKIBA_TRACKED=off`, set by
    // makibad in its settings); the keep folder's rule still holds.
    if std::env::var("MAKIBA_TRACKED").is_ok_and(|v| v == "off") {
        let _ = ctx.tracked.set(Ok(Tracked {
            files: HashSet::new(),
            dirs: HashSet::new(),
        }));
    }
    let start = Some(vec![ctx.cwd.clone()]);
    ctx.line(&command, 0, start.as_ref()).map_err(|mut r| {
        // Issue 2877: the refused command may be a script's edit of a kept note.
        if r.line == LINE && !ctx.keep_missing {
            r.reason.push_str(&format!(
                "; a note under {KEEP}/ is written with the Edit or Write tool"
            ));
        }
        r
    })
}

/// The names of the hook's own environment, which the Bash call inherits.
fn inherited_names() -> Vec<String> {
    std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect()
}

/// What the check knows of the worker's folder and environment.
struct Ctx {
    /// Issue 2485: node's environment, inherited or spelled in the command, sets a `NODE_`
    /// variable outside `NODE_ENV_HARMLESS`.
    node_env: bool,
    root: PathBuf,
    cwd: PathBuf,
    home: Option<PathBuf>,
    tmps: Vec<PathBuf>,
    cdpath: bool,
    keep_missing: bool,
    tracked: OnceLock<Result<Tracked, String>>,
}

/// Git's tracked files of the worktree, relative to it, and every folder above one.
struct Tracked {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

/// A path word as read: the paths it may be, or unreadable.
enum Reading {
    Paths(Vec<PathBuf>),
    Unreadable,
}

/// How a word in a write position is judged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pos {
    /// Refused when it names tracked or cannot be read.
    File,
    /// Refused only when it names tracked (a script or code value, read in case it is a file).
    TrackedOnly,
}

impl Ctx {
    /// The check of one command line, `depth` levels inside shell bodies, whose relative paths
    /// start in the folders `start` (the enclosing line's, for a shell body), or cannot be read
    /// when `None`.
    fn line(&self, text: &str, depth: usize, start: Option<&Vec<PathBuf>>) -> Result<(), Refusal> {
        if depth > DEPTH {
            return Err(unreadable(text, "a shell body nested this deep"));
        }
        let (Ok(simple), Ok(mut cmds), Ok(written), Ok((redirs, bodies))) = (
            words::simple_commands(text),
            words::commands_both_ways(text),
            words::commands_as_written(text),
            words::redirections(text),
        ) else {
            return self.lost(text);
        };
        cmds.extend(written);
        let cwds = start.and_then(|s| self.cwds(text, &simple, &cmds, s));
        let line = Line {
            text,
            cwds,
            simple: &simple,
            redirs: &redirs,
            bodies: &bodies,
        };
        // 1. Output redirections.
        for r in &redirs {
            if output(r) {
                self.judge(&line, &r.target, Pos::File, text)?;
            }
        }
        // 2 to 8 on each command as it runs.
        for c in &cmds {
            self.command(&line, c, depth)?;
        }
        // 9 and 10 on the words as written (before wrappers are removed) and as resolved.
        let resolved: Vec<Vec<Word>> = cmds.iter().map(|c| c.words.clone()).collect();
        for ws in simple.iter().chain(resolved.iter()) {
            self.runners(ws, depth, text, line.cwds.as_ref())?;
            self.xargs(ws, text)?;
        }
        // Heredocs and here-strings fed to a shell or an interpreter.
        for b in &bodies {
            self.fed(&line, &b.owner, &b.body, depth)?;
        }
        for r in redirs.iter().filter(|r| r.op == "<<<") {
            self.fed(&line, &r.owner, &r.target.value, depth)?;
        }
        Ok(())
    }

    /// A line the word reader cannot cut: refused when it may write.
    fn lost(&self, text: &str) -> Result<(), Refusal> {
        let names = [
            "tee", "sed", "perl", "cp", "mv", "patch", "apply", "python", "node", "ruby", "mkdir",
            "bash", "sh", "eval", "xargs",
        ];
        if text.contains('>') || names.iter().any(|n| text.contains(n)) {
            return Err(unreadable(text, "this command (its words cannot be read)"));
        }
        Ok(())
    }

    /// The folders a relative path of the line may be read in, starting from `start`, or `None`
    /// when one cannot be read (Cwd candidates).
    fn cwds(
        &self,
        text: &str,
        simple: &[Vec<Word>],
        cmds: &[words::Command],
        start: &[PathBuf],
    ) -> Option<Vec<PathBuf>> {
        // A program that runs a command in another folder.
        for ws in simple.iter().chain(cmds.iter().map(|c| &c.words)) {
            for (i, w) in ws.iter().enumerate() {
                let later = &ws[i + 1..];
                let wrapper = ["env", "sudo", "doas"]
                    .iter()
                    .any(|n| words::names(&w.value, n));
                if wrapper
                    && later.iter().any(|x| {
                        let v = x.value.as_str();
                        v.starts_with("--ch")
                            || (v.starts_with('-')
                                && !v.starts_with("--")
                                && v[1..].contains(['C', 'D']))
                    })
                {
                    return None;
                }
                if words::names(&w.value, "find")
                    && later
                        .iter()
                        .any(|x| x.value == "-execdir" || x.value == "-okdir")
                {
                    return None;
                }
            }
        }
        let cdpath = self.cdpath || text.contains("CDPATH");
        let mut out = start.to_vec();
        for c in cmds {
            let p = c.program();
            if words::names(p, "popd") {
                return None;
            }
            if !(words::names(p, "cd") || words::names(p, "pushd")) {
                continue;
            }
            let arg = c.words[1..]
                .iter()
                .find(|w| !w.value.starts_with('-') || w.value == "-");
            let Some(arg) = arg else {
                if words::names(p, "pushd") {
                    return None;
                }
                out.extend(self.home.clone());
                continue;
            };
            if arg.value == "-" {
                return None;
            }
            let v = arg.value.as_str();
            if cdpath && !(v.starts_with('/') || v.starts_with("./") || v.starts_with("../")) {
                return None;
            }
            let joined: Vec<PathBuf> = match self.read_word(arg, text, Some(&out)) {
                Reading::Paths(p) => p,
                Reading::Unreadable => return None,
            };
            out.extend(joined);
            // Each relative cd may double the candidates: they are kept unique as they grow,
            // and past a cap the line's folder counts as unreadable.
            out.sort();
            out.dedup();
            if out.len() > MAX_CWDS {
                return None;
            }
        }
        out.sort();
        out.dedup();
        Some(out)
    }

    /// The paths `w` may name, read in `cwds` when relative (Path words).
    fn read_word(&self, w: &Word, text: &str, cwds: Option<&Vec<PathBuf>>) -> Reading {
        let raw = w.raw.as_str();
        let value = w.value.as_str();
        let literal = |s: &str| !s.contains(['$', '`', '*', '?', '[', '{']);
        // `$NAME`, `${NAME}`, `"$NAME`, `"${NAME}` at the word's start, with every NAME of the
        // text right after `$` or `${`.
        let named = |name: &str| -> Option<String> {
            let spelled = [
                format!("${name}"),
                format!("${{{name}}}"),
                format!("\"${name}"),
                format!("\"${{{name}}}"),
            ];
            if !spelled.iter().any(|s| raw.starts_with(s.as_str())) || !bound_only(text, name) {
                return None;
            }
            let rest = value
                .strip_prefix(&format!("${{{name}}}"))
                .or_else(|| value.strip_prefix(&format!("${name}")))?;
            (rest.is_empty() || rest.starts_with('/'))
                .then(|| rest.trim_start_matches('/').to_string())
        };
        if let Some(rest) = named("TMPDIR") {
            if !literal(&rest) || self.tmps.is_empty() {
                return Reading::Unreadable;
            }
            return Reading::Paths(self.tmps.iter().map(|t| t.join(&rest)).collect());
        }
        // A tilde is read as HOME only when the text binds no HOME of its own.
        let home_rest = if raw == "~" || raw.starts_with("~/") {
            if !bound_only(text, "HOME") {
                return Reading::Unreadable;
            }
            Some(
                value
                    .trim_start_matches('~')
                    .trim_start_matches('/')
                    .to_string(),
            )
        } else {
            named("HOME")
        };
        if let Some(rest) = home_rest {
            return match (&self.home, literal(&rest)) {
                (Some(h), true) => Reading::Paths(vec![h.join(rest)]),
                _ => Reading::Unreadable,
            };
        }
        if !literal(value) || value.starts_with('~') {
            return Reading::Unreadable;
        }
        let p = Path::new(value);
        if p.is_absolute() {
            return Reading::Paths(vec![p.to_path_buf()]);
        }
        match cwds {
            Some(c) => Reading::Paths(c.iter().map(|d| d.join(p)).collect()),
            None => Reading::Unreadable,
        }
    }

    /// Refuses `w` in position `pos`: a tracked path, an unreadable one (for `Pos::File`), or
    /// one under the missing keep folder.
    fn judge(&self, line: &Line, w: &Word, pos: Pos, shown: &str) -> Result<(), Refusal> {
        match self.read_word(w, line.text, line.cwds.as_ref()) {
            Reading::Unreadable => match pos {
                Pos::File => Err(unreadable(shown, &format!("`{}`", w.raw)).at(w.raw.clone())),
                Pos::TrackedOnly => Ok(()),
            },
            Reading::Paths(paths) => {
                for p in &paths {
                    if self.under_keep(p) {
                        return Err(keep_refusal(shown));
                    }
                    if let Some(rel) = self.names_tracked(p, false)? {
                        return Err(tracked_refusal(shown, &rel));
                    }
                }
                Ok(())
            }
        }
    }

    fn under_keep(&self, p: &Path) -> bool {
        if !self.keep_missing {
            return false;
        }
        let keep = self.root.join(KEEP);
        fold(p).starts_with(&keep) || super::worker_boundary::resolve(p).starts_with(&keep)
    }

    /// The tracked path (or folder holding one, unless `files_only`) that `p` names, relative to
    /// the worktree; git's list is read once, and only for a path inside the worktree.
    fn names_tracked(&self, p: &Path, files_only: bool) -> Result<Option<String>, Refusal> {
        let mut rels = Vec::new();
        for q in [fold(p), super::worker_boundary::resolve(p)] {
            if let Ok(rel) = q.strip_prefix(&self.root) {
                rels.push(rel.to_string_lossy().into_owned());
            }
        }
        if rels.is_empty() {
            return Ok(None);
        }
        let t = self.tracked()?;
        for rel in rels {
            let hit = t.files.contains(&rel) || (!files_only && t.dirs.contains(&rel));
            if hit {
                return Ok(Some(if rel.is_empty() { ".".into() } else { rel }));
            }
        }
        Ok(None)
    }

    fn tracked(&self) -> Result<&Tracked, Refusal> {
        self.tracked
            .get_or_init(|| list_tracked(&self.root))
            .as_ref()
            .map_err(|e| {
                Refusal::new(
                    LINE,
                    "git ls-files",
                    format!("cannot read git's tracked files ({e}); change files with the Edit or Write tool"),
                )
            })
    }

    /// Rules 2 to 8 on one command.
    fn command(&self, line: &Line, c: &words::Command, depth: usize) -> Result<(), Refusal> {
        let Some(first) = c.words.first() else {
            return Ok(());
        };
        let shown = c.shown();
        let rest = &c.words[1..];
        let p = first.value.as_str();
        let is = |n: &str| words::names(p, n);
        // 5b. A program that cannot be read may be any writer.
        if p.contains(['$', '`']) {
            for w in rest {
                self.judge(line, w, Pos::File, &shown)?;
            }
            return Ok(());
        }
        if is("tee") {
            let mut ended = false;
            for w in rest {
                if !ended && w.value == "--" {
                    ended = true;
                    continue;
                }
                if ended || !w.value.starts_with('-') {
                    self.judge(line, w, Pos::File, &shown)?;
                }
            }
        } else if is("sed") {
            if let Some(pos) = sed_positions(rest) {
                for (w, pos) in pos {
                    self.judge(line, w, pos, &shown)?;
                }
            }
        } else if is("cp") || is("mv") {
            self.copy(line, rest, &shown)?;
        } else if is("patch") {
            return Err(Refusal::new(
                LINE,
                shown,
                "patch writes the files its input names, which this hook cannot read; change files with the Edit or Write tool, or take a kept patch out with git apply -R",
            )
            .at("patch"));
        } else if is("git") {
            self.git(line, c, &shown)?;
        } else if is("mkdir") && self.keep_missing {
            for w in rest.iter().filter(|w| !w.value.starts_with('-')) {
                if let Reading::Paths(ps) = self.read_word(w, line.text, line.cwds.as_ref())
                    && ps.iter().any(|p| self.under_keep(p))
                {
                    return Err(keep_refusal(&shown));
                }
            }
        }
        if is("perl") {
            let (inplace, positions, code) = perl_words(rest);
            if inplace {
                for (w, pos) in positions {
                    self.judge(line, w, pos, &shown)?;
                }
            }
            for text in code {
                self.code(line, &text, &shown)?;
            }
        }
        // Inline interpreter code in any option cluster is refused whole when any of the
        // command's words holds a tracked file's path or base name, whatever the options and
        // the folder.
        if inline_marked(p, rest) {
            let words: Vec<&str> = rest.iter().map(|w| w.value.as_str()).collect();
            if let Some(rel) = self.holds_tracked_name(&words.join(" "))? {
                return Err(code_refusal(&shown, &rel));
            }
        }
        if let Some(lang) = interpreter(p) {
            // Issue 2485: every node call, in any form, is read with its environment.
            if lang == Lang::Node && self.node_env {
                return Err(Refusal::new(
                    LINE,
                    shown,
                    "node's environment sets a NODE_ variable other than NODE_DISABLE_COMPILE_CACHE, NODE_NO_WARNINGS and NODE_ENV, through which node may load code or write files this hook cannot read; run node without it, and change a tracked file only with the Edit or Write tool",
                ));
            }
            let (code, source) = inline_code(lang, rest);
            // An interpreter that changes folder before its inline code (ruby's -C, any
            // --chdir) is refused whole: its relative paths cannot be read. perl's -C is its
            // character-set switch, not a folder.
            let chdir = rest.iter().any(|w| {
                let v = w.value.as_str();
                v == "--chdir"
                    || v.starts_with("--chdir=")
                    || (lang != Lang::Perl && v.starts_with("-C"))
            });
            if chdir && !code.is_empty() {
                return Err(unreadable(&shown, "inline code run in another folder"));
            }
            // perl's code was read above.
            if lang != Lang::Perl {
                for text in &code {
                    self.code(line, text, &shown)?;
                }
            }
            let named = match source {
                Source::Named => true,
                Source::Script(w) => self.existing_file(line, w),
                Source::Stdin => false,
            };
            // Issue 2474: node's test runner in its exact form, run on the worker's own line
            // (not in a shell body, whose outer line may set its environment), with node's
            // environment read as clear of what makes it write or load more.
            let test_run = lang == Lang::Node
                && depth == 0
                && node_test_run(rest)
                && node_env_clear(
                    line.text,
                    line.simple,
                    std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()),
                );
            if !named && !test_run && !self.owns_input(line, p) && !asks_version(p, rest) {
                return Err(unreadable(&shown, "code read from standard input"));
            }
        }
        if SHELLS.iter().any(|s| is(s)) {
            self.shell_stdin(line, p, rest, &shown, depth)?;
        }
        Ok(())
    }

    /// Rule 5: every candidate of `cp` or `mv`.
    fn copy(&self, line: &Line, rest: &[Word], shown: &str) -> Result<(), Refusal> {
        let mut ended = false;
        for w in rest {
            let v = w.value.as_str();
            if !ended && v == "--" {
                ended = true;
                continue;
            }
            // A part of a quoted word keeps its quoting: a `$` or `~` in it is not read.
            let part = |s: &str| {
                let mut p = text_word(s);
                if w.quoted() {
                    p.raw = format!("'{s}'");
                }
                p
            };
            if !ended && v.starts_with("--") {
                if let Some((_, after)) = v.split_once('=') {
                    self.judge(line, &part(after), Pos::File, shown)?;
                }
                continue;
            }
            if !ended && v.starts_with('-') && v.len() > 1 {
                let chars: Vec<char> = v.chars().collect();
                for k in 2..chars.len() {
                    let suffix: String = chars[k..].iter().collect();
                    self.judge(line, &part(&suffix), Pos::File, shown)?;
                }
                continue;
            }
            self.judge(line, w, Pos::File, shown)?;
        }
        Ok(())
    }

    /// Rule 7: git apply's accepted forms, and aliases.
    fn git(&self, line: &Line, c: &words::Command, shown: &str) -> Result<(), Refusal> {
        if c.words.iter().any(|w| w.value.contains("alias.")) || line.text.contains("GIT_CONFIG") {
            return Err(unreadable(
                shown,
                "this git command (an alias may run any command)",
            ));
        }
        let mut i = 1;
        let mut globals = Vec::new();
        while let Some(w) = c.words.get(i) {
            if !w.value.starts_with('-') {
                break;
            }
            globals.push(w.value.clone());
            i += if super::shell::git_takes_value(&w.value) {
                2
            } else {
                1
            };
        }
        // Issue 2006, layer 2: plumbing that writes the index, objects or refs from content the
        // command gives, which no check after the call can tell from git's own work.
        let sub = c.words.get(i).map(|w| w.value.as_str()).unwrap_or_default();
        let later = || c.words[i + 1..].iter().map(|w| w.value.as_str());
        let plumbing = PLUMBING.contains(&sub)
            || (sub == "update-index"
                && later().any(|v| v == "--cacheinfo" || v == "--index-info"))
            || (sub == "hash-object" && later().any(|v| v == "-w"));
        if plumbing {
            return Err(Refusal::new(
                LINE,
                shown.to_string(),
                format!(
                    "git {sub} writes git's index, objects or refs from content the command gives; change a tracked file only with the Edit or Write tool, and commit with git add and git commit"
                ),
            )
            .at(sub.to_string()));
        }
        if sub != "apply" {
            return Ok(());
        }
        let args = &c.words[i + 1..];
        let (opts, operands): (Vec<&Word>, Vec<&Word>) = args
            .iter()
            .partition(|w| w.value.starts_with('-') && w.value != "-");
        let only = |set: &[&str]| opts.iter().all(|o| set.contains(&o.value.as_str()));
        let read_only = ["--check", "--stat", "--numstat", "--summary"];
        if !opts.is_empty() && only(&read_only) {
            return Ok(());
        }
        let keep = self.root.join(KEEP);
        let kept = operands.len() == 1
            && matches!(
                self.read_word(operands[0], line.text, line.cwds.as_ref()),
                Reading::Paths(ps) if !ps.is_empty()
                    && ps.iter().all(|p| super::worker_boundary::resolve(p).starts_with(&keep))
            );
        let globals_ok = globals.iter().all(|g| g == "--no-pager" || g == "-P");
        if globals_ok && kept && only(&["-R", "--reverse", "-v", "--verbose"]) {
            return Ok(());
        }
        Err(Refusal::new(
            LINE,
            shown.to_string(),
            format!(
                "git apply writes tracked files; only git apply [-R] of a patch in {KEEP}/ and its read-only forms (--check, --stat, --numstat, --summary) pass; change files with the Edit or Write tool"
            ),
        )
        .at("apply"))
    }

    /// The tracked file whose path or base name `text` holds anywhere, as a substring.
    fn holds_tracked_name(&self, text: &str) -> Result<Option<String>, Refusal> {
        let t = self.tracked()?;
        Ok(t.files
            .iter()
            .find(|f| {
                text.contains(f.as_str())
                    || Path::new(f.as_str())
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| text.contains(n))
            })
            .cloned())
    }

    /// Rule 8: inline code that names a tracked file (or the missing keep folder).
    fn code(&self, line: &Line, code: &str, shown: &str) -> Result<(), Refusal> {
        let tokens: Vec<&str> = code
            .split(|c: char| !(c.is_ascii_alphanumeric() || "._/+@~-".contains(c)))
            .filter(|t| !t.is_empty() && t.chars().any(|c| c.is_ascii_alphanumeric()))
            .collect();
        if code.trim().is_empty() {
            return Ok(());
        }
        if self.keep_missing && code.contains(KEEP) {
            return Err(keep_refusal(shown));
        }
        // Code on a line that binds HOME, and that may expand a home path, cannot be read.
        if !bound_only(line.text, "HOME") && (code.contains('~') || code.contains("HOME")) {
            return Err(unreadable(shown, "inline code on a line that binds HOME"));
        }
        // A tracked path or base name anywhere in the code (spaces or any other character in
        // it, from any folder).
        if let Some(rel) = self.holds_tracked_name(code)? {
            return Err(code_refusal(shown, &rel));
        }
        for tok in &tokens {
            let w = text_word(tok);
            if let Reading::Paths(ps) = self.read_word(&w, line.text, line.cwds.as_ref()) {
                for p in &ps {
                    if let Some(rel) = self.names_tracked(p, true)? {
                        return Err(code_refusal(shown, &rel));
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether a heredoc or here-string of the line feeds the one command that may run the
    /// program `p`. A feed is not tied to one command of the line (one command may take several,
    /// of which only the last is read), so it counts only where exactly one command as written
    /// names `p` in any word.
    fn owns_input(&self, line: &Line, p: &str) -> bool {
        let fed = |owner: &[String]| owner.iter().any(|o| o == p);
        let feeds = line.bodies.iter().any(|b| fed(&b.owner))
            || line.redirs.iter().any(|r| r.op == "<<<" && fed(&r.owner));
        let base = words::base(p);
        let runs = line
            .simple
            .iter()
            .filter(|ws| {
                ws.iter()
                    .any(|w| w.value == p || words::names(&w.value, &base))
            })
            .count();
        feeds && runs == 1
    }

    /// Rule 9b for a shell: code from standard input.
    fn shell_stdin(
        &self,
        line: &Line,
        p: &str,
        rest: &[Word],
        shown: &str,
        _depth: usize,
    ) -> Result<(), Refusal> {
        let cluster = |w: &&Word| w.value.starts_with('-') && !w.value.starts_with("--");
        if rest
            .iter()
            .filter(cluster)
            .any(|w| w.value[1..].contains('c'))
        {
            return Ok(());
        }
        if asks_version(p, rest) || self.owns_input(line, p) {
            return Ok(());
        }
        let reads_stdin = rest
            .iter()
            .filter(cluster)
            .any(|w| w.value[1..].contains('s'));
        let script = rest.iter().find(|w| !w.value.starts_with('-'));
        let is_file = script.is_some_and(|w| self.existing_file(line, w));
        if reads_stdin || !is_file {
            return Err(unreadable(shown, "code read from standard input"));
        }
        Ok(())
    }

    fn existing_file(&self, line: &Line, w: &Word) -> bool {
        w.value != "-"
            && matches!(
                self.read_word(w, line.text, line.cwds.as_ref()),
                Reading::Paths(ps) if ps.iter().any(|p| p.is_file())
            )
    }

    /// A shell body on a line `outer` that binds HOME is refused whole: the body's tilde and
    /// `$HOME` would be read against the hook's own HOME.
    fn home_kept(&self, outer: &str) -> Result<(), Refusal> {
        // The same holds for the folders a `$TMPDIR` path is read in.
        for name in ["HOME", "TMPDIR", "CLAUDE_CODE_TMPDIR"] {
            if !bound_only(outer, name) {
                return Err(unreadable(
                    outer,
                    &format!("a shell body on a line that binds {name}"),
                ));
            }
        }
        Ok(())
    }

    /// Rule 9: after a runner, every later word is read again as a command line, starting in
    /// the folders of the line `text` that runs it.
    fn runners(
        &self,
        ws: &[Word],
        depth: usize,
        text: &str,
        cwds: Option<&Vec<PathBuf>>,
    ) -> Result<(), Refusal> {
        for (i, w) in ws.iter().enumerate() {
            if !RUNNERS.iter().any(|r| words::names(&w.value, r)) {
                continue;
            }
            let later = &ws[i + 1..];
            for x in later {
                if x.value.trim().is_empty() || x.value == w.value {
                    continue;
                }
                self.home_kept(text)?;
                self.line(&x.value, depth + 1, cwds)?;
            }
            if words::names(&w.value, "eval") && later.len() > 1 {
                let joined: Vec<&str> = later.iter().map(|x| x.value.as_str()).collect();
                self.line(&joined.join(" "), depth + 1, cwds)?;
            }
        }
        Ok(())
    }

    /// Rule 10: `xargs` or `parallel` feeding a writer.
    fn xargs(&self, ws: &[Word], text: &str) -> Result<(), Refusal> {
        for (i, w) in ws.iter().enumerate() {
            if !(words::names(&w.value, "xargs") || words::names(&w.value, "parallel")) {
                continue;
            }
            let feeds = ws[i + 1..].iter().any(|x| {
                WRITERS.iter().any(|n| words::names(&x.value, n)) || interpreter(&x.value).is_some()
            });
            if feeds {
                return Err(unreadable(text, "a command fed by xargs").at(w.value.clone()));
            }
        }
        Ok(())
    }

    /// A heredoc body or here-string fed to `owner`'s command: a shell's is read as a line,
    /// an interpreter's as code.
    fn fed(&self, line: &Line, owner: &[String], body: &str, depth: usize) -> Result<(), Refusal> {
        let shell = owner.is_empty()
            || owner
                .iter()
                .any(|o| SHELLS.iter().chain(&["eval"]).any(|s| words::names(o, s)));
        let lang = owner.is_empty() || owner.iter().any(|o| interpreter(o).is_some());
        if shell {
            self.home_kept(line.text)?;
            self.line(body, depth + 1, line.cwds.as_ref())?;
        }
        if lang {
            self.code(line, body, line.text)?;
        }
        Ok(())
    }
}

/// What a line's rules share.
struct Line<'a> {
    text: &'a str,
    cwds: Option<Vec<PathBuf>>,
    simple: &'a [Vec<Word>],
    redirs: &'a [words::Redirect],
    bodies: &'a [words::Heredoc],
}

/// True when every `name` in `text` stands right after `$` or `${` (no assignment or binding).
fn bound_only(text: &str, name: &str) -> bool {
    text.match_indices(name).all(|(at, _)| {
        let before = &text[..at];
        before.ends_with('$') || before.ends_with("${")
    })
}

/// A word written as `text`, unquoted (a part of another word, or a token of code).
fn text_word(text: &str) -> Word {
    words::text_word(text.to_string())
}

/// True for an output redirection (not a descriptor's copy or close).
fn output(r: &words::Redirect) -> bool {
    if !r.op.contains('>') {
        return false;
    }
    let dup = r.op.ends_with('&') && !r.op.starts_with('&');
    let t = r.target.value.as_str();
    !(dup && (t == "-" || (!t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))))
}

/// `p` with `.` and `..` folded, no link followed.
fn fold(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Git's tracked files of `root`, with a deadline.
fn list_tracked(root: &Path) -> Result<Tracked, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false", "ls-files", "-z"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no output of git")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).map(|_| buf)
    });
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if started.elapsed() < GIT_DEADLINE => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("git ls-files took too long".into());
            }
            Err(e) => return Err(format!("cannot wait for git: {e}")),
        }
    };
    let out = reader
        .join()
        .map_err(|_| "cannot read git's output".to_string())?
        .map_err(|e| format!("cannot read git's output: {e}"))?;
    if !status.success() {
        return Err("git ls-files failed".into());
    }
    let mut files = HashSet::new();
    let mut dirs = HashSet::new();
    for f in out.split(|b| *b == 0).filter(|f| !f.is_empty()) {
        let f = String::from_utf8_lossy(f).into_owned();
        dirs.insert(String::new());
        let mut at = 0;
        while let Some(i) = f[at..].find('/') {
            dirs.insert(f[..at + i].to_string());
            at += i + 1;
        }
        files.insert(f);
    }
    Ok(Tracked { files, dirs })
}

/// Rule 3: the words of a `sed` in place and their positions, or `None` when not in place
/// (GNU sed 4.9's option string `bsnrzuEe:f:l:i::V:`).
fn sed_positions(rest: &[Word]) -> Option<Vec<(&Word, Pos)>> {
    let mut inplace = false;
    let mut has_script_opt = false;
    let mut out = Vec::new();
    let mut operands = Vec::new();
    let mut i = 0;
    let mut ended = false;
    while i < rest.len() {
        let w = &rest[i];
        let v = w.value.as_str();
        i += 1;
        if ended || v == "-" || !v.starts_with('-') {
            operands.push(w);
            continue;
        }
        if v == "--" {
            ended = true;
            continue;
        }
        if let Some(long) = v.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, _)) => (n, true),
                None => (long, false),
            };
            let prefix = |full: &str| !name.is_empty() && full.starts_with(name);
            if prefix("in-place") && name.starts_with('i') {
                inplace = true;
            } else if prefix("expression") {
                has_script_opt = true;
                if !value && i < rest.len() {
                    out.push((&rest[i], Pos::TrackedOnly));
                    i += 1;
                }
            } else if prefix("file") || name == "f" {
                has_script_opt = true;
                if !value {
                    i += 1;
                }
            } else if prefix("line-length") && !value {
                i += 1;
            }
            continue;
        }
        let letters: Vec<char> = v[1..].chars().collect();
        for (k, ch) in letters.iter().enumerate() {
            let attached = k + 1 < letters.len();
            match ch {
                'i' => {
                    inplace = true;
                    break;
                }
                'e' => {
                    has_script_opt = true;
                    if !attached && i < rest.len() {
                        out.push((&rest[i], Pos::TrackedOnly));
                        i += 1;
                    }
                    break;
                }
                'f' | 'l' | 'V' => {
                    if *ch == 'f' {
                        has_script_opt = true;
                    }
                    if !attached {
                        i += 1;
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    if !inplace {
        return None;
    }
    for (n, w) in operands.into_iter().enumerate() {
        let pos = if n == 0 && !has_script_opt {
            Pos::TrackedOnly
        } else {
            Pos::File
        };
        out.push((w, pos));
    }
    Some(out)
}

/// Rule 4 and perl's part of rule 8: whether perl runs in place, its words' positions, and its
/// `-e`/`-E` code.
fn perl_words(rest: &[Word]) -> (bool, Vec<(&Word, Pos)>, Vec<String>) {
    let mut inplace = false;
    let mut code = Vec::new();
    let mut operands = Vec::new();
    let mut out = Vec::new();
    let mut i = 0;
    let mut ended = false;
    while i < rest.len() {
        let w = &rest[i];
        let v = w.value.as_str();
        i += 1;
        if ended || v == "-" || !v.starts_with('-') {
            operands.push(w);
            ended = true;
            continue;
        }
        if v == "--" {
            ended = true;
            continue;
        }
        if v.starts_with("--") {
            continue;
        }
        let letters: Vec<char> = v[1..].chars().collect();
        let mut k = 0;
        while k < letters.len() {
            let ch = letters[k];
            let tail: String = letters[k + 1..].iter().collect();
            match ch {
                'i' => {
                    inplace = true;
                    break;
                }
                'e' | 'E' | 'I' => {
                    let value = if tail.is_empty() && i < rest.len() {
                        i += 1;
                        Some(&rest[i - 1])
                    } else {
                        None
                    };
                    if ch != 'I' {
                        match value {
                            Some(w) => {
                                code.push(w.value.clone());
                                out.push((w, Pos::TrackedOnly));
                            }
                            None => code.push(tail),
                        }
                    }
                    break;
                }
                'F' | 'M' | 'm' | 'x' | 'd' | 'D' | 'C' | 'V' => break,
                '0' | 'l' => {
                    k += 1;
                    while k < letters.len() && (letters[k].is_ascii_hexdigit() || letters[k] == 'x')
                    {
                        k += 1;
                    }
                    continue;
                }
                _ => {}
            }
            k += 1;
        }
    }
    // Operands after the first non-option word are all operands (perl stops at it).
    let has_code = !code.is_empty();
    for (n, w) in operands.into_iter().enumerate() {
        if n == 0 && !has_code {
            continue;
        }
        out.push((w, Pos::File));
    }
    (inplace, out, code)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Python,
    Node,
    Perl,
    Ruby,
}

/// The interpreter a program word names (rule 8).
fn interpreter(p: &str) -> Option<Lang> {
    let b = words::base(p);
    let b = b.strip_suffix(".exe").unwrap_or(&b);
    if b.starts_with("python") && b[6..].chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Some(Lang::Python);
    }
    match b {
        "node" | "nodejs" => Some(Lang::Node),
        "perl" => Some(Lang::Perl),
        "ruby" => Some(Lang::Ruby),
        _ => None,
    }
}

/// What an interpreter runs besides inline code.
enum Source<'a> {
    /// Nothing named: code from standard input.
    Stdin,
    /// A module (`python -m`) or inline code.
    Named,
    /// A script file word, which must exist.
    Script(&'a Word),
}

/// The inline code of an interpreter's words, and what else it runs.
fn inline_code(lang: Lang, rest: &[Word]) -> (Vec<String>, Source<'_>) {
    let mut code = Vec::new();
    let mut operand = false;
    let mut script = None;
    let mut i = 0;
    while i < rest.len() {
        let v = rest[i].value.as_str();
        i += 1;
        if v == "-" {
            break;
        }
        if v == "--" {
            script = rest.get(i).filter(|w| w.value != "-");
            break;
        }
        if !v.starts_with('-') {
            script = Some(&rest[i - 1]);
            break;
        }
        if let Some(long) = v.strip_prefix("--") {
            if lang == Lang::Node {
                for name in ["eval", "print"] {
                    if let Some(c) = long.strip_prefix(&format!("{name}=")) {
                        code.push(c.to_string());
                    } else if long == name && i < rest.len() {
                        code.push(rest[i].value.clone());
                        i += 1;
                    }
                }
            }
            continue;
        }
        let letters: Vec<char> = v[1..].chars().collect();
        let code_letters: &[char] = match lang {
            Lang::Python => &['c'],
            Lang::Node => &['e', 'p'],
            Lang::Perl => &['e', 'E'],
            Lang::Ruby => &['e'],
        };
        let value_letters: &[char] = match lang {
            Lang::Python => &['m', 'W', 'X'],
            _ => &[],
        };
        for (k, ch) in letters.iter().enumerate() {
            let tail: String = letters[k + 1..].iter().collect();
            if code_letters.contains(ch) {
                if tail.is_empty() {
                    if i < rest.len() {
                        code.push(rest[i].value.clone());
                        i += 1;
                    }
                } else {
                    code.push(tail);
                }
                break;
            }
            if value_letters.contains(ch) {
                if *ch == 'm' {
                    operand = true;
                }
                if tail.is_empty() {
                    i += 1;
                }
                break;
            }
        }
        // Python stops reading options at its code; node, perl and ruby read every -e.
        if operand || (lang == Lang::Python && !code.is_empty()) {
            break;
        }
    }
    // node and ruby have options with values (`-r`, `--require`, `-I`, `-C` and more) that the
    // loop above may take for a script, so every word spelled as their code option is read too.
    if matches!(lang, Lang::Node | Lang::Ruby) {
        code.extend(code_anywhere(lang, rest));
    }
    let source = if operand || !code.is_empty() {
        Source::Named
    } else {
        match script {
            Some(w) => Source::Script(w),
            None => Source::Stdin,
        }
    };
    (code, source)
}

/// The `NODE_*` variables an inherited environment may hold for node's test runner form to be
/// taken: none makes node write a file or load code. Any other `NODE_*` variable refuses the
/// form, since several make node write files of its own or take more options whatever its
/// words (`NODE_V8_COVERAGE`: coverage; `NODE_COMPILE_CACHE`: compiled modules;
/// `NODE_REDIRECT_WARNINGS`: a warnings file; `NODE_OPTIONS`: `--require`, `--import`, a
/// reporter), and a node release may add more (Issue 2474).
const NODE_ENV_HARMLESS: &[&str] = &["NODE_DISABLE_COMPILE_CACHE", "NODE_NO_WARNINGS", "NODE_ENV"];

/// The only programs a line may run for node's test runner form to be taken: none of them sets
/// a variable of the line's shell (Issue 2474).
const NODE_TEST_LINE: &[&str] = &["cd", "node", "nodejs"];

/// Issue 2474: true when node's environment is read as clear, failing closed: every `NODE_*`
/// name of `inherited` (the environment where the hook runs, which the Bash call inherits) is
/// one of `NODE_ENV_HARMLESS`, and the line cannot set one: its text never spells `NODE_`, and
/// each of its simple commands is one of `NODE_TEST_LINE` with no assignment word (so no
/// `export`, `env`, `.`, `source`, `eval`, `set -a`, function of the line or of the shell's
/// profile is run before node).
fn node_env_clear<S: AsRef<str>>(
    text: &str,
    simple: &[Vec<Word>],
    inherited: impl IntoIterator<Item = S>,
) -> bool {
    if node_inherited_unlisted(inherited) || text.contains("NODE_") {
        return false;
    }
    simple.iter().all(|ws| {
        ws.first().is_some_and(|program| {
            !words::is_assignment(program) && NODE_TEST_LINE.contains(&program.value.as_str())
        })
    })
}

/// Issue 2485: true when a name of `inherited` starts with `NODE_` and is not one of
/// `NODE_ENV_HARMLESS`, whatever its value.
fn node_inherited_unlisted<S: AsRef<str>>(inherited: impl IntoIterator<Item = S>) -> bool {
    inherited.into_iter().any(|n| {
        let n = n.as_ref();
        n.starts_with("NODE_") && !NODE_ENV_HARMLESS.contains(&n)
    })
}

/// Issue 2485: true when node's environment may set a `NODE_` variable outside
/// `NODE_ENV_HARMLESS`, failing closed: one is inherited, or the command `text` (taken whole,
/// with each backslash-newline pair and then every quote and backslash taken out, so that a
/// quote-split name reads as the name) spells `NODE_` followed by a name that is not listed, or
/// by a listed name the shell may continue (any character after it but the end of the text, a
/// blank, or one of `=+;&|()<>}`, such as `$`, `{` or a glob). A name cut short by an expansion
/// (`NODE_$X`) reads as `NODE_` alone, which is not listed.
fn node_env_unlisted<S: AsRef<str>>(text: &str, inherited: impl IntoIterator<Item = S>) -> bool {
    if node_inherited_unlisted(inherited) {
        return true;
    }
    let plain: String = text
        .replace("\\\n", "")
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    plain.match_indices("NODE_").any(|(at, _)| {
        let rest = &plain[at..];
        let len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let ends = rest[len..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "=+;&|()<>}".contains(c));
        !(NODE_ENV_HARMLESS.contains(&&rest[..len]) && ends)
    })
}

/// Issue 2474: true when node's words are, exactly, a run of its test runner that names its
/// test files: `--test` before any operand, every other option one of `NODE_TEST_FLAGS` or
/// `NODE_TEST_VALUED` with its `=value`, and every operand a word that is not an option (a
/// file, folder or pattern, read from disk; none means the runner's default patterns). Any
/// other word (`-`, `--`, `-e`, `--require`, `--test-reporter-destination`, any other option)
/// leaves the call to the reading above, as before. So does a word the shell may turn into
/// other words: one holding `$` or a backquote anywhere, or an operand whose first letter is
/// not a literal one of a path (a glob or brace at its start may expand to an option).
fn node_test_run(rest: &[Word]) -> bool {
    let mut test = false;
    let mut operands = false;
    for w in rest {
        let v = w.value.as_str();
        if [&w.raw, &w.value].iter().any(|s| s.contains(['$', '`'])) {
            return false;
        }
        if v == "--test" {
            test |= !operands;
        } else if !v.starts_with('-') {
            let literal_start = v
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || "._/".contains(c));
            if !literal_start {
                return false;
            }
            operands = true;
        } else if !(NODE_TEST_FLAGS.contains(&v)
            || NODE_TEST_REPORTERS.contains(&v)
            || v.split_once('=')
                .is_some_and(|(name, _)| NODE_TEST_VALUED.contains(&name)))
        {
            return false;
        }
    }
    test
}

/// node's built-in reporters, the only `--test-reporter` values of the form: any other value
/// is a module node loads and runs, a `data:` URL among them, which is inline code (Issue 2474).
const NODE_TEST_REPORTERS: &[&str] = &[
    "--test-reporter=spec",
    "--test-reporter=tap",
    "--test-reporter=dot",
    "--test-reporter=junit",
    "--test-reporter=lcov",
];

/// node's test runner switches that take no value and write nothing (Issue 2474). Coverage
/// (`--experimental-test-coverage`) is not among them: node writes its coverage files itself,
/// where `NODE_V8_COVERAGE` points.
const NODE_TEST_FLAGS: &[&str] = &[
    "--test-only",
    "--test-force-exit",
    "--experimental-test-module-mocks",
];

/// node's test runner options given as `--name=value` whose value names no file it writes and
/// no module it loads (Issue 2474); the coverage options are left out with coverage itself.
const NODE_TEST_VALUED: &[&str] = &[
    "--test-name-pattern",
    "--test-skip-pattern",
    "--test-concurrency",
    "--test-timeout",
    "--test-shard",
    "--test-isolation",
];

/// True when program `p` is an interpreter given inline code: any short option cluster of
/// `rest` holds one of its code letters (python `c`; node `e`, `p`; perl `e`, `E`; ruby `e`;
/// php `r`; lua `e`), wherever the letter stands in the cluster and wherever the cluster stands,
/// or node's `--eval`/`--print` is given.
fn inline_marked(p: &str, rest: &[Word]) -> bool {
    let b = words::base(p);
    let b = b.strip_suffix(".exe").unwrap_or(&b);
    let letters: &[char] = match interpreter(p) {
        Some(Lang::Python) => &['c'],
        Some(Lang::Node) => &['e', 'p'],
        Some(Lang::Perl) => &['e', 'E'],
        Some(Lang::Ruby) => &['e'],
        None if b.starts_with("php") => &['r'],
        None if b.starts_with("lua") || b == "luajit" => &['e'],
        None => return false,
    };
    rest.iter().any(|w| {
        let v = w.value.as_str();
        if let Some(long) = v.strip_prefix("--") {
            return interpreter(p) == Some(Lang::Node)
                && ["eval", "print"]
                    .iter()
                    .any(|n| long == *n || long.starts_with(&format!("{n}=")));
        }
        v.strip_prefix('-')
            .is_some_and(|s| s.chars().any(|c| letters.contains(&c)))
    })
}

/// The code of every word of `rest` spelled as a node or ruby code option (`-e`, a cluster
/// ending in `e` with the code after it, node's `-p`, `--eval`, `--print`), wherever it stands.
fn code_anywhere(lang: Lang, rest: &[Word]) -> Vec<String> {
    let letters: &[char] = match lang {
        Lang::Node => &['e', 'p'],
        _ => &['e'],
    };
    let mut code = Vec::new();
    for (i, w) in rest.iter().enumerate() {
        let v = w.value.as_str();
        let next = || rest.get(i + 1).map(|n| n.value.clone());
        if let Some(long) = v.strip_prefix("--") {
            if lang != Lang::Node {
                continue;
            }
            for name in ["eval", "print"] {
                if let Some(c) = long.strip_prefix(&format!("{name}=")) {
                    code.push(c.to_string());
                } else if long == name {
                    code.extend(next());
                }
            }
            continue;
        }
        let Some(short) = v.strip_prefix('-') else {
            continue;
        };
        if let Some(k) = short.find(|c: char| letters.contains(&c)) {
            let tail = &short[k + 1..];
            if tail.is_empty() {
                code.extend(next());
            } else {
                code.push(tail.to_string());
            }
        }
    }
    code
}

/// True when the words of program `p` ask for a version or help, so that it reads nothing
/// from standard input. A short letter counts only for the program that stops on it: `-v` is
/// verbose execution in a shell, Python and Ruby, and `-V` is also verbose in Ruby. Only the
/// options before `--`, `-` or the first other word count: those after are the code's own
/// arguments.
fn asks_version(p: &str, rest: &[Word]) -> bool {
    let short: &[&str] = match interpreter(p) {
        Some(Lang::Python) => &["-V", "-h"],
        Some(Lang::Node) => &["-v", "-h"],
        Some(Lang::Perl) => &["-v", "-V", "-h"],
        Some(Lang::Ruby) => &["-h"],
        None => &[],
    };
    rest.iter()
        .map(|w| w.value.as_str())
        .take_while(|v| v.starts_with('-') && *v != "-" && *v != "--")
        .any(|v| v == "--version" || v == "--help" || short.contains(&v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str) -> bool {
        let ws: Vec<Word> = words::simple_commands(line).unwrap().remove(0);
        node_test_run(&ws[1..])
    }

    /// Issue 2474: coverage writes files of node's own (where `NODE_V8_COVERAGE` points), so
    /// neither coverage nor its options are of the exact form; the form itself still is.
    #[test]
    fn coverage_is_outside_the_node_test_form() {
        assert!(run("node --test --test-reporter=spec 'tests/*.test.js'"));
        for line in [
            "node --test --experimental-test-coverage 'tests/*.test.js'",
            "node --test --test-coverage-include=src 'tests/*.test.js'",
            "node --test --test-coverage-lines=80 'tests/*.test.js'",
        ] {
            assert!(!run(line), "{line} is outside the form");
        }
    }

    /// The line's simple commands, and whether node's environment is read as clear with the
    /// variables `inherited` set where the hook runs.
    fn clear(line: &str, inherited: &[&str]) -> bool {
        let simple = words::simple_commands(line).unwrap();
        node_env_clear(
            line,
            &simple,
            inherited.iter().copied().chain(["PATH", "HOME"]),
        )
    }

    /// Issue 2474: with a `NODE_*` variable inherited that is not of `NODE_ENV_HARMLESS`, with
    /// one bound on the line, or with anything on the line that may set a variable of its
    /// shell, the environment is not clear, so the test runner's form is not taken.
    #[test]
    fn node_environment_that_may_write_or_load_more_is_not_clear() {
        let run = "node --test 'tests/*.test.js'";
        assert!(clear(run, &[]));
        assert!(clear(
            &format!("cd sub && {run}"),
            &["NODE_DISABLE_COMPILE_CACHE"]
        ));
        assert!(clear(run, NODE_ENV_HARMLESS));
        // Any other NODE_ variable inherited: those that make node write or load more, and one
        // node may add later.
        for var in [
            "NODE_V8_COVERAGE",
            "NODE_OPTIONS",
            "NODE_COMPILE_CACHE",
            "NODE_REDIRECT_WARNINGS",
            "NODE_SOMETHING_NEW",
        ] {
            assert!(!clear(run, &[var]), "{var} inherited");
        }
        for line in [
            // Bound on the line before node, or through env.
            "NODE_V8_COVERAGE=src node --test 'tests/*.test.js'",
            "NODE_OPTIONS=--require=./x.js node --test 'tests/*.test.js'",
            "env NODE_OPTIONS=--require=./x.js node --test 'tests/*.test.js'",
            "/usr/bin/env NODE_V8_COVERAGE=src node --test 'tests/*.test.js'",
            // Exported or declared earlier on the line.
            "export NODE_V8_COVERAGE=src; node --test 'tests/*.test.js'",
            "declare -x NODE_OPTIONS=--require=./x.js && node --test 'tests/*.test.js'",
            "(export NODE_OPTIONS=x; node --test 'tests/*.test.js')",
            // Set without naming it: a file sourced, an export of a word built at run time, eval,
            // every variable exported.
            ". ./vars.sh; node --test 'tests/*.test.js'",
            "( . ./vars.sh; node --test 'tests/*.test.js' )",
            "{ . ./vars.sh; node --test 'tests/*.test.js'; }",
            "if true; then . ./vars.sh; fi; node --test 'tests/*.test.js'",
            "source ./vars.sh && node --test 'tests/*.test.js'",
            "export \"$(cat vars)\"; node --test 'tests/*.test.js'",
            "eval \"$(cat vars)\"; node --test 'tests/*.test.js'",
            "env $(cat vars) node --test 'tests/*.test.js'",
            "set -a; read -r X < f; node --test 'tests/*.test.js'",
            "set -o allexport; node --test 'tests/*.test.js'",
            "command node --test 'tests/*.test.js'",
            // Any other program on the line: a function of the line or of the shell's profile
            // may export one.
            "f() { true; }; f; node --test 'tests/*.test.js'",
            "setup_env && node --test 'tests/*.test.js'",
            "X=1 node --test 'tests/*.test.js'",
        ] {
            assert!(!clear(line, &[]), "{line} may set node's environment");
        }
    }
}
