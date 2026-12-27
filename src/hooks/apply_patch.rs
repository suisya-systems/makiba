//! Issue 2517: the files a patch of Codex's tool `apply_patch` names, for `worker-boundary` and
//! `tracked-files`.
//!
//! An allowlist of exact forms: the header lines `*** Add File: `, `*** Update File: `,
//! `*** Delete File: ` and, directly after an Update, `*** Move to: `, between `*** Begin Patch`
//! and `*** End Patch`. A patch with any other line where a header is due is refused whole. A body
//! line is told from a header by its first characters. What the patch leaves at a path is worked out
//! from the body (`Target::leaves`), and is unknown for a form not measured.
//!
//! The format is codex-cli 0.178.0's: the grammar its binary carries, and what its own applier
//! accepts, measured. That applier is more lenient (an indented header after an Add or a Delete,
//! white space at a name's end, a heredoc round the patch, an `*** Environment ID: ` line); those
//! forms are refused here. What matters for the hooks is the other way round: no line it takes as
//! a header is taken as body here. In an Add it takes any line without `+` for a header, in an
//! Update only a line that starts with `***`.

use super::worker_boundary::resolve;
use serde_json::Value;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The tool's name in a hook's payload.
pub const TOOL: &str = "apply_patch";

/// The most files one patch may name: each is probed, and may cost a git, within the hook's budget.
const MOST: usize = 100;

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const ADD: &str = "*** Add File: ";
const UPDATE: &str = "*** Update File: ";
const DELETE: &str = "*** Delete File: ";
const MOVE: &str = "*** Move to: ";
const END_OF_FILE: &str = "*** End of File";

/// One file section of a patch, by its headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    Add(String),
    Update { name: String, to: Option<String> },
    Delete(String),
}

/// One path a patch writes or removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The name as the patch spells it.
    pub name: String,
    /// Where the name stands: its folder resolved, its last part not. A removal takes away this
    /// entry, a link included.
    pub stands: PathBuf,
    /// Where it leads, links followed. A write lands here.
    pub lands: PathBuf,
    /// The device and inode there now, if a file is: names that are hard links share it.
    pub inode: Option<(u64, u64)>,
    /// Whether the patch writes there, or removes it.
    pub writes: bool,
    /// The file an Update starts from; `None` for an Add and for a removal.
    pub from: Option<PathBuf>,
    /// The section's lines under its headers, as the patch holds them.
    pub body: Vec<String>,
}

impl Target {
    /// The bytes the patch leaves where it writes, an Update's from `source`, the bytes of the file
    /// it starts from. `None` where the rule measured does not tell them, or once `work`, what is
    /// left of `WORK` for the whole patch, is used up.
    pub fn leaves(&self, source: Option<&[u8]>, work: &mut usize) -> Option<Vec<u8>> {
        if !self.writes {
            return None;
        }
        spend(work, self.body.iter().map(|l| l.len() + 1).sum())?;
        let body: Vec<&str> = self.body.iter().map(|l| l.trim_end_matches('\r')).collect();
        if self.from.is_some() {
            let source = source?;
            spend(work, source.len())?;
            let ends = source.iter().filter(|b| matches!(b, b'\r' | b'\n')).count();
            spend(work, ends * LINE)?;
            let source = std::str::from_utf8(source).ok()?;
            return updated(source, &body, work).map(String::into_bytes);
        }
        let lines = body.iter().map(|l| l.strip_prefix('+'));
        let text: Option<String> = lines.map(|l| l.map(|l| format!("{l}\n"))).collect();
        text.map(String::into_bytes)
    }

    /// The path the call changes.
    pub fn file(&self) -> &Path {
        if self.writes {
            &self.lands
        } else {
            &self.stands
        }
    }
}

/// Where the reader is in the patch.
#[derive(Clone, Copy, PartialEq)]
enum At {
    /// A header is due.
    Header,
    /// In an Add's lines.
    Add,
    /// Directly after an Update's header, where a Move may stand.
    Updated,
    /// In an Update's lines.
    Update,
}

/// Whether `line` is body inside an Update.
fn update_body(line: &str) -> bool {
    let l = line.strip_suffix('\r').unwrap_or(line);
    l.is_empty() || l == END_OF_FILE || l.starts_with([' ', '+', '-']) || l.starts_with("@@")
}

/// The most work the lines of one patch are searched with, over all its files, well within the
/// hook's budget: each byte read, made or compared and each comparison counts one, and each line held
/// `LINE`.
pub const WORK: usize = 50_000_000;

/// What a line held costs, beside its bytes, so that the work bounds the memory too.
const LINE: usize = 16;

/// Takes `n` from what is left of the work; `None` when that is less.
fn spend(work: &mut usize, n: usize) -> Option<()> {
    let left = work.checked_sub(n);
    *work = left.unwrap_or(0);
    left.map(|_| ())
}

/// How a line of a patch is found in the file: as it is, then by the text that is left of both once
/// white space at its end, white space at both ends, and typographic marks too are set aside.
const WAYS: [fn(&str) -> String; 4] = [
    |l| l.to_string(),
    |l| l.trim_end().to_string(),
    |l| l.trim().to_string(),
    |l| l.trim().chars().map(plain_mark).collect(),
];

/// The plain form of a dash, a quote or a space.
fn plain_mark(c: char) -> char {
    match c {
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{2018}'..='\u{201b}' => '\'',
        '\u{201c}'..='\u{201f}' => '"',
        '\u{a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        c => c,
    }
}

/// The lines of a file in each of `WAYS`, made when first asked for.
struct Lines<'a> {
    own: Vec<&'a str>,
    read: [Option<Vec<String>>; 4],
    work: &'a mut usize,
}

impl Lines<'_> {
    /// Where `want` stands at or after line `start`, by the first way that finds it.
    fn seek(&mut self, want: &[String], start: usize) -> Option<usize> {
        let last = self.own.len().checked_sub(want.len())?;
        let size = |lines: &mut dyn Iterator<Item = usize>| lines.map(|n| n + 1).sum::<usize>();
        for (n, way) in WAYS.iter().enumerate() {
            let own = &self.own;
            if self.read[n].is_none() {
                spend(self.work, size(&mut own.iter().map(|l| l.len() + LINE)))?;
            }
            spend(self.work, size(&mut want.iter().map(String::len)))?;
            let lines = self.read[n].get_or_insert_with(|| own.iter().map(|l| way(l)).collect());
            let want: Vec<String> = want.iter().map(|l| way(l)).collect();
            for at in start..=last {
                let mut found = true;
                spend(self.work, 1)?;
                for (a, b) in lines[at..].iter().zip(&want) {
                    // Lines of other lengths differ with no byte read.
                    spend(self.work, if a.len() == b.len() { a.len() + 1 } else { 1 })?;
                    if a != b {
                        found = false;
                        break;
                    }
                }
                if found {
                    return Some(at);
                }
            }
        }
        None
    }
}

/// The lines of `text`, each with its end: CR LF, LF, a CR alone, or none for a last one.
fn lines_of(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let at = rest.find(['\r', '\n']).unwrap_or(rest.len());
        let (line, after) = rest.split_at(at);
        let end = if after.starts_with("\r\n") {
            2
        } else {
            after.len().min(1)
        };
        out.push((line, &after[..end]));
        rest = &after[end..];
    }
    out
}

/// One `@@` part of an Update: the text after `@@ `, its lines each with its mark, and whether it
/// is for the file's end.
type Chunk<'a> = (Option<&'a str>, Vec<(char, &'a str)>, bool);

/// `source` as Codex's own applier leaves it after an Update of the lines `body`, by what
/// codex-cli 0.179.0 was measured to do: a line the patch only names keeps the file's bytes, an
/// added one ends as the file's first line does, and a last line with no end gets one. `None` where
/// the lines are not found, or `work` is used up. Each line of it is one of `source`'s or one of
/// `body`'s: one it adds, or a blank one it only names, which Codex adds where `source` has none.
/// The caller has counted `source`'s bytes and lines.
fn updated(source: &str, body: &[&str], work: &mut usize) -> Option<String> {
    let file = lines_of(source);
    let end = match file.first() {
        Some((_, end)) if !end.is_empty() => end,
        _ => "\n",
    };
    let mut lines = Lines {
        own: file.iter().map(|(line, _)| *line).collect(),
        read: [None, None, None, None],
        work,
    };
    let mut chunks: Vec<Chunk> = Vec::new();
    for l in body {
        if *l == "@@" || l.starts_with("@@ ") {
            let context = l.get(3..).map(str::trim_end).filter(|c| !c.is_empty());
            chunks.push((context, Vec::new(), false));
            continue;
        }
        if chunks.is_empty() {
            chunks.push((None, Vec::new(), false));
        }
        let chunk = chunks.last_mut()?;
        match l.chars().next() {
            _ if *l == END_OF_FILE => chunk.2 = true,
            None => chunk.1.push((' ', "")),
            Some(mark @ (' ' | '+' | '-')) => chunk.1.push((mark, &l[1..])),
            Some(_) => return None,
        }
    }
    if chunks.is_empty() {
        return None;
    }
    let count = file.len();
    let mut added: Vec<Vec<&str>> = vec![Vec::new(); count + 1];
    let mut gone = vec![false; count];
    let mut at = 0;
    for (context, mut chunk, at_end) in chunks {
        if let Some(context) = context {
            at = lines.seek(&[context.to_string()], at)? + 1;
        }
        let old = |chunk: &[(char, &'_ str)]| -> Vec<String> {
            let old = chunk.iter().filter(|(mark, _)| *mark != '+');
            old.map(|(_, l)| l.to_string()).collect()
        };
        let mut want = old(&chunk);
        if chunk.is_empty() {
            return None;
        }
        if want.is_empty() {
            added[count].extend(chunk.iter().map(|(_, l)| *l));
            continue;
        }
        let from = |want: &[String]| match count.checked_sub(want.len()) {
            Some(last) if at_end && !want.is_empty() => at.max(last),
            _ => at,
        };
        let mut found = lines.seek(&want, from(&want));
        if found.is_none() && want.last().is_some_and(String::is_empty) {
            // A blank last line that is not there is left out of the search, and of the lines that
            // take their place; one only named, with added lines after it, is added with them.
            let last = chunk.iter().rposition(|(mark, _)| *mark != '+')?;
            if chunk[last].0 == ' ' && last + 1 < chunk.len() {
                chunk[last].0 = '+';
            } else {
                chunk.remove(last);
            }
            if last < chunk.len() && chunk.last() == Some(&('+', "")) {
                chunk.pop();
            }
            want = old(&chunk);
            found = lines.seek(&want, from(&want));
        }
        at = found?;
        // The added lines stand where their run of changed lines begins.
        let mut run = at;
        for (mark, l) in chunk {
            match mark {
                '+' => added[run].push(l),
                _ => {
                    gone[at] = mark == '-';
                    at += 1;
                    if mark == ' ' {
                        run = at;
                    }
                }
            }
        }
    }
    let mut out = String::with_capacity(source.len());
    for n in 0..=count {
        for l in &added[n] {
            out.push_str(l);
            out.push_str(end);
        }
        if n < count && !gone[n] {
            let (line, its_end) = file[n];
            out.push_str(line);
            out.push_str(if its_end.is_empty() { end } else { its_end });
        }
    }
    Some(out)
}

/// The files `patch` names, in order, each with the lines under its headers, or why it is refused.
pub fn read(patch: &str) -> Result<Vec<(Named, Vec<String>)>, String> {
    let text = patch.strip_suffix('\n').unwrap_or(patch);
    let lines: Vec<&str> = text.split('\n').collect();
    if lines[0] != BEGIN {
        return Err(format!("its first line is not exactly \"{BEGIN}\""));
    }
    if lines.len() < 2 || lines[lines.len() - 1] != END {
        return Err(format!("its last line is not exactly \"{END}\""));
    }
    let mut out: Vec<(Named, Vec<String>)> = Vec::new();
    let mut count = 0;
    let mut at = At::Header;
    for (i, line) in lines.iter().enumerate().take(lines.len() - 1).skip(1) {
        let updates = matches!(at, At::Updated | At::Update) && update_body(line);
        if updates || at == At::Add && line.starts_with('+') {
            if updates {
                at = At::Update;
            }
            if let Some((_, body)) = out.last_mut() {
                body.push(line.to_string());
            }
            continue;
        }
        let named = |name: &str| plain(name).map_err(|why| format!("line {}: {why}", i + 1));
        if let Some(name) = line.strip_prefix(ADD) {
            out.push((Named::Add(named(name)?), Vec::new()));
            at = At::Add;
        } else if let Some(name) = line.strip_prefix(UPDATE) {
            let (name, to) = (named(name)?, None);
            out.push((Named::Update { name, to }, Vec::new()));
            at = At::Updated;
        } else if let Some(name) = line.strip_prefix(DELETE) {
            out.push((Named::Delete(named(name)?), Vec::new()));
            at = At::Header;
        } else if let (At::Updated, Some(name), Some((Named::Update { to, .. }, _))) =
            (at, line.strip_prefix(MOVE), out.last_mut())
        {
            *to = Some(named(name)?);
            at = At::Update;
        } else {
            return Err(format!(
                "line {} is not one of the accepted headers (\"{ADD}<name>\", \"{UPDATE}<name>\", \
                 \"{DELETE}<name>\", or \"{MOVE}<name>\" directly after an Update), at the line's \
                 start: {:?}",
                i + 1,
                line.chars().take(80).collect::<String>()
            ));
        }
        count += 1;
        if count > MOST {
            return Err(format!(
                "it names more than {MOST} files; send it as smaller patches"
            ));
        }
    }
    if out.is_empty() {
        return Err("it names no file".into());
    }
    Ok(out)
}

/// `name`, if it is a plain path: one that the hooks and Codex can only read as the same file.
fn plain(name: &str) -> Result<String, String> {
    let shown = || name.chars().take(80).collect::<String>();
    if name.is_empty() {
        return Err("the header names no file".into());
    }
    if name.trim() != name || name.chars().any(char::is_control) {
        return Err(format!(
            "the name {:?} starts or ends with white space or holds a control character",
            shown()
        ));
    }
    let parts = name.strip_prefix('/').unwrap_or(name).split('/');
    if parts.into_iter().any(|p| matches!(p, "" | "." | "..")) {
        return Err(format!(
            "the name {:?} has an empty, \".\" or \"..\" part; write the path without it",
            shown()
        ));
    }
    Ok(name.to_string())
}

/// What the patch of `payload` writes and removes, or why the call is refused. A relative name is
/// read in the payload's `cwd`, which Codex gives as the folder the patch is applied in.
pub fn targets(payload: &Value) -> Result<Vec<Target>, String> {
    let Some(patch) = payload
        .pointer("/tool_input/command")
        .and_then(Value::as_str)
    else {
        return Err("the payload holds no patch text".into());
    };
    match payload.get("tool_target_is_remote") {
        None | Some(Value::Bool(false)) => {}
        Some(_) => {
            return Err("its files are not on this machine, so they cannot be checked".into());
        }
    }
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(Path::new)
        .filter(|c| c.is_absolute())
        .ok_or("the payload's cwd is not an absolute path")?;
    let target = |name: &str, writes: bool, from: Option<PathBuf>, body: Vec<String>| {
        let path = cwd.join(name);
        let stands = match (path.parent(), path.file_name()) {
            (Some(dir), Some(last)) => resolve(dir).join(last),
            _ => path.clone(),
        };
        let lands = resolve(&path);
        Target {
            name: name.to_string(),
            stands,
            inode: std::fs::metadata(&lands).ok().map(|m| (m.dev(), m.ino())),
            lands,
            writes,
            from,
            body,
        }
    };
    let mut out: Vec<Target> = Vec::new();
    for (n, body) in read(patch)? {
        match n {
            Named::Add(name) => out.push(target(&name, true, None, body)),
            Named::Delete(name) => out.push(target(&name, false, None, body)),
            Named::Update { name, to } => {
                let start = resolve(&cwd.join(&name));
                match to {
                    None => out.push(target(&name, true, Some(start), body)),
                    Some(to) => {
                        out.push(target(&name, false, None, Vec::new()));
                        out.push(target(&to, true, Some(start), body));
                    }
                }
            }
        }
    }
    for (i, a) in out.iter().enumerate() {
        for b in &out[..i] {
            if [&a.stands, &a.lands]
                .iter()
                .any(|p| **p == b.stands || **p == b.lands)
                || (a.inode.is_some() && a.inode == b.inode)
            {
                return Err(format!(
                    "{:?} and {:?} are the same file; send its changes as separate patches",
                    b.name, a.name
                ));
            }
        }
    }
    Ok(out)
}
