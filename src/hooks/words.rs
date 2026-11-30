//! The command's own words (docs/design/text-hook-refusals.md, section 5.1; Issue 1092): each
//! simple command as the shell cuts it into words, each word with its quotes removed, the
//! redirections left out. What is not read: the body of a heredoc (except the substitutions the
//! shell runs in an unquoted one), the inside of a quoted word (except a substitution in double
//! quotes), and so the argument of `bash -c`, `sh -c` or a quoted `eval`, and the content of files.
//! The commands of a `$(...)`, backtick or process substitution the same shell runs are commands
//! of the line, read wherever they stand.
//!
//! Like `shell`, this is not a shell: it reads enough of the syntax to cut words. When it cannot
//! (a quote or a substitution that does not close, a `)` with no `(`, a heredoc with no end), the
//! parse is lost, and the hooks read the command as they did before (`shell`).

/// One word: as written (`raw`) and with its quotes and backslashes removed (`value`). A
/// substitution stays in `value` as `$(…)`, a parameter as written (`$X`, `${X}`), so that a
/// reader sees a word it cannot know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub raw: String,
    pub value: String,
}

impl Word {
    /// True when the word is written with a quote or a backslash.
    pub fn quoted(&self) -> bool {
        self.raw.contains(['"', '\'', '\\'])
    }
}

/// A command the shell runs: its leading assignments, and its words from the program word on,
/// after the wrappers (`env`, `command`, `builtin`, `exec`, `sudo`, `nohup`, `time`, `nice`,
/// `timeout`, `xargs`, an unquoted `eval`). `words` is empty for a command of assignments only.
/// The commands after find's `-exec`, `-execdir`, `-ok` and `-okdir` are commands of their own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Command {
    pub assigns: Vec<Word>,
    pub words: Vec<Word>,
}

impl Command {
    /// The program word, empty for a command of assignments only.
    pub fn program(&self) -> &str {
        self.words.first().map(|w| w.value.as_str()).unwrap_or("")
    }

    /// Where the command's words name the program `name`: the program word, and any later
    /// word written without quotes (`stdbuf -o0 git push`, a wrapper this reader does not know).
    /// A quoted word is text, not a program.
    pub fn calls(&self, name: &str) -> Vec<usize> {
        self.words
            .iter()
            .enumerate()
            .filter(|(i, w)| (*i == 0 || !w.quoted()) && names(&w.value, name))
            .map(|(i, _)| i)
            .collect()
    }

    /// The command as written, its words joined by a blank.
    pub fn shown(&self) -> String {
        self.assigns
            .iter()
            .chain(&self.words)
            .map(|w| w.raw.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The parse got lost: the hooks read the command as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lost;

/// How deep substitutions and subshells may nest before the parse counts as lost.
const DEPTH: usize = 64;

/// The simple commands of `text`, each a list of words (substitutions' commands included, in the
/// order they close), or `Lost`.
pub fn simple_commands(text: &str) -> Result<Vec<Vec<Word>>, Lost> {
    let mut p = Parser::new(text, 0);
    p.list(None)?;
    Ok(p.out)
}

/// The commands of `text` as [`commands`] gives them, but with no variable expanded: each word's
/// `value` keeps `$X` as written. For a reader that must not trust a guessed expansion (a name
/// assigned twice, or a `$X` in single quotes, which [`commands`] expands too).
pub fn commands_as_written(text: &str) -> Result<Vec<Command>, Lost> {
    let mut out = Vec::new();
    for words in simple_commands(text)? {
        resolve(&words, Vec::new(), &mut out, 0)?;
    }
    Ok(out)
}

/// The commands of `text` as the shell runs them, with the known variables expanded in their
/// words (see [`assignments`]), or `Lost`.
pub fn commands(text: &str) -> Result<Vec<Command>, Lost> {
    let simple = simple_commands(text)?;
    let known = assignment_words(&simple);
    let pairs: Vec<String> = known
        .iter()
        .map(|w| w.value.clone())
        .filter(|v| !v.is_empty())
        .collect();
    let mut out = Vec::new();
    for words in simple {
        let mut expanded = Vec::new();
        for w in words {
            let value = super::shell::expand(&w.value, &pairs);
            // An unquoted expansion is split into words at blanks, as the shell splits it (the
            // whole word is split, also its quoted parts: that leans to reading more words). Each
            // field is a word of its own, written as its value: no quote of the word was its.
            if unquoted_param(&w.raw) && !is_assignment(&w) && value != w.value {
                expanded.extend(value.split_whitespace().map(|v| Word {
                    raw: v.to_string(),
                    value: v.to_string(),
                }));
                continue;
            }
            expanded.push(Word { value, raw: w.raw });
        }
        resolve(&expanded, Vec::new(), &mut out, 0)?;
    }
    Ok(out)
}

/// True when the word as written holds a `$NAME` or `${...}` outside quotes: at its own place in
/// the word, so another part of the word may be quoted (Issue 1144). In an ANSI-C quote `$'...'` a
/// backslash escapes the next character, so `\'` does not close it.
pub(crate) fn unquoted_param(raw: &str) -> bool {
    let c: Vec<char> = raw.chars().collect();
    let (mut single, mut double, mut ansi) = (false, false, false);
    let mut i = 0;
    while i < c.len() {
        if ansi {
            match c[i] {
                '\\' => i += 1,
                '\'' => ansi = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        match c[i] {
            '$' if !single && !double && c.get(i + 1) == Some(&'\'') => {
                ansi = true;
                i += 1;
            }
            '\\' if !single => i += 1,
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '$' if !single
                && !double
                && c.get(i + 1)
                    .is_some_and(|n| *n == '{' || *n == '_' || n.is_ascii_alphanumeric()) =>
            {
                return true;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Every assignment of the simple commands: their leading `NAME=value` words, and the
/// `NAME=value` arguments of `export`, `declare`, `typeset`, `local` and `readonly`, as words
/// whose value is `NAME=value`.
pub fn assignment_words(simple: &[Vec<Word>]) -> Vec<Word> {
    let mut out = Vec::new();
    for words in simple {
        let mut k = 0;
        while k < words.len() && is_assignment(&words[k]) {
            out.push(words[k].clone());
            k += 1;
        }
        if let Some(w) = words.get(k)
            && matches!(
                w.raw.as_str(),
                "export" | "declare" | "typeset" | "local" | "readonly"
            )
        {
            out.extend(words[k + 1..].iter().filter(|w| is_assignment(w)).cloned());
        }
    }
    out
}

/// The names `NAME=value` words assign, in order.
pub fn assigned_names(assigns: &[Word]) -> Vec<String> {
    assigns
        .iter()
        .filter_map(|w| {
            let end = w.raw.find(['=', '[', '+'])?;
            Some(w.raw[..end].to_string())
        })
        .collect()
}

/// `NAME=`, `NAME+=` or `NAME[...]=` at the start of the word as written.
pub fn is_assignment(w: &Word) -> bool {
    let raw: Vec<char> = w.raw.chars().collect();
    let mut k = 0;
    if !raw
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
    {
        return false;
    }
    while k < raw.len() && (raw[k].is_ascii_alphanumeric() || raw[k] == '_') {
        k += 1;
    }
    if raw.get(k) == Some(&'[') {
        match raw[k..].iter().position(|&c| c == ']') {
            Some(e) => k += e + 1,
            None => return false,
        }
    }
    if raw.get(k) == Some(&'+') {
        k += 1;
    }
    raw.get(k) == Some(&'=')
}

/// The base name of a program word, lowercased (`/usr/bin/GH.exe` is `gh.exe`).
pub fn base(program: &str) -> String {
    program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_lowercase()
}

/// True when the program word names `name` (`name`, `name.exe`, a path ending in either).
pub fn names(program: &str, name: &str) -> bool {
    let b = base(program);
    b == name || b == format!("{name}.exe")
}

/// `words` as the commands the shell runs: through the wrappers to the program word, and the
/// commands after find's `-exec`. Wrappers nested deeper than `DEPTH` lose the parse.
fn resolve(
    words: &[Word],
    mut assigns: Vec<Word>,
    out: &mut Vec<Command>,
    depth: usize,
) -> Result<(), Lost> {
    if depth > DEPTH {
        return Err(Lost);
    }
    let mut k = 0;
    while k < words.len() && is_assignment(&words[k]) {
        assigns.push(words[k].clone());
        k += 1;
    }
    let rest = &words[k..];
    let Some(first) = rest.first() else {
        out.push(Command {
            assigns,
            words: vec![],
        });
        return Ok(());
    };
    if let Some(split) = env_split_string(rest) {
        return resolve(&split, assigns, out, depth + 1);
    }
    if let Some(skip) = wrapper(rest) {
        // `env NAME=value cmd`: the assignments are the command's.
        assigns.extend(
            rest[1..skip.min(rest.len())]
                .iter()
                .filter(|w| is_assignment(w))
                .cloned(),
        );
        if skip < rest.len() {
            return resolve(&rest[skip..], assigns, out, depth + 1);
        }
        out.push(Command {
            assigns,
            words: rest.to_vec(),
        });
        return Ok(());
    }
    if names(&first.value, "find") {
        let mut j = 1;
        while j < rest.len() {
            if matches!(
                rest[j].value.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir"
            ) {
                let start = j + 1;
                let mut e = start;
                while e < rest.len() && !matches!(rest[e].value.as_str(), ";" | "+") {
                    e += 1;
                }
                if start < e {
                    resolve(&rest[start..e], Vec::new(), out, depth + 1)?;
                }
                j = e;
            }
            j += 1;
        }
    }
    out.push(Command {
        assigns,
        words: rest.to_vec(),
    });
    Ok(())
}

/// When `words` is an `env` whose `-S` (`--split-string`) gives the command line: that string
/// split at blanks, then the words after it, as env runs them.
fn env_split_string(words: &[Word]) -> Option<Vec<Word>> {
    if base(&words[0].value) != "env" {
        return None;
    }
    let piece = |v: &str| Word {
        raw: v.to_string(),
        value: v.to_string(),
    };
    let mut j = 1;
    while j < words.len() {
        let v = words[j].value.as_str();
        let (string, next) = if v == "--split-string" {
            (words.get(j + 1)?.value.clone(), j + 2)
        } else if let Some(s) = v.strip_prefix("--split-string=") {
            (s.to_string(), j + 1)
        } else if v.starts_with('-') && !v.starts_with("--") && v.contains('S') {
            let after = &v[v.find('S')? + 1..];
            if after.is_empty() {
                (words.get(j + 1)?.value.clone(), j + 2)
            } else {
                (after.to_string(), j + 1)
            }
        } else if v.starts_with('-') && v.len() > 1 {
            j += if matches!(v, "-u" | "--unset" | "-C" | "--chdir") {
                2
            } else {
                1
            };
            continue;
        } else if is_assignment(&words[j]) {
            j += 1;
            continue;
        } else {
            return None;
        };
        let mut out: Vec<Word> = split_string(&string).iter().map(|s| piece(s)).collect();
        out.extend(words.get(next..).unwrap_or(&[]).iter().cloned());
        return Some(out);
    }
    None
}

/// The words of an `env -S` string, as GNU env splits it: blanks separate; `'...'` is literal;
/// `"..."` keeps blanks and takes backslash escapes; outside quotes `\_` separates, `\c` ends
/// the string, `#` at a word's start begins a comment, and `\n`, `\t` and the like are their
/// characters.
fn split_string(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut i = 0;
    let escape = |e: char, in_double: bool| match e {
        'n' => Some('\n'),
        't' => Some('\t'),
        'f' => Some('\u{c}'),
        'v' => Some('\u{b}'),
        'r' => Some('\r'),
        '_' if in_double => Some(' '),
        _ => Some(e),
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            // GNU env's blanks: C's isspace.
            ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' => {
                out.extend(cur.take());
                i += 1;
            }
            '#' if cur.is_none() => break,
            '\'' => {
                let w = cur.get_or_insert_with(String::new);
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    w.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                let w = cur.get_or_insert_with(String::new);
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        w.extend(escape(c[i + 1], true));
                        i += 2;
                        continue;
                    }
                    w.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            '\\' if i + 1 < c.len() => {
                let e = c[i + 1];
                i += 2;
                match e {
                    '_' => out.extend(cur.take()),
                    'c' => break,
                    _ => cur.get_or_insert_with(String::new).extend(escape(e, false)),
                }
            }
            _ => {
                cur.get_or_insert_with(String::new).push(ch);
                i += 1;
            }
        }
    }
    out.extend(cur);
    out
}

/// When `words[0]` is a wrapper, how many words to skip to its program word (all of them when it
/// names none).
fn wrapper(words: &[Word]) -> Option<usize> {
    let w = words[0].value.as_str();
    // The options that take the next word as their value.
    let valued: &[&str] = match base(w).as_str() {
        "env" => &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"],
        // `!` after `time` negates the pipeline; the command follows it.
        "command" | "builtin" | "nohup" | "eval" | "time" | "!" => &[],
        "exec" => &["-a"],
        "sudo" => &[
            "-u",
            "-g",
            "-h",
            "-p",
            "-C",
            "-D",
            "-r",
            "-t",
            "-U",
            "-T",
            "--user",
            "--group",
            "--host",
            "--prompt",
            "--chdir",
            "--role",
            "--type",
            "--other-user",
            "--command-timeout",
        ],
        "nice" => &["-n", "--adjustment"],
        "timeout" => &["-s", "--signal", "-k", "--kill-after"],
        "xargs" => &[
            "-a",
            "--arg-file",
            "-d",
            "--delimiter",
            "-E",
            "-I",
            "-L",
            "--max-lines",
            "-n",
            "--max-args",
            "-P",
            "--max-procs",
            "-s",
            "--max-chars",
            "--process-slot-var",
        ],
        _ => return None,
    };
    let mut j = 1;
    while j < words.len() {
        let v = words[j].value.as_str();
        if v == "--" {
            j += 1;
            break;
        }
        if v.starts_with('-') && v.len() > 1 {
            j += if valued.contains(&v) { 2 } else { 1 };
            continue;
        }
        if base(w) == "env" && is_assignment(&words[j]) {
            j += 1;
            continue;
        }
        break;
    }
    if base(w) == "timeout" && j < words.len() {
        // The duration.
        j += 1;
    }
    Some(j)
}

struct Parser {
    c: Vec<char>,
    i: usize,
    out: Vec<Vec<Word>>,
    /// Heredocs waiting for their bodies: delimiter, strip tabs, expand.
    pending: Vec<(String, bool, bool)>,
    /// True while the simple commands read are not commands (an array's elements, a `for`
    /// header, an arithmetic); the substitutions inside are read all the same.
    mute: bool,
    depth: usize,
}

/// What the next word is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Word,
    Redirect,
    Heredoc(bool),
}

impl Parser {
    fn new(text: &str, depth: usize) -> Parser {
        Parser {
            c: text.chars().collect(),
            i: 0,
            out: vec![],
            pending: vec![],
            mute: false,
            depth,
        }
    }

    fn at(&self, j: usize) -> char {
        self.c.get(j).copied().unwrap_or('\0')
    }

    /// Reads commands up to `end` (a `)` closing a subshell or a substitution) or the end of the
    /// text.
    fn list(&mut self, end: Option<char>) -> Result<(), Lost> {
        if self.depth > DEPTH {
            return Err(Lost);
        }
        let mut cur: Vec<Word> = Vec::new();
        let mut word: Option<Word> = None;
        let mut next = Next::Word;
        // `case`: how many are open, and whether the words read now are a pattern.
        let mut cases = 0usize;
        let mut pattern = false;
        // A `for` or `select` header, or the name after `function`: not a command.
        let mut header = false;
        let mut skip_name = false;
        loop {
            let ch = self.at(self.i);
            let nc = self.at(self.i + 1);
            if self.i >= self.c.len() {
                if end.is_some() {
                    return Err(Lost);
                }
                self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                self.finish_cmd(&mut cur, pattern, &mut header);
                if !self.pending.is_empty() {
                    return Err(Lost);
                }
                return Ok(());
            }
            match ch {
                ' ' | '\t' => {
                    self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                    self.after_word(
                        &mut cur,
                        &mut header,
                        &mut skip_name,
                        &mut cases,
                        &mut pattern,
                    );
                    self.i += 1;
                }
                '\\' if nc == '\n' => self.i += 2,
                '\\' => {
                    let w = word.get_or_insert_with(empty);
                    w.raw.push('\\');
                    if self.i + 1 < self.c.len() {
                        w.raw.push(nc);
                        w.value.push(nc);
                    }
                    self.i += 2;
                }
                '\n' => {
                    self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                    self.after_word(
                        &mut cur,
                        &mut header,
                        &mut skip_name,
                        &mut cases,
                        &mut pattern,
                    );
                    self.finish_cmd(&mut cur, pattern, &mut header);
                    self.i += 1;
                    self.heredoc_bodies()?;
                }
                '#' if word.is_none() => {
                    while self.i < self.c.len() && self.at(self.i) != '\n' {
                        self.i += 1;
                    }
                }
                ';' | '&' | '|' => {
                    self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                    self.after_word(
                        &mut cur,
                        &mut header,
                        &mut skip_name,
                        &mut cases,
                        &mut pattern,
                    );
                    if ch == '&' && nc == '>' {
                        self.i += if self.at(self.i + 2) == '>' { 3 } else { 2 };
                        next = Next::Redirect;
                        continue;
                    }
                    self.finish_cmd(&mut cur, pattern, &mut header);
                    let two: String = [ch, nc].iter().collect();
                    if ch == ';' && nc == ';' {
                        self.i += if self.at(self.i + 2) == '&' { 3 } else { 2 };
                        if cases > 0 {
                            pattern = true;
                        }
                    } else if two == ";&" {
                        self.i += 2;
                        if cases > 0 {
                            pattern = true;
                        }
                    } else if matches!(two.as_str(), "&&" | "||" | "|&") {
                        self.i += 2;
                    } else {
                        self.i += 1;
                    }
                }
                '(' if word.as_ref().is_some_and(|w| w.raw.ends_with('=')) => {
                    // An array's elements: words, not a command.
                    self.i += 1;
                    let w = word.get_or_insert_with(empty);
                    w.raw.push_str("(…)");
                    w.value.push_str("(…)");
                    self.nested(true, |p| p.list(Some(')')))?;
                }
                '(' => {
                    self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                    self.i += 1;
                    if pattern {
                        // A pattern's leading `(`.
                        continue;
                    }
                    let mute = self.mute || header || (nc == '(' && cur.is_empty());
                    self.finish_cmd(&mut cur, pattern, &mut header);
                    self.nested(mute, |p| p.list(Some(')')))?;
                }
                ')' => {
                    self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                    self.after_word(
                        &mut cur,
                        &mut header,
                        &mut skip_name,
                        &mut cases,
                        &mut pattern,
                    );
                    self.i += 1;
                    if pattern {
                        pattern = false;
                        cur.clear();
                        continue;
                    }
                    if end == Some(')') {
                        self.finish_cmd(&mut cur, pattern, &mut header);
                        return Ok(());
                    }
                    return Err(Lost);
                }
                '<' | '>' => {
                    if nc == '(' {
                        // A process substitution: a word, whose commands are the line's.
                        self.i += 2;
                        let w = word.get_or_insert_with(empty);
                        w.raw.push_str("$(…)");
                        w.value.push_str("$(…)");
                        self.nested(false, |p| p.list(Some(')')))?;
                        continue;
                    }
                    if word.as_ref().is_some_and(|w| {
                        !w.raw.is_empty() && w.raw.chars().all(|c| c.is_ascii_digit())
                    }) {
                        // A file descriptor.
                        word = None;
                    }
                    self.finish_word(&mut word, &mut cur, &mut next, &mut pattern, &mut cases)?;
                    if ch == '<' && nc == '<' && self.at(self.i + 2) == '<' {
                        self.i += 3;
                        next = Next::Redirect;
                    } else if ch == '<' && nc == '<' {
                        self.i += 2;
                        let strip = self.at(self.i) == '-';
                        if strip {
                            self.i += 1;
                        }
                        next = Next::Heredoc(strip);
                    } else {
                        self.i += 1;
                        if matches!(self.at(self.i), '>' | '&' | '|')
                            || (ch == '<' && self.at(self.i) == '>')
                        {
                            self.i += 1;
                        }
                        next = Next::Redirect;
                    }
                }
                '\'' => {
                    let w = word.get_or_insert_with(empty);
                    w.raw.push('\'');
                    self.i += 1;
                    loop {
                        if self.i >= self.c.len() {
                            return Err(Lost);
                        }
                        let c = self.at(self.i);
                        self.i += 1;
                        w.raw.push(c);
                        if c == '\'' {
                            break;
                        }
                        w.value.push(c);
                    }
                }
                '"' => {
                    self.i += 1;
                    let mut w = word.take().unwrap_or_else(empty);
                    w.raw.push('"');
                    self.text(Some('"'), &mut w)?;
                    w.raw.push('"');
                    word = Some(w);
                }
                '`' => {
                    let mut w = word.take().unwrap_or_else(empty);
                    self.backtick(&mut w)?;
                    word = Some(w);
                }
                '$' => {
                    let mut w = word.take().unwrap_or_else(empty);
                    self.dollar(&mut w, true)?;
                    word = Some(w);
                }
                _ => {
                    let w = word.get_or_insert_with(empty);
                    w.raw.push(ch);
                    w.value.push(ch);
                    self.i += 1;
                }
            }
        }
    }

    /// Runs `f` on this parser with `mute` set, one level deeper, restoring both after.
    fn nested(
        &mut self,
        mute: bool,
        f: impl FnOnce(&mut Parser) -> Result<(), Lost>,
    ) -> Result<(), Lost> {
        if self.depth >= DEPTH {
            return Err(Lost);
        }
        let saved = self.mute;
        self.mute = mute;
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        self.mute = saved;
        r
    }

    /// Ends the word being read: an argument, a redirection's target (dropped), or a heredoc's
    /// delimiter.
    fn finish_word(
        &mut self,
        word: &mut Option<Word>,
        cur: &mut Vec<Word>,
        next: &mut Next,
        pattern: &mut bool,
        cases: &mut usize,
    ) -> Result<(), Lost> {
        let Some(w) = word.take() else {
            return Ok(());
        };
        match *next {
            Next::Redirect => {}
            Next::Heredoc(strip) => {
                if w.raw.contains(['$', '`']) && !w.quoted() {
                    return Err(Lost);
                }
                let expand = !w.quoted();
                self.pending.push((w.value, strip, expand));
            }
            Next::Word => {
                if *pattern {
                    if cur.is_empty() && w.raw == "esac" && *cases > 0 {
                        *cases -= 1;
                        *pattern = false;
                    }
                    return Ok(());
                }
                cur.push(w);
            }
        }
        *next = Next::Word;
        Ok(())
    }

    /// After a word ends: a keyword at the command's start is not a word of the command.
    fn after_word(
        &mut self,
        cur: &mut Vec<Word>,
        header: &mut bool,
        skip_name: &mut bool,
        cases: &mut usize,
        pattern: &mut bool,
    ) {
        if cur.len() != 1 || *header {
            if *header
                && cur.len() >= 2
                && cur[0].raw == "case"
                && cur.last().is_some_and(|w| w.raw == "in")
            {
                cur.clear();
                *header = false;
                *cases += 1;
                *pattern = true;
            }
            return;
        }
        if *skip_name {
            *skip_name = false;
            cur.clear();
            return;
        }
        match cur[0].raw.as_str() {
            // `time` stays: it is read as a wrapper, with its `-p`.
            "if" | "then" | "else" | "elif" | "fi" | "do" | "done" | "while" | "until" | "!"
            | "{" | "}" => cur.clear(),
            "esac" if *cases > 0 => {
                *cases -= 1;
                cur.clear();
            }
            "function" => {
                cur.clear();
                *skip_name = true;
            }
            "for" | "select" => *header = true,
            "case" => *header = true,
            _ => {}
        }
    }

    fn finish_cmd(&mut self, cur: &mut Vec<Word>, pattern: bool, header: &mut bool) {
        let words = std::mem::take(cur);
        let was_header = std::mem::replace(header, false);
        if words.is_empty() || pattern || was_header || self.mute {
            return;
        }
        self.out.push(words);
    }

    /// The bodies of the heredocs waiting, from the line after their command. An unquoted one's
    /// substitutions are read; the rest of the body is not.
    fn heredoc_bodies(&mut self) -> Result<(), Lost> {
        let pending = std::mem::take(&mut self.pending);
        for (delim, strip, expand) in pending {
            let mut body = String::new();
            loop {
                if self.i >= self.c.len() {
                    return Err(Lost);
                }
                // In an unquoted heredoc the shell joins a backslash-newline before it compares
                // the line with the delimiter: `EO\` then `F` ends a heredoc of `EOF` (Issue
                // 1095). A quoted heredoc's lines are taken as written.
                let mut line = String::new();
                let mut e;
                loop {
                    e = self.i;
                    while e < self.c.len() && self.c[e] != '\n' {
                        e += 1;
                    }
                    line.extend(&self.c[self.i..e]);
                    self.i = (e + 1).min(self.c.len());
                    let escapes = line.chars().rev().take_while(|&c| c == '\\').count();
                    if expand && e < self.c.len() && escapes % 2 == 1 {
                        line.pop();
                        continue;
                    }
                    break;
                }
                let cmp = if strip {
                    line.trim_start_matches('\t')
                } else {
                    line.as_str()
                };
                if cmp == delim {
                    break;
                }
                body.push_str(&line);
                body.push('\n');
                if e >= self.c.len() {
                    return Err(Lost);
                }
            }
            if expand {
                let mut p = Parser::new(&body, self.depth + 1);
                let mut w = empty();
                p.text(None, &mut w)?;
                self.out.append(&mut p.out);
            }
        }
        Ok(())
    }

    /// Text where only `\`, `$` and backticks are special: inside double quotes (up to `close`)
    /// or an unquoted heredoc's body (to the end).
    fn text(&mut self, close: Option<char>, w: &mut Word) -> Result<(), Lost> {
        loop {
            if self.i >= self.c.len() {
                return if close.is_some() { Err(Lost) } else { Ok(()) };
            }
            let ch = self.at(self.i);
            let nc = self.at(self.i + 1);
            if Some(ch) == close {
                self.i += 1;
                return Ok(());
            }
            match ch {
                '\\' => {
                    w.raw.push('\\');
                    if self.i + 1 < self.c.len() {
                        w.raw.push(nc);
                        if !matches!(nc, '$' | '`' | '"' | '\\' | '\n') {
                            w.value.push('\\');
                        }
                        if nc != '\n' {
                            w.value.push(nc);
                        }
                    }
                    self.i += 2;
                }
                '`' => self.backtick(w)?,
                '$' => self.dollar(w, false)?,
                _ => {
                    w.raw.push(ch);
                    w.value.push(ch);
                    self.i += 1;
                }
            }
        }
    }

    /// A backtick substitution at `self.i`: its commands are the line's.
    fn backtick(&mut self, w: &mut Word) -> Result<(), Lost> {
        self.i += 1;
        let mut inner = String::new();
        loop {
            if self.i >= self.c.len() {
                return Err(Lost);
            }
            let ch = self.at(self.i);
            let nc = self.at(self.i + 1);
            if ch == '`' {
                self.i += 1;
                break;
            }
            if ch == '\\' && matches!(nc, '`' | '\\' | '$') {
                inner.push(nc);
                self.i += 2;
                continue;
            }
            inner.push(ch);
            self.i += 1;
        }
        w.raw.push_str("`…`");
        w.value.push_str("`…`");
        let mut p = Parser::new(&inner, self.depth + 1);
        p.list(None)?;
        self.out.append(&mut p.out);
        Ok(())
    }

    /// A `$` at `self.i`: a substitution (its commands are the line's), a parameter, an
    /// arithmetic, `$'...'` or `$"..."` (`bare`: outside double quotes).
    fn dollar(&mut self, w: &mut Word, bare: bool) -> Result<(), Lost> {
        let nc = self.at(self.i + 1);
        match nc {
            '(' => {
                let arith = self.at(self.i + 2) == '(';
                self.i += 2;
                w.raw.push_str("$(…)");
                w.value.push_str("$(…)");
                // An arithmetic's text is not a command; its substitutions are.
                self.nested(arith, |p| p.list(Some(')')))
            }
            '{' => {
                let mute = self.mute;
                self.nested(mute, |p| p.param(w, bare))
            }
            '\'' if bare => {
                self.i += 2;
                w.raw.push_str("$'");
                let mut body = String::new();
                loop {
                    if self.i >= self.c.len() {
                        return Err(Lost);
                    }
                    let c = self.at(self.i);
                    if c == '\\' && self.i + 1 < self.c.len() {
                        body.push(c);
                        body.push(self.at(self.i + 1));
                        self.i += 2;
                        continue;
                    }
                    self.i += 1;
                    if c == '\'' {
                        break;
                    }
                    body.push(c);
                }
                w.raw.push_str(&body);
                w.raw.push('\'');
                w.value.push_str(&ansi_c(&body)?);
                Ok(())
            }
            '"' if bare => {
                self.i += 2;
                w.raw.push_str("$\"");
                self.text(Some('"'), w)?;
                w.raw.push('"');
                Ok(())
            }
            _ => {
                w.raw.push('$');
                w.value.push('$');
                self.i += 1;
                Ok(())
            }
        }
    }

    /// A `${...}` at `self.i`: a parameter, whose substitutions are the line's.
    fn param(&mut self, w: &mut Word, bare: bool) -> Result<(), Lost> {
        self.i += 2;
        w.raw.push_str("${");
        w.value.push_str("${");
        loop {
            if self.i >= self.c.len() {
                return Err(Lost);
            }
            let ch = self.at(self.i);
            match ch {
                '}' => {
                    self.i += 1;
                    w.raw.push('}');
                    w.value.push('}');
                    return Ok(());
                }
                '\\' => {
                    w.raw.push(ch);
                    w.raw.push(self.at(self.i + 1));
                    w.value.push(self.at(self.i + 1));
                    self.i += 2;
                }
                '`' => self.backtick(w)?,
                '$' => self.dollar(w, bare)?,
                '"' => {
                    self.i += 1;
                    w.raw.push('"');
                    self.text(Some('"'), w)?;
                    w.raw.push('"');
                }
                '\'' if bare => {
                    self.i += 1;
                    w.raw.push('\'');
                    loop {
                        if self.i >= self.c.len() {
                            return Err(Lost);
                        }
                        let c = self.at(self.i);
                        self.i += 1;
                        w.raw.push(c);
                        if c == '\'' {
                            break;
                        }
                        w.value.push(c);
                    }
                }
                _ => {
                    w.raw.push(ch);
                    w.value.push(ch);
                    self.i += 1;
                }
            }
        }
    }
}

/// The value of the text of a `$'...'` word, as bash decodes its escapes; an escape it cannot
/// decode loses the parse.
fn ansi_c(body: &str) -> Result<String, Lost> {
    let c: Vec<char> = body.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let digits = |from: usize, max: usize, radix: u32| {
        let mut n = 0;
        while n < max && c.get(from + n).is_some_and(|d| d.is_digit(radix)) {
            n += 1;
        }
        let s: String = c[from..from + n].iter().collect();
        (u32::from_str_radix(&s, radix).ok(), n)
    };
    while i < c.len() {
        if c[i] != '\\' || i + 1 >= c.len() {
            out.push(c[i]);
            i += 1;
            continue;
        }
        let e = c[i + 1];
        i += 2;
        let simple = match e {
            'a' => Some('\u{7}'),
            'b' => Some('\u{8}'),
            'e' | 'E' => Some('\u{1b}'),
            'f' => Some('\u{c}'),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'v' => Some('\u{b}'),
            '\\' | '\'' | '"' | '?' => Some(e),
            _ => None,
        };
        if let Some(ch) = simple {
            out.push(ch);
            continue;
        }
        let (code, n) = match e {
            '0'..='7' => {
                let (v, n) = digits(i - 1, 3, 8);
                (v, n.saturating_sub(1))
            }
            'x' => digits(i, 2, 16),
            'u' => digits(i, 4, 16),
            'U' => digits(i, 8, 16),
            'c' => {
                let x = c.get(i).ok_or(Lost)?;
                out.push(char::from_u32((*x as u32) & 0x1f).ok_or(Lost)?);
                i += 1;
                continue;
            }
            _ => {
                // Bash keeps an unknown escape as written.
                out.push('\\');
                out.push(e);
                continue;
            }
        };
        let mut code = code.ok_or(Lost)?;
        if matches!(e, '0'..='7' | 'x') {
            // An octal or hex escape is one byte: bash wraps a larger octal value.
            code &= 0xff;
        }
        out.push(char::from_u32(code).ok_or(Lost)?);
        i += n;
    }
    // Bash ends the quoted text at a NUL.
    if let Some(end) = out.find('\0') {
        out.truncate(end);
    }
    Ok(out)
}

fn empty() -> Word {
    Word {
        raw: String::new(),
        value: String::new(),
    }
}
