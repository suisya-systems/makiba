//! `makiba hook deny-rm-expansion` (Issue 750): a `PreToolUse` hook on Bash, in the worker's
//! settings, that refuses at once a recursive `rm` (`-r`, `-R`, a bundle such as `-rf`, or
//! `--recursive`) whose path holds a variable (`$X`, `${X}`), a command substitution (`$(...)`,
//! backticks), a glob (`*`, `?`, `[`), a brace expansion (`{a,b}`, `{1..3}`) or a `~` that bash
//! expands: leading (`~`, `~/x`, `~user/x`; Issue 788), or after the `=` or a later `:` of a
//! `NAME=` word (`a=~/x`, `a=b:~/x`; Issue 879). Claude Code's own check stops such a command on a
//! permission prompt, and the worker waits there until the prompt is refused; a refusal by this
//! hook comes before that check and tells the worker what to do instead (line S-21).
//!
//! An option word that may expand to `-r` (Issue 846: `$FLAGS`, `-$F`, `{-r,-f}`, or an unquoted
//! expansion that word splitting may cut into a word of its own, before `--`) makes the rm
//! possibly recursive: it is refused when another of its words expands as a path.
//!
//! It reads only the command's own words (Issue 1097, Issue 697 option D): the shared reader
//! `words` cuts the command into simple commands, with the commands of every substitution the
//! shell runs among them, and never reads a heredoc body (but an unquoted one's substitutions)
//! or the inside of a quoted word (but the substitutions in double quotes). So the argument of
//! `bash -c` (`sh -c`, `zsh -c`, `dash -c`, also after find's `-exec`) and a quoted `eval` body
//! are text, not commands; such an rm is left to Claude Code's own check. An `rm` counts only
//! where a command starts: after assignments, after the wrappers and reserved words in
//! `SKIPPED` (an unquoted `eval` among them, so its words are read, with eval's
//! backslash-newline pairs taken out of the arguments of its program; Issue 1400), after `xargs`
//! and its options, or after find's `-exec`. A path that `rm` reads from elsewhere (`xargs rm -rf` with
//! no path, a `find -delete`) is not seen, and is passed by the person's decision on Issue 788:
//! the sandbox limits where it can write. A command the reader cannot cut is refused only when
//! it names `rm`. The string of `env -S` (`--split-string`) is env's own arguments, not a shell
//! body: beside the command's words, it is read as GNU env splits it, its `${NAME}` as
//! expanding (Issue 852); a string it cannot cut is refused only when it names `rm`.
//!
//! A program word that expands (`${E:-rm}`, `$CMD`, `"${E}"`, a substitution, a glob or a brace
//! expansion; also one a walk passes over as a wrapper, `$P/env`, and one env expands in an `-S`
//! string) may be rm or any wrapper of it (Issue 1383), whose option grammar the hook cannot
//! know. So no grammar is read: beside the reading above, such a command is refused when a token
//! of its arguments (cut at blanks, inside quoted strings too, two ways: at every backslash
//! escape, as env's `\_` and `\c` end a token, and as eval reads it: a backslash-newline pair
//! taken out (`-\<newline>rf`, Issue 1396), backslashes taken out (`-\rf`) and the shell's
//! operators ending a word (`-rf>/dev/null`)) is rm's recursive
//! option and an argument expands, by the shell or as env's `${NAME}`. Ordinary commands whose
//! program word expands pass (`${PAGER:-less} "$f"`, `"$TMPDIR/run.sh" "$A" "$B"`), by the
//! person's decision on Issue 852: so a recursive option that itself expands
//! (`$CMD $FLAGS "$X"`), or one carried in the program word's own value (`$P/rm "$X"` with
//! `P='rm -rf '`, a lone `$CMD`), is not seen. A program that is not rm, given a recursive
//! option token and an expanding word (`$TOOL -r "$X"`, `$GREP -- -r "$F"`), is refused.

use super::Refusal;
use super::words;
use serde_json::Value;

/// The line this hook holds.
const LINE: crate::lines::Id = crate::lines::S_21;

/// What the refusal tells the worker to do instead.
const INSTEAD: &str =
    "remove what you made by literal paths, or leave it and say so in your report";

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
    /// The word has an open tilde prefix that holds no quoted character: an unquoted `~` at its
    /// start, or right after the `=` or a later `:` of an assignment-shaped word (Issue 879).
    tilde: bool,
    /// A tilde prefix of the word was closed by an unquoted `/` (or `:` in an assignment-shaped
    /// word's value): it expands.
    tilde_done: bool,
    /// 0 for a word the shell cut; for a word of an `env -S` string, how deep that string was
    /// read (1 for a string among the shell's words). It ends a find clause only when it is no
    /// deeper than the find's own word: a `;` an env splits inside a clause is that clause's
    /// argument.
    level: usize,
    /// The word holds an unquoted parameter, substitution, glob or brace expansion: the shell
    /// may cut it into several words.
    splits: bool,
    /// A quote or escape has stood in the word.
    quoted: bool,
    /// The word's `NAME=` or `NAME+=`, all unquoted, has been read: bash reads it as an
    /// assignment also as a command's argument.
    value: bool,
    /// Where in `text` a tilde prefix may start besides the word's first character: right after
    /// the `=` of `value`, or right after a later unquoted `:`.
    tilde_at: Option<usize>,
    /// Once expanded, the word may give a word that starts with `-`: it starts with a parameter
    /// or a substitution (also in double quotes) or a brace expansion, or it holds an unquoted
    /// one anywhere, whose value the shell splits into words.
    lead: bool,
    /// The word holds an unquoted ANSI-C quote `$'...'`, which this reader does not decode: it
    /// counts as expanding, as a possible option and as a possible rm name (Issue 852).
    ansi: bool,
    /// The word holds a parameter or a substitution (unquoted or in double quotes), an unquoted
    /// glob or a brace expansion: as a program word it may name any program, rm or a wrapper
    /// (Issue 1383). A tilde prefix alone leaves the basename literal and does not count.
    opaque: bool,
}

impl Word {
    /// The word written as `raw` (one word the reader cut; a substitution stands in it as
    /// `$(…)` or a backtick pair), read character by character as the shell expands it.
    fn read(raw: &str) -> Word {
        let chars: Vec<char> = raw.chars().collect();
        let mut w = Word::default();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            match c {
                '\\' => {
                    w.quoted();
                    if let Some(&n) = chars.get(i + 1) {
                        w.text.push(n);
                    }
                    i += 2;
                }
                '\'' => {
                    w.quoted();
                    let close = (i + 1..chars.len())
                        .find(|&j| chars[j] == '\'')
                        .unwrap_or(chars.len());
                    w.text.extend(&chars[i + 1..close]);
                    i = close + 1;
                }
                '"' => {
                    w.quoted();
                    i += 1;
                    while i < chars.len() && chars[i] != '"' {
                        match chars[i] {
                            '\\' if i + 1 < chars.len() => {
                                let n = chars[i + 1];
                                if !matches!(n, '$' | '`' | '"' | '\\' | '\n') {
                                    w.text.push('\\');
                                }
                                if n != '\n' {
                                    w.text.push(n);
                                }
                                i += 2;
                            }
                            '$' | '`' => {
                                let next = expansion(&chars, i);
                                w.lead |= w.text.is_empty() && (next > i + 1 || chars[i] == '`');
                                w.expands |= next > i + 1 || chars[i] == '`';
                                w.opaque |= next > i + 1 || chars[i] == '`';
                                // `"$@"` and `"${a[@]}"` give a word for each element, and any
                                // but the first may start with `-` (`"x$@"`).
                                let e: String = chars[i..next].iter().collect();
                                let many = multiword(&e);
                                w.splits |= many;
                                w.lead |= many;
                                w.inner_ansi(&e);
                                w.text.extend(&chars[i..next]);
                                i = next;
                            }
                            d => {
                                w.text.push(d);
                                i += 1;
                            }
                        }
                    }
                    i += 1;
                }
                '$' | '`' => {
                    let next = expansion(&chars, i);
                    if c == '$' && chars.get(i + 1) == Some(&'\'') {
                        w.ansi = true;
                        w.lead = true;
                        w.expands = true;
                    }
                    w.lead |= next > i + 1 || c == '`';
                    w.splits |= next > i + 1 || c == '`';
                    w.expands |= next > i + 1 || c == '`';
                    w.opaque |= next > i + 1 || c == '`';
                    w.inner_ansi(&chars[i..next].iter().collect::<String>());
                    w.text.extend(&chars[i..next]);
                    i = next;
                }
                '*' | '?' | '[' => {
                    w.expands = true;
                    w.splits = true;
                    w.opaque = true;
                    w.text.push(c);
                    i += 1;
                }
                _ => {
                    w.plain(c, i == 0);
                    i += 1;
                }
            }
        }
        w.raw = raw.to_string();
        let braces = w.braces();
        if w.tilde || w.tilde_done || !braces.is_empty() {
            w.expands = true;
        }
        w.lead |= braces.first() == Some(&0);
        w.splits |= !braces.is_empty();
        w.opaque |= !braces.is_empty();
        w
    }

    /// An ANSI-C quote inside the parameter expansion `e` (`${E:-$'env'}`) counts as one of the
    /// word's own.
    fn inner_ansi(&mut self, e: &str) {
        if e.starts_with("${") && e.contains("$'") {
            self.ansi = true;
            self.lead = true;
        }
    }

    /// A quoted or escaped character joins the word: a tilde prefix holding it stays literal.
    fn quoted(&mut self) {
        self.tilde = false;
        self.quoted = true;
        self.tilde_at = None;
    }

    /// An unquoted character `c` that is no other kind of expansion joins the word; `first` when
    /// it is the word's first character as written.
    fn plain(&mut self, c: char, first: bool) {
        let mut opens = false;
        match c {
            '~' if first || self.tilde_at == Some(self.text.len()) => self.tilde = true,
            '/' if self.tilde => {
                self.tilde = false;
                self.tilde_done = true;
                self.expands = true;
            }
            ':' if self.value => {
                if self.tilde {
                    self.tilde = false;
                    self.tilde_done = true;
                    self.expands = true;
                }
                opens = true;
            }
            '=' if !self.value
                && !self.quoted
                && self.plain.len() == self.text.chars().count()
                && name(self.text.strip_suffix('+').unwrap_or(&self.text)) =>
            {
                self.value = true;
                opens = true;
            }
            _ => {}
        }
        self.plain.push(self.text.len());
        self.text.push(c);
        if opens {
            self.tilde_at = Some(self.text.len());
        }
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

/// Whether the expansion `e`, in double quotes, may give a word for each element: it holds `$@`,
/// or a `${...}` body holds `@` anywhere (`"${@}"`, `"${@:1}"`, `"${a[@]}"`, `"${v:-$@}"`). The
/// text is not read further: a length (`"${#a[@]}"`), a transformation (`"${v@Q}"`) or a literal
/// `@` in a default counts too, a false refusal accepted where quoting inside a parameter's body
/// cannot be read for sure.
fn multiword(e: &str) -> bool {
    e.contains("$@") || e.find("${").is_some_and(|k| e[k..].contains('@'))
}

/// Whether `text` is a shell name: a letter or `_`, then letters, digits and `_`.
fn name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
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

/// Words that may stand before the command's name and are passed over.
const SKIPPED: &[&str] = &[
    "!", "{", "}", "then", "do", "else", "elif", "if", "while", "until", "time", "command", "exec",
    "builtin", "nohup", "nice", "sudo", "doas", "env", "eval",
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
    let Ok(simple) = words::simple_commands(&command) else {
        // Also an rm as an env -S string may spell it (Issue 852): such a command is refused
        // when rm is a word of it in any of those spellings.
        if may_name_rm(&command) {
            return Err(Refusal::new(
                LINE,
                command.clone(),
                format!(
                    "the command cannot be read as the shell cuts it, and it names rm; {INSTEAD}"
                ),
            ));
        }
        return Ok(());
    };
    for c in &simple {
        let c: Vec<Word> = c.iter().map(|w| Word::read(&w.raw)).collect();
        // An ANSI-C quote, which this reader does not decode, may hide the program where a
        // command starts (`$'\x72m' -rf "$X"`, `env $'-S...'`), or an option of a wrapper before
        // its program (`env --$'split-string=...'`): such a command is one the hook cannot read
        // (Issue 852). An ANSI-C quote among a program's arguments is a literal word.
        let raw: Vec<&str> = c.iter().map(|w| w.raw.as_str()).collect();
        let raw = raw.join(" ");
        if hides(&c, |w| w.ansi) {
            return Err(Refusal::new(
                LINE,
                raw,
                format!(
                    "the command cannot be read as the shell cuts it, and it names rm; {INSTEAD}"
                ),
            ));
        }
        // The command's own words, then each reading of an `env -S` string beside them (Issue
        // 852): the first that shows the act is refused.
        let mut readings = Vec::new();
        let mut uncut = Vec::new();
        env_readings(&c, 0, &mut readings, &mut uncut);
        for r in std::iter::once(&c).chain(&readings) {
            if let Some((rm, word)) = expanding_rm(r) {
                return Err(Refusal::new(
                    LINE,
                    rm,
                    format!("a recursive rm whose path holds a variable, a command substitution, a glob, a brace expansion or a ~ can delete more than you made, and stops on a permission prompt; {INSTEAD}"),
                )
                .at(word));
            }
            // Issue 1383: a program word that expands may be rm or a wrapper of it.
            if let Some((shown, word)) = opaque_program(r) {
                return Err(Refusal::new(
                    LINE,
                    shown,
                    format!("a program word the shell expands may be rm or a wrapper of it, and with rm's recursive option and a word that expands it can delete more than you made; write the program's name literally, or {INSTEAD}"),
                )
                .at(word));
            }
        }
        if let Some(Uncut(text, _)) = uncut
            .into_iter()
            .find(|Uncut(t, always)| *always || may_name_rm(t))
        {
            return Err(Refusal::new(
                LINE,
                text,
                format!(
                    "the command cannot be read as the shell cuts it, and it names rm; {INSTEAD}"
                ),
            ));
        }
    }
    Ok(())
}

/// Whether a word of `c` for which `unknown` holds stands where it may hide what runs: where a
/// command starts, or after a wrapper and before the program the wrapper runs (one of its options
/// or their values). Among a program's arguments such a word is only an argument. It asks with
/// today's reading of wrapper options, and with every reading of their bundles (Issue 1393)
/// path by path: a start one reading finds does not end the span another reading passes over.
fn hides(c: &[Word], unknown: impl Fn(&Word) -> bool) -> bool {
    let mut wrappers = Vec::new();
    let found = starts_walk(c, &mut wrappers, &mut Covered::default(), false);
    let today = (0..c.len()).any(|j| {
        unknown(&c[j])
            && (found.iter().any(|(s, _)| *s == j)
                || wrappers
                    .iter()
                    .any(|&k| k < j && !found.iter().any(|(s, _)| (k..j).contains(s))))
    });
    let mut covered = Covered::default();
    let found = starts_walk(c, &mut Vec::new(), &mut covered, true);
    today
        || (0..c.len()).any(|j| {
            unknown(&c[j])
                && (found.iter().any(|(s, _)| *s == j)
                    || covered.words.contains(&j)
                    || covered
                        .tails
                        .iter()
                        .any(|&t| t <= j && !found.iter().any(|(s, _)| (t..j).contains(s))))
        })
}

/// The words the readings of a walk pass over after a wrapper, path by path (see `walk`).
#[derive(Default)]
struct Covered {
    /// Each word some reading passes over after a wrapper and before the name it reaches.
    words: Vec<usize>,
    /// Where the quoted body of an eval stands: the words from there on are passed over up to
    /// the next command start, as today's reading has it.
    tails: Vec<usize>,
}

/// An `env -S` string this hook cannot cut as env does, or env strings nested too deep: the
/// text it could not read.
/// The second field: refused whatever the text names.
struct Uncut(String, bool);

/// How deep `env -S` strings are read inside each other.
const ENV_DEPTH: usize = 8;

/// The readings of command `c` through each `env` that a walk to a command start passes over as
/// a wrapper, added to `out`: the words before that env, then the program env runs with its
/// arguments as env's own option grammar finds it, the words of an `-S` (`--split-string`)
/// string among them as env splits them. Each reading is read again for an env -S inside it. A string
/// that cannot be cut goes to `uncut`, and the other readings are still made.
fn env_readings(c: &[Word], depth: usize, out: &mut Vec<Vec<Word>>, uncut: &mut Vec<Uncut>) {
    let mut wrappers = Vec::new();
    starts_walk(c, &mut wrappers, &mut Covered::default(), true);
    for k in wrappers {
        if basename(&c[k].text) != "env" {
            continue;
        }
        let program = match env_program(&c[k + 1..], depth + 1) {
            Ok(Some(program)) => program,
            Ok(None) => continue,
            Err(e) => {
                uncut.push(e);
                continue;
            }
        };
        if depth >= ENV_DEPTH {
            let shown: Vec<&str> = c.iter().map(|w| w.raw.as_str()).collect();
            uncut.push(Uncut(shown.join(" "), false));
            continue;
        }
        let mut reading = c[..k].to_vec();
        reading.extend(program);
        env_readings(&reading, depth + 1, out, uncut);
        out.push(reading);
    }
}

/// The program word of env and the words after it, walking env's arguments `args` as GNU env's
/// getopt does (the first word that is no option ends the options, then assignments), with each
/// `-S` string put in its place as env splits it; `None` when env runs no program.
fn env_program(args: &[Word], level: usize) -> Result<Option<Vec<Word>>, Uncut> {
    // env's whole argv as written: a string the hook cannot read is judged with it, since the
    // rm may stand outside the string.
    let whole: Vec<&str> = args.iter().map(|w| w.raw.as_str()).collect();
    let whole = whole.join(" ");
    let ansi = args.iter().any(|w| w.ansi);
    // A word in env's option place whose expansion may decide env's options: an option word
    // that may start with `-` (`env "${S:--S}" 'rm ...'`, `env -S '${OPT}'`), or the value of
    // `-u` or `-C` that the shell may split (`env -u $OPT ...`, `OPT='FOO -S'`) or env may drop
    // (`-u ${V}`). One that env expands is refused whatever the argv names; one the shell
    // expands, when the argv may name rm.
    let unread = |w: &Word, value: bool| {
        let unsure = if value || w.level > 0 {
            w.level > 0 || w.splits
        } else if let Some(o) = w.text.strip_prefix('-') {
            // An expansion among the option letters or in a long option's name may give any
            // option; one in the value glued to `-u`, `-C`, `-S` or `--name=` only by splitting.
            let name = match o.strip_prefix('-') {
                Some(long) => long.split('=').next().unwrap_or(long),
                None => o.find(['u', 'C', 'S']).map_or(o, |k| &o[..k]),
            };
            name.contains(['$', '`']) || w.splits
        } else {
            w.lead
        };
        let refused = w.level > 0 || may_name_rm(&whole);
        (w.expands && unsure && refused).then(|| Uncut(whole.clone(), w.level > 0))
    };
    let mut args = args.to_vec();
    let mut i = 0;
    while let Some(w) = args.get(i) {
        let t = w.text.clone();
        // An assignment ends env's options.
        if assignment(w) {
            break;
        }
        if let Some(e) = unread(w, false) {
            return Err(e);
        }
        if t == "--" {
            i += 1;
            break;
        }
        // A lone `-` is no option to getopt: it ends the options.
        if t == "-" {
            break;
        }
        // The string an `-S` here takes: the rest of this word, or the next word.
        let mut string: Option<(String, bool, usize)> = None;
        if let Some(long) = t.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            };
            let prefix = |full: &str| !name.is_empty() && full.starts_with(name);
            if prefix("split-string") {
                string = match value {
                    Some(v) => Some((v.to_string(), w.expands, 1)),
                    None => args.get(i + 1).map(|n| (n.text.clone(), n.expands, 2)),
                };
                if string.is_none() {
                    return Ok(None);
                }
            } else if value.is_none() && (prefix("unset") || prefix("chdir")) {
                if let Some(e) = args.get(i + 1).and_then(|v| unread(v, true)) {
                    return Err(e);
                }
                i += 2;
                continue;
            } else {
                i += 1;
                continue;
            }
        } else if t.starts_with('-') {
            let letters: Vec<char> = t.chars().skip(1).collect();
            let mut skip = 1;
            for (at, ch) in letters.iter().enumerate() {
                let rest: String = letters[at + 1..].iter().collect();
                match ch {
                    'u' | 'C' => {
                        if rest.is_empty() {
                            if let Some(e) = args.get(i + 1).and_then(|v| unread(v, true)) {
                                return Err(e);
                            }
                            skip = 2;
                        }
                        break;
                    }
                    'S' => {
                        string = if rest.is_empty() {
                            args.get(i + 1).map(|n| (n.text.clone(), n.expands, 2))
                        } else {
                            Some((rest, w.expands, 1))
                        };
                        if string.is_none() {
                            return Ok(None);
                        }
                        break;
                    }
                    _ => {}
                }
            }
            if string.is_none() {
                i += skip;
                continue;
            }
        } else {
            break;
        }
        if let Some((text, outer, taken)) = string {
            let unread = || {
                Uncut(
                    unbraced(&format!("{} {whole}", text.replace("\\_", " "))),
                    false,
                )
            };
            // An ANSI-C quote in env's argv is not decoded here: the string cannot be read.
            if ansi {
                return Err(unread());
            }
            let Ok(pieces) = env_string(&text, outer, level) else {
                return Err(unread());
            };
            args.splice(i..(i + taken).min(args.len()), pieces);
        }
    }
    // After the options, env takes one lone `-` as `-i`.
    if args.get(i).is_some_and(|w| w.text == "-") {
        i += 1;
    }
    while args.get(i).is_some_and(|w| w.text.contains('=')) {
        i += 1;
    }
    // A reading also with no split: env's own option grammar (`--un FOO`, `-iu FOO`) finds a
    // program the shell-level walk may miss.
    let program = args.split_off(i);
    if program.is_empty() {
        return Ok(None);
    }
    // A word env expands where a command starts or a wrapper reads its options (`${CMD} -rf`,
    // `nice ${CMD} -rf`, `sudo ${U} rm`) may be rm or anything, and one that is empty leaves the
    // next word in its place: the argv is one the hook cannot read, whatever it names.
    if hides(&program, |w| w.level > 0 && w.expands) {
        return Err(Uncut(whole, true));
    }
    // A string split here that names rm and runs a nested env or a find, which this reader does
    // not follow to the end: refused as one the hook cannot read (a false refusal is accepted
    // there, a miss is not).
    let shown = unbraced(&whole.replace("\\_", " "));
    if program.iter().any(|w| w.level == level) && names_rm(&shown) && unmodelled(&program) {
        return Err(Uncut(shown, false));
    }
    Ok(Some(program))
}

/// `text` with every `${...}` left out: the name env may make of it when the variables are empty.
fn unbraced(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find("${") {
        out.push_str(&rest[..open]);
        match rest[open..].find('}') {
            Some(close) => rest = &rest[open + close + 1..],
            None => {
                rest = &rest[open..];
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether the program env runs, `c`, holds a form this reader does not follow to the end: a
/// nested env passed over as a wrapper, or a find where a command starts.
fn unmodelled(c: &[Word]) -> bool {
    let mut wrappers = Vec::new();
    let found = starts_walk(c, &mut wrappers, &mut Covered::default(), true);
    wrappers.iter().any(|&k| basename(&c[k].text) == "env")
        || found
            .iter()
            .any(|(s, _)| c.get(*s).is_some_and(|w| basename(&w.text) == "find"))
}

/// The words of an `env -S` string as GNU env (coreutils 9.4) splits it: blanks separate;
/// `'...'` is literal but for `\'` and `\\`; outside single quotes the escapes `\' \" \\ \# \$`
/// and `\n \t \f \v \r` are their characters, `\_` is a blank in double quotes and separates
/// outside them, `\c` ends the string outside double quotes, and `${NAME}` is env's variable;
/// `#` at a word's start begins a comment. Every other form env refuses, running nothing, and
/// so is `Uncut` here. A word expands when it holds a `${NAME}`, or when `outer`: the string
/// word itself held an expansion of the shell's, whose place among the words is not known.
fn env_string(s: &str, outer: bool, level: usize) -> Result<Vec<Word>, Uncut> {
    // The text kept for `names_rm`, with env's word separator `\_` as a blank.
    let lost = || Uncut(unbraced(&s.replace("\\_", " ")), false);
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    // The word so far: its text, and whether it holds a `${NAME}`.
    let mut cur: Option<(String, bool)> = None;
    let end = |out: &mut Vec<Word>, cur: &mut Option<(String, bool)>| {
        if let Some((text, expands)) = cur.take() {
            // Issue 846's mark: the word may start with `-` once expanded, when it starts with
            // env's `${NAME}` (in or out of double quotes; env splits no value), or when the
            // shell expanded something in the string at a place not known.
            let lead = outer || (expands && text.starts_with("${"));
            out.push(Word {
                raw: text.clone(),
                text,
                expands: expands || outer,
                level,
                lead,
                ..Word::default()
            });
        }
    };
    // The character an escape `\e` stands for, outside single quotes.
    let escape = |e: char| match e {
        '\'' | '"' | '\\' | '#' | '$' => Some(e),
        'n' => Some('\n'),
        't' => Some('\t'),
        'f' => Some('\u{c}'),
        'v' => Some('\u{b}'),
        'r' => Some('\r'),
        _ => None,
    };
    // `${NAME}` at `c[i]`, a `$`: the index after it.
    let variable = |i: usize| -> Option<usize> {
        if c.get(i + 1) != Some(&'{') {
            return None;
        }
        let mut j = i + 2;
        if !c
            .get(j)
            .is_some_and(|f| f.is_ascii_alphabetic() || *f == '_')
        {
            return None;
        }
        while c
            .get(j)
            .is_some_and(|f| f.is_ascii_alphanumeric() || *f == '_')
        {
            j += 1;
        }
        (c.get(j) == Some(&'}')).then_some(j + 1)
    };
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' => {
                end(&mut out, &mut cur);
                i += 1;
            }
            '#' if cur.is_none() => break,
            '\'' => {
                let w = cur.get_or_insert_with(Default::default);
                i += 1;
                loop {
                    match c.get(i) {
                        None => return Err(lost()),
                        Some('\'') => break,
                        Some('\\') if matches!(c.get(i + 1), Some('\'' | '\\')) => {
                            w.0.push(c[i + 1]);
                            i += 2;
                        }
                        Some(&x) => {
                            w.0.push(x);
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            '"' => {
                cur.get_or_insert_with(Default::default);
                i += 1;
                loop {
                    let w = cur.as_mut().ok_or_else(lost)?;
                    match c.get(i) {
                        None => return Err(lost()),
                        Some('"') => break,
                        Some('\\') => {
                            let e = *c.get(i + 1).ok_or_else(lost)?;
                            let ch = if e == '_' {
                                ' '
                            } else {
                                escape(e).ok_or_else(lost)?
                            };
                            w.0.push(ch);
                            i += 2;
                        }
                        Some('$') => {
                            let next = variable(i).ok_or_else(lost)?;
                            w.0.extend(&c[i..next]);
                            w.1 = true;
                            i = next;
                        }
                        Some(&x) => {
                            w.0.push(x);
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            '\\' => {
                let e = *c.get(i + 1).ok_or_else(lost)?;
                i += 2;
                match e {
                    '_' => end(&mut out, &mut cur),
                    'c' => break,
                    _ => {
                        let w = cur.get_or_insert_with(Default::default);
                        w.0.push(escape(e).ok_or_else(lost)?);
                    }
                }
            }
            '$' => {
                let next = variable(i).ok_or_else(lost)?;
                let w = cur.get_or_insert_with(Default::default);
                w.0.extend(&c[i..next]);
                w.1 = true;
                i = next;
            }
            x => {
                cur.get_or_insert_with(Default::default).0.push(x);
                i += 1;
            }
        }
    }
    end(&mut out, &mut cur);
    Ok(out)
}

/// Whether `text` holds a token whose name is `rm`: the text cut at blanks and the shell's
/// operators once line continuations are gone, each piece read with its quotes and backslashes
/// taken out (`r\m`, `"r"m`, `r\<newline>m`).
fn names_rm(text: &str) -> bool {
    text.replace("\\\n", "")
        .split(|c: char| c.is_whitespace() || "`;|&()<>".contains(c))
        .map(|t| t.replace(['\\', '\'', '"'], ""))
        .any(|t| basename(&t) == "rm")
}

/// Whether `text`, which the hook could not read, may name rm: `names_rm`, `spells_rm`, or an
/// ANSI-C quote `$'...'`, which the hook does not decode (`$'\x72m'`).
fn may_name_rm(text: &str) -> bool {
    names_rm(text) || spells_rm(text) || text.contains("$'")
}

/// Whether `text`, which the reader could not cut, holds rm as a word once env's `\_` is a
/// blank, `${...}` are left out (`r${E}m`), quotes and backslashes are taken out, and the text
/// is split at every character that is no letter, digit or `_` (`--split-string=rm`, `/bin/rm`);
/// the value glued to a short `-S` counts as a word too (`-S'rm`, `-iSrm`). It refuses more
/// than `names_rm` (a mere mention of rm beside an unread heredoc), on purpose: a form the
/// hook cannot read falls to the refusing side.
fn spells_rm(text: &str) -> bool {
    let plain =
        unbraced(&text.replace("\\\n", "").replace("\\_", " ")).replace(['\\', '\'', '"'], "");
    let names = |t: &str| {
        t.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|p| p == "rm")
    };
    plain.split_whitespace().any(|w| {
        let glued = w
            .strip_prefix('-')
            .filter(|r| !r.starts_with('-'))
            .and_then(|r| r.find('S').map(|k| &r[k + 1..]));
        names(w) || glued.is_some_and(names)
    })
}

/// The index after the expansion that starts at `chars[i]` (`$` or a backtick); `i + 1` for a
/// `$` the shell keeps as it is.
fn expansion(chars: &[char], i: usize) -> usize {
    if chars[i] == '`' {
        let mut j = i + 1;
        while j < chars.len() && chars[j] != '`' {
            j += if chars[j] == '\\' { 2 } else { 1 };
        }
        return (j + 1).min(chars.len());
    }
    match chars.get(i + 1) {
        Some('(') => (closing(chars, i + 2, '(', ')') + 1).min(chars.len()),
        Some('{') => (closing(chars, i + 2, '{', '}') + 1).min(chars.len()),
        Some(&n) if n.is_ascii_alphanumeric() || "_@*#?$!-".contains(n) => {
            let mut j = i + 2;
            if n.is_ascii_alphabetic() || n == '_' {
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
            }
            j
        }
        _ => i + 1,
    }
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

/// The indexes of the command's name in `c`, from `from`: past assignments, the words of
/// `SKIPPED` with their options, and `xargs` with its options. It notes in `wrappers` the index
/// of each word it passes over as a wrapper (a word of `SKIPPED` or `xargs`), not its options
/// or their values.
///
/// An option word of a wrapper is passed over, with the next word as its value when the whole
/// word is in `valued`. With `bundles`, each such word is also read, beside that reading, as a
/// short-option bundle (Issue 1393, see `bundle`), and the walk follows both readings wrapper by
/// wrapper: it returns every name either reaches. The first is the name of the walk without
/// `bundles`, which returns that one alone.
///
/// It notes in `covered` each word that some reading passes over after a wrapper and before the
/// name it reaches (the wrapper's options, their values, and assignments and wrappers after it),
/// read path by path, so that a name one reading finds never ends another reading's span; and
/// where an eval's quoted body stands.
fn walk(
    c: &[Word],
    from: usize,
    wrappers: &mut Vec<usize>,
    covered: &mut Covered,
    bundles: bool,
) -> Vec<usize> {
    // A state: the word the walk stands at, the wrapper whose options it reads there (none where
    // a command may start), and whether a wrapper was passed on the way. Today's reading is
    // pushed last, so it is followed first.
    let mut stack: Vec<(usize, Option<usize>, bool)> = vec![(from, None, false)];
    let mut seen = Vec::new();
    let mut found = Vec::new();
    let cover = |j: usize, covered: &mut Covered| {
        if j < c.len() && !covered.words.contains(&j) {
            covered.words.push(j);
        }
    };
    while let Some(state) = stack.pop() {
        if seen.contains(&state) {
            continue;
        }
        seen.push(state);
        let (i, wrapper, after) = state;
        let Some(k) = wrapper else {
            match c.get(i) {
                Some(w) if assignment(w) => {
                    if after {
                        cover(i, covered);
                    }
                    stack.push((i + 1, None, after));
                }
                Some(w) if SKIPPED.contains(&basename(&w.text)) || basename(&w.text) == "xargs" => {
                    if after {
                        cover(i, covered);
                    }
                    if !wrappers.contains(&i) {
                        wrappers.push(i);
                    }
                    stack.push((i + 1, Some(i), true));
                }
                _ => {
                    if !found.contains(&i) {
                        found.push(i);
                    }
                }
            }
            continue;
        };
        let base = basename(&c[k].text);
        match c.get(i) {
            Some(o) if o.text.starts_with('-') && o.text.len() > 1 => {
                let listed = valued(base).contains(&o.text.as_str());
                let next = if listed { i + 2 } else { i + 1 };
                let read = i + bundle(base, &o.text, c.get(i + 1));
                for j in i..next.max(if bundles { read } else { next }) {
                    cover(j, covered);
                }
                if bundles && !o.text.starts_with("--") && read != next {
                    stack.push((read, Some(k), true));
                }
                stack.push((next, Some(k), true));
            }
            Some(o) if base == "env" && assignment(o) => {
                cover(i, covered);
                stack.push((i + 1, Some(k), true));
            }
            // A word holding a blank after eval is a quoted body, which eval cuts again: it
            // names no program here (`eval "echo /bin/rm" -rf $X` does not run rm).
            Some(o) if base == "eval" && o.text.chars().any(char::is_whitespace) => {
                if !covered.tails.contains(&i) {
                    covered.tails.push(i);
                }
                if !found.contains(&c.len()) {
                    found.push(c.len());
                }
            }
            _ => stack.push((i, None, true)),
        }
    }
    found
}

/// The short options of a wrapper that take a value, as the wrapper's getopt string has them: the
/// letters whose value is required, then those whose value is optional (taken only from the rest
/// of their own word). sudo 1.9, doas (OpenBSD), GNU env (coreutils 9.4), GNU xargs (findutils
/// 4.9), nice, GNU time and bash's exec. env's `-S` ends the bundle but its string is not passed
/// over here: `env_readings` reads it, and the plain reading takes it for the program.
fn takes_value(wrapper: &str) -> (&'static str, &'static str) {
    match wrapper {
        // sudo's `-h` is optional in its getopt string, but sudo takes a following word that is
        // not an option as the host (`sudo -h host cmd`); see `bundle`.
        "sudo" => ("aCcDghpRrTtUu", ""),
        "doas" => ("aCu", ""),
        "env" => ("Cu", "S"),
        "xargs" => ("aEILnsPd", "eil"),
        "nice" => ("n", ""),
        "time" => ("fo", ""),
        "exec" => ("a", ""),
        _ => ("", ""),
    }
}

/// How many words a wrapper's option word `text` takes, itself included, read as getopt reads a
/// short-option bundle: the first letter that takes a value (`takes_value`) takes the rest of the
/// word as its value, or the next word when it ends the word and its value is required (`sudo -nu
/// root`). sudo's `-h` takes the next word only when it is not an option. A word starting `--` is
/// a long option and takes one.
fn bundle(base: &str, text: &str, next: Option<&Word>) -> usize {
    let Some(letters) = text.strip_prefix('-').filter(|l| !l.starts_with('-')) else {
        return 1;
    };
    let (required, optional) = takes_value(base);
    for (at, letter) in letters.char_indices() {
        if optional.contains(letter) {
            return 1;
        }
        if required.contains(letter) {
            let host = base == "sudo" && letter == 'h';
            return if letters[at + letter.len_utf8()..].is_empty()
                && !(host && next.is_none_or(|w| w.text.starts_with('-')))
            {
                2
            } else {
                1
            };
        }
    }
    1
}

/// Where the commands of `c` start, and whether each is a find clause, which a `;` or `+` word
/// ends: the command's name, and the name after every `-exec`, `-execdir`, `-ok` and `-okdir` word
/// of a find. Any such word may start a clause (Issue 856): the hook does not know every
/// predicate's operands (GNU find's `-D`, bfs's `-xattrname`), so neither an operand nor a
/// clause's own word is passed over.
fn starts(c: &[Word]) -> Vec<(usize, bool)> {
    starts_walk(c, &mut Vec::new(), &mut Covered::default(), true)
}

/// `starts`, noting in `wrappers` each wrapper word its walks pass over and in `covered` each
/// word a reading passes over after a wrapper (see `walk`, which reads bundles of wrapper options
/// beside today's reading when `bundles` holds). The first start is the command's name as
/// today's reading finds it.
fn starts_walk(
    c: &[Word],
    wrappers: &mut Vec<usize>,
    covered: &mut Covered,
    bundles: bool,
) -> Vec<(usize, bool)> {
    let mut found: Vec<(usize, bool)> = walk(c, 0, wrappers, covered, bundles)
        .into_iter()
        .map(|s| (s, false))
        .collect();
    let names: Vec<usize> = found.iter().map(|(s, _)| *s).collect();
    for first in names {
        if c.get(first).is_some_and(|w| basename(&w.text) == "find") {
            for (j, w) in c.iter().enumerate().skip(first + 1) {
                if matches!(w.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    for s in walk(c, j + 1, wrappers, covered, bundles) {
                        if !found.contains(&(s, true)) {
                            found.push((s, true));
                        }
                    }
                }
            }
        }
    }
    found
}

/// Whether word `j` of `c` ends a find clause of a find whose word is at `level`: a `;`, or a
/// `+` right after `{}`; neither expanding, nor split by an env deeper than the find.
fn clause_end(c: &[Word], j: usize, level: usize) -> bool {
    let w = &c[j];
    !w.expands
        && w.level <= level
        && (w.text == ";"
            || (w.text == "+"
                && j > 0
                && c[j - 1].text == "{}"
                && !c[j - 1].expands
                && c[j - 1].level <= level))
}

/// The recursive rm of command `c` whose path expands, if there is one: the rm as written, and
/// the path that expands.
///
/// An rm that a literal eval runs has its arguments also read with eval's backslash-newline
/// pairs taken out and cut at blanks (Issue 1400), a reading that may only add a recursive
/// option: an eval wrapper in the command's own walk runs every word after it (`eval rm ...`,
/// `eval find . -exec rm ...`), and one in a find clause's walk runs the words up to that
/// clause's end.
fn expanding_rm(c: &[Word]) -> Option<(String, String)> {
    let mut wrappers = Vec::new();
    let found = starts_walk(c, &mut wrappers, &mut Covered::default(), true);
    let mut own = Vec::new();
    walk(c, 0, &mut own, &mut Covered::default(), true);
    let level = found
        .first()
        .and_then(|(f, _)| c.get(*f))
        .map_or(0, |w| w.level);
    for (s, clause) in found {
        let Some(name) = c.get(s) else { continue };
        if basename(&name.text) != "rm" && !name.ansi {
            continue;
        }
        let eval = wrappers.iter().any(|&k| {
            k < s
                && basename(&c[k].text) == "eval"
                && (own.contains(&k) || !(k + 1..s).any(|j| clause_end(c, j, level)))
        });
        let mut recursive = false;
        let mut options = true;
        let mut expanding = None;
        let mut option = Vec::new();
        let mut paths = Vec::new();
        let mut end = c.len();
        for (j, w) in c.iter().enumerate().skip(s + 1) {
            if clause && clause_end(c, j, level) {
                end = j;
                break;
            }
            // The joined reading only adds a recursive option, cut at blanks and at the shell's
            // operators as eval cuts it (`--rec\<newline>ursive>/dev/null`), its quotes taken out,
            // as `opaque_program` cuts: it never ends the options (a joined `--` may stand inside a
            // quote that eval reads across words), so it passes nothing the word as the shell cut
            // it refuses.
            if options
                && eval
                && let joined = line_joined(&w.text)
                && joined != w.text
            {
                let cut = joined
                    .replace(|c: char| "`;|&()<>".contains(c), " ")
                    .replace(['\'', '"'], "");
                recursive |= cut.split_whitespace().any(|t| {
                    if t.starts_with("--") {
                        t.len() >= 3 && "--recursive".starts_with(t)
                    } else {
                        t.len() > 1 && t.starts_with('-') && t[1..].contains(['r', 'R'])
                    }
                });
            }
            if options && w.text == "--" {
                options = false;
            } else if options && w.text.starts_with("--") {
                // GNU rm takes any prefix of `--recursive` from `--r` on (no other long option
                // of rm starts with `r`).
                recursive |= w.text.len() >= 3 && "--recursive".starts_with(w.text.as_str());
                if w.expands {
                    option.push(j);
                }
            } else if options && w.text.starts_with('-') && w.text.len() > 1 {
                recursive |= w.text[1..].chars().any(|ch| ch == 'r' || ch == 'R');
                if w.expands {
                    option.push(j);
                }
            } else if w.expands {
                if options && w.lead {
                    option.push(j);
                }
                paths.push(j);
                if expanding.is_none() {
                    expanding = Some(w.raw.clone());
                }
            }
        }
        // Issue 846: an option word that expands may be `-r`; with another word that expands
        // as a path, the rm is refused as a recursive one.
        if !recursive && let Some(&p) = paths.iter().find(|&&p| option.iter().any(|&o| o != p)) {
            expanding = Some(c[p].raw.clone());
            recursive = true;
        }
        if recursive && let Some(path) = expanding {
            let shown: Vec<&str> = c[s..end].iter().map(|w| w.raw.as_str()).collect();
            return Some((shown.join(" "), path));
        }
    }
    None
}

/// Whether `w`, standing where a program word is looked for, may name any program: a word the
/// shell expands (`opaque`), or a word of an `env -S` string that env expands (`${NAME}`).
fn opaque_word(w: &Word) -> bool {
    w.opaque || (w.level > 0 && w.expands)
}

/// Whether the token `t` is rm's recursive option: a short bundle of rm's own option letters
/// holding `r` or `R` (`-rf`, `-fR`), or a prefix of `--recursive` from `--r` on.
fn recursive_text(t: &str) -> bool {
    if t.starts_with("--") {
        return t.len() >= 3 && "--recursive".starts_with(t);
    }
    t.strip_prefix('-').is_some_and(|o| {
        !o.is_empty() && o.chars().all(|ch| "dfiIrRv".contains(ch)) && o.contains(['r', 'R'])
    })
}

/// Every opaque word that a walk to a command start tests as the program word (the start
/// itself, or a word it passes over as a wrapper), with whether it stands in a find clause: the
/// command's own walk and the walk after each `-exec`-like word of a find, as in `starts_walk`,
/// with every reading of wrapper bundles (Issue 1393).
fn opaque_starts(c: &[Word]) -> Vec<(usize, bool)> {
    let mut out = Vec::new();
    let tested = |from: usize, clause: bool, out: &mut Vec<(usize, bool)>| {
        let mut wrappers = Vec::new();
        let found = walk(c, from, &mut wrappers, &mut Covered::default(), true);
        for k in wrappers.into_iter().chain(found.iter().copied()) {
            if c.get(k).is_some_and(opaque_word) && !out.contains(&(k, clause)) {
                out.push((k, clause));
            }
        }
        found
    };
    for first in tested(0, false, &mut out) {
        if c.get(first).is_some_and(|w| basename(&w.text) == "find") {
            for (j, w) in c.iter().enumerate().skip(first + 1) {
                if matches!(w.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    tested(j + 1, true, &mut out);
                }
            }
        }
    }
    out
}

/// `text` with every backslash escape (a backslash and the character after it) read as a blank:
/// a splitter that may run may end a token there (env's `\_` separates, `\c` ends its string).
fn escapes_cut(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            chars.next();
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// `text` with each backslash-newline pair whose backslash is not itself escaped taken out, as
/// eval's parser does before it cuts words (Issue 1396): `-\<newline>rf` is `-rf`, while
/// `\\<newline>` keeps its escaped backslash and its newline.
fn line_joined(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\n') => {}
                Some(n) => {
                    out.push('\\');
                    out.push(n);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Issue 1383: the command of `c` whose program word expands and may be rm or a wrapper of it,
/// if there is one: the command as written from that word, and the word. No wrapper's or env's
/// grammar is read, since an expanding word may be any of them: the command is refused when a
/// token of its arguments is rm's recursive option (each argument cut at blanks, inside quoted
/// strings too, its quotes taken out, and either at every backslash escape or with a
/// backslash-newline pair and then backslashes taken out and at the shell's operators) and an
/// argument expands, by
/// the shell or as env's `${NAME}`.
fn opaque_program(c: &[Word]) -> Option<(String, String)> {
    let level = starts(c)
        .first()
        .and_then(|(f, _)| c.get(*f))
        .map_or(0, |w| w.level);
    for (s, clause) in opaque_starts(c) {
        let end = if clause {
            (s + 1..c.len())
                .find(|&j| clause_end(c, j, level))
                .unwrap_or(c.len())
        } else {
            c.len()
        };
        let words = &c[s + 1..end];
        // Two cuts, since the program may be env (an escape ends a token: `\c`, `\_`) or a shell
        // such as eval (a backslash-newline pair goes: `-\<newline>rf` is `-rf`; a backslash
        // goes and its character stays: `-\rf` is `-rf`; its operators end a word:
        // `-rf>/dev/null` gives `-rf`).
        let shell = |t: &str| {
            line_joined(t)
                .replace('\\', "")
                .replace(|c: char| "`;|&()<>".contains(c), " ")
        };
        let recursive = words.iter().any(|w| {
            [escapes_cut(&w.text), shell(&w.text)].iter().any(|cut| {
                cut.split_whitespace()
                    .any(|t| recursive_text(&t.replace(['\'', '"'], "")))
            })
        });
        let expanding = words.iter().any(|w| w.expands || w.text.contains("${"));
        if recursive && expanding {
            let shown: Vec<&str> = c[s..end].iter().map(|w| w.raw.as_str()).collect();
            return Some((shown.join(" "), c[s].raw.clone()));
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
            "eval rm -rf $X",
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
            // Issue 1097: quoted bodies are text, and a word with a blank names no program.
            "bash -c 'rm -rf $X'",
            "eval \"rm -rf \\$X\"",
            "eval \"echo /bin/rm\" -rf \"$X\"",
        ] {
            assert!(!refused(c), "{c:?} refused");
        }
    }

    /// A program path holding a blank is still rm outside eval, and a lost parse names rm also
    /// through quotes and backslashes (Issue 1097).
    #[test]
    fn a_spaced_rm_path_and_an_escaped_rm_in_a_lost_parse_are_refused() {
        for c in [
            "\"/tmp/my tools/rm\" -rf \"$X\"",
            "r\\m -rf \"$X\"; cat <<$EOF\ntext\n$EOF",
            "\"r\"m -rf \"$X\"; cat <<$EOF\ntext\n$EOF",
            "r\\\nm -rf \"$X\"; cat <<$EOF\ntext\n$EOF",
        ] {
            assert!(refused(c), "{c:?} passed");
        }
        for c in ["cat <<$EOF\ntext\n$EOF", "eval \"rm -rf\" \"$X\""] {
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
            ("bash -c -e 'rm -rf \"$X\"'", false),
            ("printf '%s\\n' -exec rm -rf \"$X\"", false),
            // Issue 792; a shell body is text since Issue 1097.
            ("find . -exec sh -c 'rm -rf \"$X\"' sh {} \\;", false),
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
            ("bash -c \"rm -rf '$TMPDIR/build'\"", false),
            ("eval \"rm -rf '$X'\"", false),
            ("bash -c \"rm -rf '/tmp/a'\"", false),
            ("cat <<$X\nhello\n$X\nrm -rf \"$Y\"", true),
            // A parse the reader loses, naming rm (Issue 1097).
            ("cat <<$X\nrm -rf \"$Y\"\n$X", true),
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
            (
                "find . -printf -exec -exec sh -c 'rm -rf \"$X\"' \\;",
                false,
            ),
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
            // Issue 792 with 788: an unquoted eval's own words expand; a quoted body is text
            // (Issue 1097).
            ("eval rm -rf \\'{a,b}\\'", true),
            ("bash -c \"rm -rf '/tmp/p/'\"{a,b}", false),
            ("eval rm -rf \\'\\{a,b}\\'", false),
            ("eval rm -rf ~\\'/x\\'", false),
            ("eval \"rm -rf '\"{a,b}\"'; true\"", false),
            ("eval \"rm -rf '/tmp/a'; echo \"{a,b}", false),
        ]
        .into_iter()
        .filter(|(c, want)| refused(c) != *want)
        .map(|(c, _)| c)
        .collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }
}
