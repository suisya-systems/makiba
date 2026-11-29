//! `makiba hook deny-rm-expansion` (Issue 750): a `PreToolUse` hook on Bash, in the worker's
//! settings, that refuses at once a recursive `rm` (`-r`, `-R`, a bundle such as `-rf`, or
//! `--recursive`) whose path holds a variable (`$X`, `${X}`), a command substitution (`$(...)`,
//! backticks), a glob (`*`, `?`, `[`), a brace expansion (`{a,b}`, `{1..3}`) or a leading `~`
//! (`~`, `~/x`, `~user/x`; Issue 788). Claude Code's own check stops such a command on a
//! permission prompt, and the worker waits there until the prompt is refused; a refusal by this
//! hook comes before that check and tells the worker what to do instead (line S-21).
//!
//! It reads the command text as a shell would cut it, far enough to tell a path that expands
//! from a literal one: quotes (single, double) and backslashes, across lines; commands split at
//! the unquoted separators; redirections and their operands set aside; the bodies of command
//! substitutions, of `eval` and of `bash -c` (and `sh -c`, `zsh -c`, `dash -c`) read as commands
//! too. An `rm` counts only where a command starts: after assignments, after the wrappers and
//! reserved words in `SKIPPED`, after `xargs` and its options, or after find's `-exec`. A path
//! that `rm` reads from elsewhere (`xargs rm -rf` with no path, a `find -delete`) is not seen,
//! and is passed by the person's decision on Issue 788: the sandbox limits where it can write.

use super::Refusal;
use serde_json::Value;

/// The line this hook holds.
const LINE: &str = "S-21";

/// How deep substitutions and `eval`/`bash -c` bodies are read; deeper text is refused.
const DEPTH: usize = 8;

/// Put in a word's text before each expansion the shell makes (Issue 792). The outer shell
/// expands it before an `eval` or `bash -c` body is read, so a word of the body that holds the
/// mark expands, whatever its quotes there (`bash -c "rm -rf '$X'"`).
const MARK: char = '\u{E000}';

/// One word of a command: as written, as the shell reads it once quotes and escapes are gone,
/// and whether the shell would expand it (an active `$`, a backtick, an unquoted glob, a brace
/// expansion or a leading `~`).
#[derive(Debug, Clone, Default)]
struct Word {
    raw: String,
    text: String,
    expands: bool,
    /// Where in `text` each unquoted character that is no other kind of expansion stands, in
    /// order: the only characters that can delimit a brace expansion.
    plain: Vec<usize>,
    /// The word starts with an unquoted `~` and its tilde prefix, up to the first unquoted `/`,
    /// is still open and holds no quoted character.
    tilde: bool,
    /// The word's tilde prefix was closed by an unquoted `/`: it expands.
    tilde_done: bool,
}

impl Word {
    /// A quoted or escaped character joins the word: a tilde prefix holding it stays literal.
    fn quoted(&mut self) {
        self.tilde = false;
    }

    /// An unquoted character `c` that is no other kind of expansion joins the word.
    fn plain(&mut self, c: char) {
        match c {
            '~' if self.raw.is_empty() => self.tilde = true,
            '/' if self.tilde => {
                self.tilde = false;
                self.tilde_done = true;
                self.expands = true;
            }
            _ => {}
        }
        self.plain.push(self.text.len());
        self.raw.push(c);
        self.text.push(c);
    }

    /// Where in `text` each of the word's brace expansions opens, found as bash finds one: from
    /// each unquoted `{`, the first unquoted `}` at its own level that closes a body with an
    /// unquoted `,` at that level, or a body that is a sequence with no quoted character. A `}`
    /// that closes neither is passed over, and the `{` stays open.
    fn braces(&self) -> Vec<usize> {
        let at = |k: usize| self.text[self.plain[k]..].chars().next().unwrap_or(' ');
        let mut opens = Vec::new();
        'open: for open in 0..self.plain.len() {
            if at(open) != '{' {
                continue;
            }
            let mut level = 0usize;
            let mut comma = false;
            for close in open + 1..self.plain.len() {
                match at(close) {
                    '{' => level += 1,
                    '}' if level > 0 => level -= 1,
                    '}' => {
                        let body = &self.text[self.plain[open] + 1..self.plain[close]];
                        let unquoted = body.chars().count() == close - open - 1;
                        if comma || (unquoted && sequence(body)) {
                            opens.push(self.plain[open]);
                            continue 'open;
                        }
                    }
                    ',' if level == 0 => comma = true,
                    _ => {}
                }
            }
        }
        opens
    }
}

/// Whether a brace body is a sequence the shell expands: `x..y` or `x..y..n`, with `x` and `y`
/// both integers or both single letters, and `n` an integer.
fn sequence(body: &str) -> bool {
    let integer = |t: &str| {
        let digits = t.strip_prefix(['-', '+']).unwrap_or(t);
        !digits.is_empty() && digits.chars().all(|d| d.is_ascii_digit())
    };
    let letter = |t: &str| t.len() == 1 && t.chars().all(|l| l.is_ascii_alphabetic());
    let parts: Vec<&str> = body.split("..").collect();
    let ends = match parts.as_slice() {
        [x, y] | [x, y, _] => (integer(x) && integer(y)) || (letter(x) && letter(y)),
        _ => false,
    };
    ends && parts.get(2).is_none_or(|n| integer(n))
}

type Command = Vec<Word>;

/// Words that may stand before the command's name and are passed over.
const SKIPPED: &[&str] = &[
    "!", "{", "}", "then", "do", "else", "elif", "if", "while", "until", "time", "command", "exec",
    "builtin", "nohup", "nice", "sudo", "doas", "env",
];

/// The options of a wrapper (or `xargs`) that take the next word as their value, short and long.
/// A long option whose value is optional (`xargs --replace`) takes it only with `=`, one word.
fn valued(wrapper: &str) -> &'static [&'static str] {
    match wrapper {
        "xargs" => &[
            "-I",
            "-n",
            "-P",
            "-L",
            "-s",
            "-d",
            "-E",
            "-a",
            "-i",
            "-l",
            "--max-args",
            "--max-procs",
            "--max-chars",
            "--delimiter",
            "--arg-file",
            "--process-slot-var",
        ],
        "sudo" => &[
            "-u",
            "-g",
            "-h",
            "-p",
            "-C",
            "-D",
            "-R",
            "-r",
            "-t",
            "-U",
            "-T",
            "--user",
            "--group",
            "--host",
            "--prompt",
            "--close-from",
            "--chdir",
            "--chroot",
            "--role",
            "--type",
            "--other-user",
            "--command-timeout",
        ],
        "doas" => &["-u", "-C"],
        "env" => &["-u", "-C", "--unset", "--chdir"],
        "nice" => &["-n", "--adjustment"],
        "time" => &["-f", "-o", "--format", "--output"],
        "exec" => &["-a"],
        _ => &[],
    }
}

pub fn check(payload: &Value) -> Result<(), Refusal> {
    if super::field(payload, "/tool_name") != "Bash" {
        return Ok(());
    }
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    let mut commands = Vec::new();
    if !scan(&command, 0, &mut commands) {
        return Err(Refusal::new(
            LINE,
            command.clone(),
            "the command nests substitutions or eval too deep to read; remove what you made by literal paths, or leave it and say so in your report",
        ));
    }
    for c in &commands {
        if let Some((rm, word)) = expanding_rm(c) {
            let word = unmarked(&word);
            return Err(Refusal::new(
                LINE,
                unmarked(&rm),
                "a recursive rm whose path holds a variable, a command substitution, a glob, a brace expansion or a ~ can delete more than you made, and stops on a permission prompt; remove what you made by literal paths, or leave it and say so in your report",
            )
            .at(word));
        }
    }
    Ok(())
}

/// The commands of `text`, appended to `out`; the bodies of substitutions, `eval` and
/// `bash -c` too. False when they nest deeper than `DEPTH`.
fn scan(text: &str, depth: usize, out: &mut Vec<Command>) -> bool {
    if depth > DEPTH {
        return false;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut ok = true;
    let mut mine: Vec<Command> = Vec::new();
    let mut cmd: Command = Vec::new();
    let mut word: Option<Word> = None;
    // The next word is a redirection's operand, not an argument: `Some(None)` a plain one,
    // `Some(Some(dash))` a here-document's delimiter (`<<`, or `<<-` when dash).
    let mut operand: Option<Option<bool>> = None;
    // The here-documents whose bodies start at the next newline: delimiter, quoted, dash.
    let mut heredocs: Vec<(String, bool, bool)> = Vec::new();
    let mut i = 0;
    let end_word = |word: &mut Option<Word>,
                    cmd: &mut Command,
                    operand: &mut Option<Option<bool>>,
                    heredocs: &mut Vec<(String, bool, bool)>| {
        if let Some(mut w) = word.take() {
            // A mark from the outer shell: this word expands, whatever its quotes here.
            w.expands |= w.text.contains(MARK);
            // An expanding tilde prefix (`~`, `~user`, `~/x`) and every brace expansion;
            // marked too, as the outer shell makes them before a body reads the word.
            // Each mark goes where its expansion stands, so the body word holding it expands;
            // put from the last place back, so the earlier places stay where they are.
            let mut at = w.braces();
            if w.tilde || w.tilde_done {
                at.insert(0, 0);
            }
            if !at.is_empty() {
                w.expands = true;
            }
            for &k in at.iter().rev() {
                w.text.insert(k, MARK);
            }
            match operand.take() {
                None => cmd.push(w),
                Some(None) => {}
                Some(Some(dash)) => {
                    let delim = unmarked(&w.text);
                    let quoted = unmarked(&w.raw) != delim;
                    heredocs.push((delim, quoted, dash));
                }
            }
        }
    };
    let end_cmd = |cmd: &mut Command, out: &mut Vec<Command>| {
        if !cmd.is_empty() {
            out.push(std::mem::take(cmd));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => {
                end_word(&mut word, &mut cmd, &mut operand, &mut heredocs);
                i += 1;
            }
            '\n' => {
                end_word(&mut word, &mut cmd, &mut operand, &mut heredocs);
                end_cmd(&mut cmd, &mut mine);
                operand = None;
                i += 1;
                // The bodies of the here-documents opened on this line: text, not commands,
                // apart from the substitutions of a body whose delimiter is not quoted.
                for (delim, quoted, dash) in std::mem::take(&mut heredocs) {
                    let mut body = String::new();
                    while i < chars.len() {
                        let stop = (i..chars.len())
                            .find(|&j| chars[j] == '\n')
                            .unwrap_or(chars.len());
                        let line: String = chars[i..stop].iter().collect();
                        i = (stop + 1).min(chars.len());
                        // The mark is left out only to compare with the delimiter: the body
                        // keeps it for the substitutions read in it.
                        let bare = unmarked(&line);
                        let seen = if dash {
                            bare.trim_start_matches('\t')
                        } else {
                            &bare
                        };
                        if seen == delim {
                            break;
                        }
                        body.push_str(&line);
                        body.push('\n');
                    }
                    if !quoted {
                        ok &= substitutions(&body, depth + 1, out);
                    }
                }
            }
            ';' | '|' | '(' | ')' => {
                end_word(&mut word, &mut cmd, &mut operand, &mut heredocs);
                end_cmd(&mut cmd, &mut mine);
                operand = None;
                i += 1;
            }
            '&' if chars.get(i + 1) != Some(&'>') => {
                end_word(&mut word, &mut cmd, &mut operand, &mut heredocs);
                end_cmd(&mut cmd, &mut mine);
                operand = None;
                i += 1;
            }
            '&' | '>' | '<' => {
                // A word of digits right before the operator is its descriptor, not an argument.
                if word
                    .as_ref()
                    .is_some_and(|w| !w.raw.is_empty() && w.raw.chars().all(|d| d.is_ascii_digit()))
                {
                    word = None;
                }
                end_word(&mut word, &mut cmd, &mut operand, &mut heredocs);
                let from = i;
                while i < chars.len() && matches!(chars[i], '&' | '>' | '<' | '|' | '-') {
                    // A `-` belongs to the operator only as `<<-`.
                    if chars[i] == '-' && chars[from..i].iter().collect::<String>() != "<<" {
                        break;
                    }
                    i += 1;
                }
                let op: String = chars[from..i].iter().collect();
                operand = Some(match op.as_str() {
                    "<<" => Some(false),
                    "<<-" => Some(true),
                    _ => None,
                });
            }
            '#' if word.is_none() => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            // A continued line: gone, as if it were not there; it starts no word.
            '\\' if chars.get(i + 1) == Some(&'\n') => i += 2,
            '\\' => {
                let w = word.get_or_insert_with(Word::default);
                w.quoted();
                match chars.get(i + 1) {
                    Some(&n) => {
                        w.raw.push(c);
                        w.raw.push(n);
                        w.text.push(n);
                    }
                    None => w.raw.push(c),
                }
                i += 2;
            }
            '\'' => {
                let w = word.get_or_insert_with(Word::default);
                w.quoted();
                let close = (i + 1..chars.len())
                    .find(|&j| chars[j] == '\'')
                    .unwrap_or(chars.len());
                w.raw.extend(&chars[i..(close + 1).min(chars.len())]);
                w.text.extend(&chars[i + 1..close]);
                i = close + 1;
            }
            '"' => {
                let w = word.get_or_insert_with(Word::default);
                w.quoted();
                w.raw.push(c);
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    match chars[i] {
                        '\\' if i + 1 < chars.len() => {
                            let n = chars[i + 1];
                            w.raw.push('\\');
                            w.raw.push(n);
                            if !matches!(n, '$' | '`' | '"' | '\\' | '\n') {
                                w.text.push('\\');
                            }
                            if n != '\n' {
                                w.text.push(n);
                            }
                            i += 2;
                        }
                        '$' | '`' => {
                            let (next, inner) = expansion(&chars, i, depth, out);
                            ok &= inner;
                            if next > i + 1 || chars[i] == '`' {
                                w.expands = true;
                                w.text.push(MARK);
                            }
                            w.raw.extend(&chars[i..next]);
                            w.text.extend(&chars[i..next]);
                            i = next;
                        }
                        d => {
                            w.raw.push(d);
                            w.text.push(d);
                            i += 1;
                        }
                    }
                }
                if i < chars.len() {
                    w.raw.push('"');
                    i += 1;
                }
            }
            '$' | '`' => {
                let w = word.get_or_insert_with(Word::default);
                let (next, inner) = expansion(&chars, i, depth, out);
                ok &= inner;
                if next > i + 1 || c == '`' {
                    w.expands = true;
                    w.text.push(MARK);
                }
                w.raw.extend(&chars[i..next]);
                w.text.extend(&chars[i..next]);
                i = next;
            }
            '*' | '?' | '[' => {
                let w = word.get_or_insert_with(Word::default);
                w.expands = true;
                w.raw.push(c);
                w.text.push(MARK);
                w.text.push(c);
                i += 1;
            }
            _ => {
                word.get_or_insert_with(Word::default).plain(c);
                i += 1;
            }
        }
    }
    end_word(&mut word, &mut cmd, &mut operand, &mut heredocs);
    end_cmd(&mut cmd, &mut mine);
    // The bodies of eval and bash -c, as commands of their own.
    let mut bodies = Vec::new();
    for c in &mine {
        for (start, _) in starts(c) {
            let Some(name) = c.get(start) else { continue };
            let base = basename(&name.text);
            if base == "eval" {
                let rest: Vec<&str> = c[start + 1..].iter().map(|w| w.text.as_str()).collect();
                bodies.push(rest.join(" "));
            } else if matches!(base, "bash" | "sh" | "zsh" | "dash")
                && let Some(body) = shell_body(&c[start + 1..])
            {
                bodies.push(body);
            }
        }
    }
    out.extend(mine);
    for b in bodies {
        ok &= scan(&b, depth + 1, out);
    }
    ok
}

/// The command string of a shell run with `-c`, given the words after the shell's name: its
/// first operand once the options (`-c` among them, alone or in a bundle) are passed over.
fn shell_body(args: &[Word]) -> Option<String> {
    let mut with_c = false;
    let mut i = 0;
    while let Some(w) = args.get(i) {
        let t = w.text.as_str();
        if t == "--" {
            i += 1;
            break;
        } else if matches!(t, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            i += 2;
        } else if t.starts_with("--") {
            i += 1;
        } else if (t.starts_with('-') || t.starts_with('+')) && t.len() > 1 {
            with_c |= t.starts_with('-') && t.contains('c');
            i += 1;
        } else {
            break;
        }
    }
    if with_c {
        args.get(i).map(|w| w.text.clone())
    } else {
        None
    }
}

/// The expansion that starts at `chars[i]` (`$` or a backtick): the index after it, and whether
/// a command body inside it could be read. A body (`$(...)`, backticks) is scanned into `out`.
fn expansion(chars: &[char], i: usize, depth: usize, out: &mut Vec<Command>) -> (usize, bool) {
    if chars[i] == '`' {
        let mut j = i + 1;
        while j < chars.len() && chars[j] != '`' {
            j += if chars[j] == '\\' { 2 } else { 1 };
        }
        let body: String = chars[i + 1..j.min(chars.len())].iter().collect();
        let ok = scan(&body, depth + 1, out);
        return ((j + 1).min(chars.len()), ok);
    }
    match chars.get(i + 1) {
        Some('(') => {
            let close = closing(chars, i + 2, '(', ')');
            let body: String = chars[i + 2..close.min(chars.len())].iter().collect();
            // `$((...))` is arithmetic; reading it as commands only leans to refusing.
            let ok = scan(&body, depth + 1, out);
            ((close + 1).min(chars.len()), ok)
        }
        Some('{') => {
            // `${X:-$(...)}` runs the substitution in its word: the body is read for those.
            let close = closing(chars, i + 2, '{', '}');
            let body: String = chars[i + 2..close.min(chars.len())].iter().collect();
            (
                (close + 1).min(chars.len()),
                substitutions(&body, depth + 1, out),
            )
        }
        Some(&n) if n.is_ascii_alphanumeric() || "_@*#?$!-".contains(n) => {
            let mut j = i + 2;
            if n.is_ascii_alphabetic() || n == '_' {
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
            }
            (j, true)
        }
        // A `$` the shell keeps as it is.
        _ => (i + 1, true),
    }
}

/// The command substitutions inside `text` (a `${...}` body, an unquoted here-document's body),
/// scanned into `out`; false when they nest too deep. Quotes are not followed, which only leans
/// to refusing.
fn substitutions(text: &str, depth: usize, out: &mut Vec<Command>) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut ok = true;
    let mut j = 0;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 2,
            '$' | '`' => {
                let (next, inner) = expansion(&chars, j, depth, out);
                ok &= inner;
                j = next.max(j + 1);
            }
            _ => j += 1,
        }
    }
    ok
}

/// The index of the `close` that ends a group opened just before `from`, past nested groups,
/// quotes and escapes; the end of the text when it does not close.
fn closing(chars: &[char], from: usize, open: char, close: char) -> usize {
    let mut depth = 0usize;
    let mut j = from;
    while j < chars.len() {
        match chars[j] {
            '\\' => j += 1,
            '\'' => {
                j += 1;
                while j < chars.len() && chars[j] != '\'' {
                    j += 1;
                }
            }
            '"' => {
                j += 1;
                while j < chars.len() && chars[j] != '"' {
                    if chars[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
            }
            c if c == open => depth += 1,
            c if c == close => {
                if depth == 0 {
                    return j;
                }
                depth -= 1;
            }
            _ => {}
        }
        j += 1;
    }
    chars.len()
}

/// `text` without the marks of `MARK`.
fn unmarked(text: &str) -> String {
    text.chars().filter(|&ch| ch != MARK).collect()
}

fn basename(text: &str) -> &str {
    text.rsplit('/').next().unwrap_or(text)
}

/// Whether `w` is an assignment `NAME=value`.
fn assignment(w: &Word) -> bool {
    let Some((name, _)) = w.text.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The index of the command's name in `c`, from `from`: past assignments, the words of
/// `SKIPPED` with their options, and `xargs` with its options.
fn name_at(c: &[Word], from: usize) -> usize {
    let mut i = from;
    while let Some(w) = c.get(i) {
        let base = basename(&w.text);
        if assignment(w) {
            i += 1;
        } else if SKIPPED.contains(&base) || base == "xargs" {
            i += 1;
            while let Some(o) = c.get(i) {
                if o.text.starts_with('-') && o.text.len() > 1 {
                    i += 1;
                    if valued(base).contains(&o.text.as_str()) {
                        i += 1;
                    }
                } else if base == "env" && assignment(o) {
                    i += 1;
                } else {
                    break;
                }
            }
        } else {
            return i;
        }
    }
    i
}

/// Where the commands of `c` start, and whether each is a find clause, which a `;` or `+` word
/// ends: the command's name, and the name after each `-exec`, `-execdir`, `-ok` and `-okdir` of a
/// find, a clause's own words passed over to its end.
fn starts(c: &[Word]) -> Vec<(usize, bool)> {
    let first = name_at(c, 0);
    let mut found = vec![(first, false)];
    if c.get(first).is_some_and(|w| basename(&w.text) == "find") {
        let mut j = first + 1;
        while let Some(w) = c.get(j) {
            j += 1;
            // A predicate's operand is not a clause, even when it reads `-exec`.
            j += find_operands(&w.text);
            if matches!(w.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                found.push((name_at(c, j), true));
                while j < c.len() {
                    j += 1;
                    if clause_end(c, j - 1) {
                        break;
                    }
                }
            }
        }
    }
    found
}

/// How many words after find's predicate `p` are its operands (GNU find's).
fn find_operands(p: &str) -> usize {
    match p {
        "-fprintf" => 2,
        "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-iwholename" | "-regex"
        | "-iregex" | "-lname" | "-ilname" | "-type" | "-xtype" | "-user" | "-group" | "-uid"
        | "-gid" | "-perm" | "-size" | "-atime" | "-ctime" | "-mtime" | "-amin" | "-cmin"
        | "-mmin" | "-used" | "-inum" | "-links" | "-samefile" | "-fstype" | "-context"
        | "-maxdepth" | "-mindepth" | "-fprint" | "-fprint0" | "-fls" | "-printf"
        | "-regextype" | "-files0-from" => 1,
        _ if p.starts_with("-newer") || p == "-anewer" || p == "-cnewer" => 1,
        _ => 0,
    }
}

/// Whether word `j` of `c` ends a find clause: a `;`, or a `+` right after `{}`; neither
/// expanding.
fn clause_end(c: &[Word], j: usize) -> bool {
    let w = &c[j];
    !w.expands
        && (w.text == ";" || (w.text == "+" && j > 0 && c[j - 1].text == "{}" && !c[j - 1].expands))
}

/// The recursive rm of command `c` whose path expands, if there is one: the rm as written, and
/// the path that expands.
fn expanding_rm(c: &[Word]) -> Option<(String, String)> {
    for (s, clause) in starts(c) {
        let Some(name) = c.get(s) else { continue };
        if basename(&name.text) != "rm" {
            continue;
        }
        let mut recursive = false;
        let mut options = true;
        let mut expanding = None;
        let mut end = c.len();
        for (j, w) in c.iter().enumerate().skip(s + 1) {
            if clause && clause_end(c, j) {
                end = j;
                break;
            }
            if options && w.text == "--" {
                options = false;
            } else if options && w.text.starts_with("--") {
                recursive |= w.text == "--recursive";
            } else if options && w.text.starts_with('-') && w.text.len() > 1 {
                recursive |= w.text[1..].chars().any(|ch| ch == 'r' || ch == 'R');
            } else if w.expands && expanding.is_none() {
                expanding = Some(w.raw.clone());
            }
        }
        if recursive && let Some(path) = expanding {
            let shown: Vec<&str> = c[s..end].iter().map(|w| w.raw.as_str()).collect();
            return Some((shown.join(" "), path));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::check;
    use serde_json::json;

    fn refused(command: &str) -> bool {
        check(&json!({"tool_name": "Bash", "tool_input": {"command": command}})).is_err()
    }

    #[test]
    fn expanding_paths_of_a_recursive_rm_are_refused() {
        for c in [
            "rm -rf \"$TMPDIR\"/*",
            "rm -rf $TMPDIR/build",
            "rm -rf ${TMPDIR}/x",
            "rm -r $(mktemp -d)",
            "rm -R `pwd`/x",
            "rm --recursive /tmp/a*",
            "rm -fr /tmp/a?",
            "rm -rf /tmp/[ab]",
            "rm -f -r \"$X\"",
            "/bin/rm -rf $X",
            "for d in a b; do rm -rf \"$d\"; done",
            "rm -rf \"\n$X\"",
            "echo \"$(rm -rf \"$X\")\"",
            "rm -rf>/dev/null \"$X\"",
            "rm -rf 2>/dev/null $X",
            "X=1 sudo rm -rf $X",
            "bash -c 'rm -rf $X'",
            "eval \"rm -rf \\$X\"",
            "find . -name x -exec rm -rf {}/* \\;",
            "xargs -n 1 rm -rf $X",
            "cd a && rm -rf ./*",
            "rm -rf -- $X",
        ] {
            assert!(refused(c), "{c:?} passed");
        }
    }

    #[test]
    fn literal_paths_and_other_commands_pass() {
        for c in [
            "rm -rf /tmp/a/build target/debug",
            "rm -rf /tmp/\\$X /tmp/\\*",
            "rm -rf '/tmp/$X' '/tmp/*'",
            "echo rm -rf \"$X\"",
            "rm -f $TMPDIR/x.log",
            "rm $X",
            "ls $X/*; rm -rf /tmp/a",
            "rm -rf /tmp/a # $X",
            "git commit -m 'rm -rf $X'",
            "rm -rf /tmp/a 2>&1",
            "echo $",
        ] {
            assert!(!refused(c), "{c:?} refused");
        }
    }

    /// Here-documents, `${...}` bodies, wrappers' valued options and rm operands `+` and `;`.
    #[test]
    fn heredocs_parameter_bodies_wrapper_values_and_find_clauses() {
        let wrong: Vec<&str> = [
            ("cat <<'EOF'\nrm -rf \"$X\"\nEOF", false),
            ("echo \"${X:-$(rm -rf \"$TMPDIR/build\")}\"", true),
            ("nice -n 5 rm -rf \"$TMPDIR/build\"", true),
            ("rm -rf + \"$TMPDIR/build\"", true),
            ("cat <<EOF\nrm -rf $X\nEOF\nrm -rf /tmp/a", false),
            ("cat <<-\"EOF\"\nrm -rf $X\n\tEOF\nrm -rf $Y", true),
            ("cat <<EOF\n$(rm -rf \"$X\")\nEOF", true),
            ("cat <<< \"$X\"; rm -rf /tmp/a", false),
            ("sudo -u root rm -rf \"$X\"", true),
            ("env -u HOME A=1 rm -rf \"$X\"", true),
            ("time -o t.log rm -rf $X", true),
            ("echo \"${X:-plain}\"", false),
            ("find . -exec rm -rf {} \\; -print $X", false),
            ("true && \\\n    rm -rf \"$X\"", true),
            ("bash -c -e 'rm -rf \"$X\"'", true),
            ("printf '%s\\n' -exec rm -rf \"$X\"", false),
            // Issue 792.
            ("find . -exec sh -c 'rm -rf \"$X\"' sh {} \\;", true),
            ("find . -exec sh -c 'rm -rf /tmp/a' \\;", false),
            (
                "find /dev/null -exec printf '%s\\n' -exec sh -c 'rm -rf \"$X\"' \\;",
                false,
            ),
            ("env --unset FOO rm -rf \"$X\"", true),
            ("env --unset FOO rm -rf /tmp/a", false),
            ("sudo --chroot / rm -rf \"$X\"", true),
            ("sudo -R / rm -rf \"$X\"", true),
            ("nice --adjustment 5 rm -rf $X", true),
            ("bash -c \"rm -rf '$TMPDIR/build'\"", true),
            ("eval \"rm -rf '$X'\"", true),
            ("bash -c \"rm -rf '/tmp/a'\"", false),
            ("cat <<$X\nhello\n$X\nrm -rf \"$Y\"", true),
            ("cat <<$X\nrm -rf \"$Y\"\n$X", false),
            ("env -S rm -rf \"$X\"", true),
            ("env --split-string rm -rf \"$X\"", true),
            (
                "find /dev/null -exec printf '%s\\n' + -exec sh -c 'rm -rf \"$X\"' \\;",
                false,
            ),
            ("find . -exec rm -rf + \"$X\" \\;", true),
            ("find . -exec rm -rf {} + -print \"$X\"", false),
            (
                "find /dev/null -name -exec -o -exec rm -rf \"$X\" \\;",
                true,
            ),
            ("find . -printf -exec -exec sh -c 'rm -rf \"$X\"' \\;", true),
        ]
        .into_iter()
        .filter(|(c, want)| refused(c) != *want)
        .map(|(c, _)| c)
        .collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    /// Brace expansion and `~` (Issue 788), and their literal neighbours.
    #[test]
    fn braces_and_tilde() {
        let wrong: Vec<&str> = [
            ("rm -rf /tmp/{a,b}", true),
            ("rm -rf /tmp/{a}b,c}", true),
            ("rm -rf /tmp/{,{}}", true),
            ("rm -rf /tmp/{a{b}c,d}", true),
            ("rm -rf /tmp/{a}b} /tmp/{a}b,c /tmp/{a\\,b}", false),
            ("rm -rf /tmp/a{1..3}", true),
            ("rm -rf /tmp/{a..c}", true),
            ("rm -rf /tmp/{1..9..2}", true),
            ("rm -rf /tmp/x{a,{b,c}}", true),
            ("rm -rf /tmp/{a,\"b\"}", true),
            ("rm -rf ~", true),
            ("rm -rf ~/x", true),
            ("rm -rf ~user/x", true),
            ("rm -rf a ~+", true),
            ("rm -rf /tmp/{} /tmp/{a} /tmp/{a.b}", false),
            ("rm -rf /tmp/{foo..bar} /tmp/{1..} /tmp/{1..\"3\"}", false),
            ("rm -rf '/tmp/{a,b}' /tmp/\\{a,b} \"/tmp/{a,b}\"", false),
            ("rm -rf /tmp/{\"a,b\"}", false),
            ("rm -rf /tmp/a~ \\~/x '~' \"~/x\" ~\"root\"/x ~\\/x", false),
            ("find . -name x -exec rm -rf {} +", false),
            ("{ rm -rf /tmp/a; }", false),
            ("xargs rm -rf", false),
            ("find . -delete", false),
            ("rm -f ~/x /tmp/{a,b}", false),
            // Issue 792 with 788: braces the outer shell expands before a body is read.
            ("eval rm -rf \\'{a,b}\\'", true),
            ("bash -c \"rm -rf '/tmp/p/'\"{a,b}", true),
            ("eval rm -rf \\'\\{a,b}\\'", false),
            ("eval rm -rf ~\\'/x\\'", false),
            ("eval \"rm -rf '\"{a,b}\"'; true\"", true),
            ("eval \"rm -rf '/tmp/a'; echo \"{a,b}", false),
        ]
        .into_iter()
        .filter(|(c, want)| refused(c) != *want)
        .map(|(c, _)| c)
        .collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
