//! The code a Bash line carries, read by `makiba hook merge-gate` after its reading of the line's
//! own commands: this reading only adds refusals.
//!
//! It looks for two things in a text: the API's host, and gh together with the word merge. It
//! knows no language. Code that holds one is refused when the line runs it, whatever the code does
//! with it. Code is an interpreter's words, its here-document or here-string, what a pipe or a file
//! of the line may bring it, and a file the line writes and may then run or import. Where this
//! reading cannot tell whether a text is run, it refuses.
//!
//! What passes: a program that only reads or prints text (`text_only`), git in its text forms, gh
//! (whose own words `merge_gate` judges), a script already on disk with the host among its
//! arguments, and a file written beside commands that cannot run it: beside any other program only
//! a file that is a document by its name (`DOCUMENTS`).
//!
//! Outside it: what a script or program on disk does; what code takes from disk through grep or
//! git while its own words hold neither thing; sed's own commands that run or write; which of
//! several interpreters an input belongs to when it stands before a script's name; the host, the
//! word merge or a file's name put together from parts; the variable of a loop and an earlier
//! call's environment; a renamed program; for gh in code, an alias and a subcommand or a path the
//! code computes. This stops mistakes, not an adversary.

use super::{TEXT, merge_word, program};
use crate::hooks::{shell, words};

const CLIENTS: &[&str] = &["curl", "wget", "http", "https", "xh"];

/// Known by name only to tell their script on disk from code of the line; one that is not here is
/// a program like any other, and refused with the host.
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "python", "node", "perl", "ruby",
];

/// Builtins that run nothing, and the words that end a compound command, beside `TEXT`.
const BUILTINS: &[&str] = &[
    ":", "[[", "break", "continue", "declare", "done", "esac", "exit", "export", "fi", "local",
    "read", "return", "set", "shift", "unset", "wait", "}",
];

/// git's subcommands that keep, print or search a text given them.
const GIT_TEXT: &[&str] = &["add", "commit", "diff", "grep", "log", "show", "tag"];
/// Others that run nothing their words name.
const GIT_PLAIN: &[&str] = &[
    "branch",
    "checkout",
    "push",
    "restore",
    "rev-parse",
    "status",
    "switch",
    "worktree",
];

/// The endings of a file that nothing runs or imports unless it is named.
const DOCUMENTS: &[&str] = &[".md", ".txt", ".log", ".patch", ".diff"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Reads or prints what it is given.
    Text,
    Client,
    /// A file it is told to run, by its first word or as the program itself.
    Script,
    /// An interpreter with code among its words, or an option this reading does not know.
    Inline,
    /// An interpreter that reads its code from standard input.
    Stdin,
    Other,
}

fn re(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("pattern")
}

fn names_host(text: &str) -> bool {
    text.to_lowercase().contains("api.github.com")
}

/// What `text` holds that no code of the line may, if anything.
fn held(text: &str) -> Option<&'static str> {
    if names_host(text) {
        return Some("may make a request to the GitHub API");
    }
    let gh = re(r"(?i)(^|[^a-z0-9_.-])gh(\.exe)?([^a-z0-9_-]|$)");
    (gh.is_match(text) && merge_word(text)).then_some("names gh and merge")
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn interpreter(word: &str) -> bool {
    let p = program(word);
    INTERPRETERS.contains(&p.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'))
}

/// Whether the path `prog` is a program in a `bin` folder of the system, of a package manager or of
/// a tool's hidden folder (`~/.cargo/bin`): one read as its bare name, not as a script on disk.
fn installed(prog: &str) -> bool {
    re(r"^(/usr|/usr/local|/opt/.+|/snap|/nix/.+)?/s?bin/[^/]+$|(^|/)\.\w[\w.-]*/bin/[^/]+$")
        .is_match(prog)
}

/// What the command `ws` (its program first) does with a text it is given.
fn kind(ws: &[String]) -> Kind {
    let Some((prog, args)) = ws.split_first() else {
        return Kind::Text;
    };
    let p = program(prog);
    let first = args.first().map_or("", String::as_str);
    // Standard input by a path, or the output of a substitution.
    let stream = first.starts_with("/dev/") || first.starts_with("/proc/") || first.contains('…');
    if interpreter(prog) {
        return if args.iter().all(|a| a.starts_with('-')) {
            Kind::Stdin
        } else if stream || first.starts_with(['-', '+']) {
            Kind::Inline
        } else {
            Kind::Script
        };
    }
    let sources = matches!(p.as_str(), "." | "source");
    if CLIENTS.contains(&p.as_str()) {
        Kind::Client
    } else if text_only(&p, args) {
        Kind::Text
    } else if sources && stream {
        Kind::Stdin
    } else if sources
        || (prog.contains('/') && !prog.contains([' ', '\n', '…']) && !installed(prog))
    {
        Kind::Script
    } else {
        Kind::Other
    }
}

/// Whether the program `p` with `args` only reads, keeps or prints them. An option that names the
/// host may be a program to run, except where options are text or patterns.
fn text_only(p: &str, args: &[String]) -> bool {
    let option = || {
        args.iter()
            .any(|a| a.starts_with(['-', '+']) && names_host(a))
    };
    match p {
        "git" => git_text(args),
        "less" | "more" => false,
        "rg" => !args.iter().any(|a| a.starts_with("--pre")),
        "gh" | "echo" | "printf" | "grep" | "egrep" | "fgrep" | "zgrep" => true,
        _ => (TEXT.contains(&p) || BUILTINS.contains(&p)) && !option(),
    }
}

/// `git [-C <folder>] [--no-pager] <subcommand> ...` with a subcommand of the lists; with the host
/// one of `GIT_TEXT`, and in an option only where the option takes a text.
fn git_text(args: &[String]) -> bool {
    let mut i = 0;
    while let Some(n) = args.get(i).and_then(|a| match a.as_str() {
        "-C" => Some(2),
        "--no-pager" => Some(1),
        _ => None,
    }) {
        i += n;
    }
    let sub = args.get(i).map_or("status", String::as_str);
    if !args.iter().any(|a| names_host(a)) {
        return GIT_TEXT.contains(&sub) || GIT_PLAIN.contains(&sub);
    }
    let text = re(r"^(-[a-z]*m|--message=|--grep=|-S|-G|-e)");
    GIT_TEXT.contains(&sub)
        && args
            .iter()
            .filter(|a| names_host(a))
            .all(|a| !a.starts_with('-') || text.is_match(a))
}

/// The kind of the command that holds a here-document or here-string, by the words before it.
fn owner_kind(owner: &[String]) -> Kind {
    let at = owner.iter().take_while(|w| w.contains('=')).count();
    let ws = &owner[at..];
    if ws.is_empty() {
        return Kind::Other;
    }
    match kind(ws) {
        // Behind a wrapper (`timeout 30 python3 -`).
        Kind::Other => ws
            .iter()
            .position(|w| interpreter(w))
            .map_or(Kind::Other, |i| kind(&ws[i..])),
        k => k,
    }
}

/// The names of the files the commands `cmds` write by their own arguments.
fn written_by(cmds: &[(Kind, Vec<String>, String)]) -> Vec<String> {
    let output = re("^-[a-zA-Z]*o");
    let mut files = Vec::new();
    for ws in cmds.iter().map(|(_, ws, _)| ws).filter(|ws| !ws.is_empty()) {
        let mut paths = ws[1..].iter().filter(|a| !a.starts_with('-'));
        match program(&ws[0]).as_str() {
            "tee" | "cp" | "mv" | "ln" | "uniq" => files.extend(paths.cloned()),
            "sed" if ws.iter().any(|a| a.starts_with("-i")) => {
                files.extend(paths.next_back().cloned())
            }
            // `-o f`, `-of`, also behind other letters.
            "sort" if ws.iter().any(|a| output.is_match(a)) => {
                files.extend(paths.cloned());
                files.extend(ws.iter().map(|a| output.replace(a, "").into_owned()));
            }
            _ => {}
        }
        let long = ws.iter().filter_map(|a| a.strip_prefix("--output="));
        files.extend(long.map(String::from));
    }
    files
}

/// Why the line is refused for the code it carries, or `None`.
pub(super) fn refused(line: &str) -> Option<String> {
    held(line)?;
    // A `<<` in an arithmetic is a shift, which the word reader takes for a here-document's.
    let sum = re(r#"\$?\(\([^()'"`$\\;\n]*\)\)"#);
    let line = &sum.replace_all(line, "0").into_owned();
    let (Ok(cmds), Ok((redirs, bodies)), Ok(simple)) = (
        words::commands_both_ways(line),
        words::redirections(line),
        words::simple_commands(line),
    ) else {
        return held(line).map(|what| format!("the line cannot be cut into words, and {what}"));
    };
    let assigned: Vec<String> = words::assignment_words(&simple)
        .into_iter()
        .map(|w| w.value)
        .collect();
    // Each command: its kind, its words, and all of it as one text, its assignments too.
    let values = |ws: &[words::Word]| ws.iter().map(|w| w.value.clone()).collect::<Vec<_>>();
    // The commands that read their code from standard input, in the reading that finds the most:
    // the two readings differ in how they expand a variable, and one may fail.
    let readers = [words::commands_as_before(line), words::commands(line)]
        .iter()
        .flatten()
        .map(|cmds| {
            let read = cmds
                .iter()
                .filter(|c| kind(&values(&c.words)) == Kind::Stdin);
            read.count()
        })
        .max()
        .unwrap_or(0);
    let cmds: Vec<(Kind, Vec<String>, String)> = cmds
        .iter()
        .map(|c| {
            let ws = values(&c.words);
            let own = [values(&c.assigns), ws.clone()].concat().join(" ");
            (kind(&ws), ws, own)
        })
        .collect();

    // What the line gives a program on standard input, its here-documents and here-strings, and
    // whether the text is all there: the shell expands nothing in it.
    let bare = bodies
        .iter()
        .fold(line.replace("||", ""), |l, b| l.replace(&b.body, ""));
    let expands = re(r"(^|[^<])<<-?[ \t]*\w").is_match(&bare);
    let expanded = |r: &words::Redirect| shell::expand(&r.target.value, &assigned);
    let strings = redirs.iter().filter(|r| r.op == "<<<").map(|r| {
        let raw = r.target.raw.as_str();
        let whole = re(r"^'[^']*'$").is_match(raw) || !raw.contains(['$', '`']);
        (owner_kind(&r.owner), expanded(r), whole)
    });
    let given: Vec<(Kind, String, bool)> = bodies
        .iter()
        .map(|b| {
            let whole = !expands || !b.body.contains(['$', '`']);
            (owner_kind(&b.owner), b.body.clone(), whole)
        })
        .chain(strings)
        .collect();

    // Code that holds it where the line shows it.
    for (k, ws, own) in &cmds {
        let what = match k {
            Kind::Inline | Kind::Stdin | Kind::Other => held(own),
            Kind::Client if names_host(own) => held(own),
            _ => None,
        };
        if let Some(what) = what {
            return Some(format!("{} {what}", shown(ws)));
        }
    }
    for (k, text, _) in &given {
        if !matches!(k, Kind::Text | Kind::Script)
            && let Some(what) = held(text)
        {
            return Some(format!("code on standard input {what}"));
        }
    }

    // What a text of the line that may go on holds: one that is written, printed or assigned. The
    // words of git and grep reach other programs only in what they find on disk, so they count
    // where that would surely run (`any`), and grep's also where a client may be fed (`found`).
    let holds = |but: fn(&str) -> bool| {
        let printed = cmds
            .iter()
            .filter(|(k, ws, _)| *k == Kind::Text && ws.first().is_some_and(|p| !but(&program(p))))
            .map(|(_, _, own)| own);
        given
            .iter()
            .map(|(_, text, _)| text)
            .chain(&assigned)
            .chain(printed)
            .find_map(|text| held(text))
    };
    let any = holds(|_| false);
    any?;
    let found = holds(|p| p == "git");
    let said = holds(|p| p == "git" || p == "rg" || p.ends_with("grep"));

    // The files the line writes, compared by their names without the folder.
    // A redirection to a variable counts with each value the line gives it.
    let targets = |r: &words::Redirect| {
        let each = assigned.iter().map(|a| {
            let first = shell::expand(&r.target.value, std::slice::from_ref(a));
            shell::expand(&first, &assigned)
        });
        each.chain([expanded(r)]).collect::<Vec<_>>()
    };
    let mut files = written_by(&cmds);
    files.extend(
        redirs
            .iter()
            .filter(|r| r.op.contains('>'))
            .flat_map(targets)
            .filter(|f| !f.starts_with("/dev/") && !f.chars().all(|c| c.is_ascii_digit())),
    );
    files.retain(|f| !name_of(f).is_empty());
    let document = |f: &String| DOCUMENTS.iter().any(|d| f.to_lowercase().ends_with(d));
    let code = !files.iter().all(document);
    let written = |f: &str| files.iter().any(|w| name_of(w) == name_of(f));
    let names_written = |text: &str| files.iter().any(|f| text.contains(name_of(f)));

    // Whether a pipe, a substituted file, a file of the line or a variable may bring it to a
    // program: `|` is looked for in the text without the here-documents, quoted or not.
    let fed = ["|", "<(", ">("].iter().any(|c| bare.contains(c))
        || assigned.iter().any(|a| held(a).is_some())
        || redirs
            .iter()
            .any(|r| r.op == "<" && targets(r).iter().any(|f| written(f)))
        || given
            .iter()
            .any(|(k, _, whole)| !whole && !matches!(k, Kind::Text | Kind::Script));

    // An interpreter with no whole here-document of its own reads what this reading does not see.
    // One on another descriptor (`3<<`), or a second one of the same command, is not its input.
    let other = re(r"(^|[\s;&|()])0*[1-9][0-9]*<<|<<[^|;&\n]*[^|;&\n<]<<");
    let whole = |(k, _, whole): &&(Kind, String, bool)| *k == Kind::Stdin && *whole;
    let unquoted = re(r#"'[^']*'|"[^"]*""#).replace_all(&bare, "q");
    let own_input = given.iter().filter(whole).count() >= readers
        && !other.is_match(&unquoted)
        && !assigned.iter().any(|a| held(a).is_some());

    let variable = re(r"^\$\{?\w+\}?$");
    // The options of a shell that take the next word as their value.
    let valued = re(r"^([-+][a-zA-Z]*[oO]|--(rcfile|init-file|emulate))$");
    for (k, ws, own) in &cmds {
        // A shell's check of the syntax runs nothing.
        let checks = ws
            .get(1)
            .is_some_and(|a| a == "-n" && program(&ws[0]).ends_with("sh"));
        // `…` stands for the output of a substitution; a word that is a variable alone is one the
        // line gives no value this reading knows.
        let filled = own.contains('…') || ws.iter().any(|w| variable.is_match(w));
        // The script: the first argument of an interpreter or `source`, else the program itself.
        let script = || {
            let named = interpreter(&ws[0]) || !ws[0].contains('/');
            written(&ws[0]) || named && ws.get(1).is_some_and(|f| written(f))
        };
        // The script of an interpreter behind a runner (`uv run bash a.txt`).
        let behind = || {
            let mut rest = ws.iter().skip_while(|w| !interpreter(w));
            let shell = rest.next().is_some_and(|w| program(w).ends_with("sh"));
            while let Some(w) = rest.next() {
                if shell && valued.is_match(w) {
                    rest.next();
                } else if !w.starts_with(['-', '+']) {
                    return written(w);
                }
            }
            false
        };
        let what = match k {
            Kind::Text => None,
            _ if checks && interpreter(&ws[0]) => None,
            Kind::Script if script() => any,
            Kind::Other if behind() => any,
            Kind::Stdin if !own_input => any,
            Kind::Stdin if given.iter().any(|(g, t, _)| g == k && names_written(t)) => any,
            Kind::Inline if filled || names_written(own) => any,
            Kind::Client if fed || filled || names_written(own) => found,
            Kind::Inline | Kind::Other if fed || filled || code => said,
            Kind::Script | Kind::Stdin if code => said,
            _ => None,
        };
        if let Some(what) = what {
            return Some(format!(
                "{} may run a text of the line that {what}",
                shown(ws)
            ));
        }
    }
    None
}

/// The program of a command, as a refusal names it.
fn shown(ws: &[String]) -> String {
    let p = program(ws.first().map_or("", String::as_str));
    match p.contains(char::is_whitespace) || names_host(&p) {
        true => "a program".into(),
        false => p,
    }
}

#[cfg(test)]
mod tests {
    use crate::hooks::merge_gate::parse;

    /// `@U` is a call's address, `@C` a curl of it, `@P` Python that requests it, and `@M` the
    /// word merge, kept out of this file's own command lines.
    fn line(form: &str) -> String {
        const U: &str = "https://api.github.com/repos/o/r/pulls/7";
        form.replace("@P", "import urllib.request as r\nr.urlopen(\"@U\")")
            .replace("@C", "curl -s @U")
            .replace("@U", U)
            .replace("@M", "mer\x67e")
    }

    fn refused(forms: &[&str]) {
        let passed: Vec<_> = forms.iter().filter(|f| parse(&line(f)).is_ok()).collect();
        assert!(passed.is_empty(), "not refused: {passed:#?}");
    }

    fn passes(forms: &[&str]) {
        let refused: Vec<_> = forms
            .iter()
            .filter_map(|f| parse(&line(f)).err().map(|why| (f, why)))
            .collect();
        assert!(refused.is_empty(), "refused: {refused:#?}");
    }

    #[test]
    fn a_client_is_refused_wherever_it_stands_on_the_line() {
        refused(&[
            "echo $(@C)",
            "X=\"$(@C)\"; echo $X",
            "echo $(( $(@C | wc -c) ))",
            "echo $((`@C` + 1))",
            "eval @C",
            "flock l @C",
            "find . -name x -exec @C ';'",
            "echo @U | xargs curl -s",
            "grep -oh 'https://api.github.com/[a-z/0-9]*' a.log | xargs curl -s",
            "echo 'url=@U' > a.txt; curl -K a.txt",
            "echo @U > a.txt; xargs curl -s < a.txt",
            "trap '@C' EXIT",
            "alias x='@C'; x",
        ]);
    }

    #[test]
    fn a_shells_code_is_refused() {
        refused(&[
            "bash -lc '@C'",
            "zsh -c '@C'",
            "bash -euo pipefail -c '@C'",
            "zsh -c \"bash -lc '@C'\"",
            "bash <<< '@C'",
            "bash <<< \"$(printf '@C')\"",
            "echo '@C' > a.txt; bash <<< \"$(cat a.txt)\"",
            "bash <(echo '@C')",
            "echo '@C' | bash",
            "echo '@C' | tee x.log | bash",
            "echo @U | sed 's/^/curl /' | sh",
            "echo '@C' | tee >(bash)",
            "{ echo 'set -e'; echo '@C'; } | bash",
            "jq -rn '\"@C\"' | bash",
            "grep -h '@C' commands.txt | bash",
            "git log -1 --format='@C' | bash",
            "echo @U | xargs -I{} sh -c 'curl {}'",
            "echo '@C'; bash",
        ]);
    }

    /// Standard input under its other names, and a here-document or here-string that is not it.
    #[test]
    fn a_shell_fed_by_a_pipe_is_refused_beside_another_input() {
        refused(&[
            "printf '@C' | bash /dev/stdin",
            "printf '@C' | bash /dev/fd/0",
            "printf '@C' | bash /proc/$$/fd/0",
            "printf '@C' | bash 3<<<unused",
            "printf '@C' | bash 3<<'EOF'\nunused\nEOF",
            "bash <<'EOF'\nls\nEOF\necho '@C' | bash",
            "bash <<< : <<< :; printf '@C' | bash",
            "bash <<< 'echo a; echo b' <<< :; printf '@C' | bash",
            "printf '@C' | source /dev/stdin",
            "printf '@C' | . /dev/fd/0",
        ]);
        passes(&[
            "echo @U; bash 0<<< :",
            "echo @U; bash <<< : ; bash <<< :",
            "git commit -m 'api.github.com, shift 3<<x'; python3 - <<'EOF'\nprint(1)\nEOF",
        ]);
    }

    /// A here-document or here-string the shell expands: what it becomes is not known.
    #[test]
    fn an_input_the_shell_fills_is_refused_beside_the_address() {
        refused(&[
            "u=@U; python3 - <<EOF\nimport urllib.request as r\nr.urlopen(\"$u\")\nEOF",
            "read -r u <<< @U; python3 - <<EOF\nimport urllib.request as r\nr.urlopen(\"$u\")\nEOF",
            "X=true; X='@C'; bash <<< \"$X\"",
            "read -r X <<< '@C'; bash <<< \"$X\"",
            "read -r X <<< '@C'; bash -s a <<< \"$X\"",
        ]);
        passes(&[
            "echo @U; python3 - <<'EOF'\nprint('$5')\nEOF",
            "echo @U; python3 - <<EOF\nprint(5)\nEOF",
            "echo @U; bash <<< 'echo $HOME'",
        ]);
    }

    #[test]
    fn code_of_another_language_is_refused() {
        refused(&[
            "python3 -c '@P'",
            "python3.12 -c '@P'",
            "uv run python -c '@P'",
            "python3 - <<'EOF'\n@P\nEOF",
            "timeout 30 python3 - <<'EOF'\n@P\nEOF",
            "X=$(python3 - <<'EOF'\n@P\nEOF\n); echo $X",
            "n=$((1<<2)); python3 - <<'EOF'\n@P\nEOF",
            "python3 <<< '@P'",
            "cat <<'EOF' | python3 -\n@P\nEOF",
            "python3 -m timeit '@P'",
            "python3 -c \"$(printf '@P')\"",
            "X=$(cat <<'EOF'\n@P\nEOF\n)\npython3 -c \"$X\"",
            "python3 -c 'import sys,urllib.request as r; r.urlopen(sys.argv[1])' @U",
            "U=@U python3 -c 'import os; print(os.environ[\"U\"])'",
            "export U=@U; python3 -c 'import os; print(os.environ[\"U\"])'",
            "export U=@U; python3 - <<'EOF'\nimport os\nprint(os.environ['U'])\nEOF",
            "python3 -c 'import pathlib; pathlib.os.system(\"@C\")'",
            "node -e 'fetch(\"@U\")'",
            "node <<'EOF'\nfetch('@U')\nEOF",
            "perl -e 'print `@C`'",
            "ruby -e 'puts `@C`'",
            "awk 'BEGIN{system(\"@C\")}'",
            "deno eval 'fetch(\"@U\")'",
            "/usr/bin/awk 'BEGIN{system(\"@C\")}'",
            "/opt/homebrew/bin/deno eval 'fetch(\"@U\")'",
            "~/.deno/bin/deno eval 'fetch(\"@U\")'",
        ]);
    }

    #[test]
    fn a_file_the_line_writes_and_runs_is_refused() {
        refused(&[
            "cat > $TMPDIR/a.sh <<'EOF'\n@C\nEOF\nbash $TMPDIR/a.sh",
            "cat > a.sh <<'EOF'\n@C\nEOF\nchmod +x a.sh && ./a.sh",
            "cat > a.sh <<'EOF'\n@C\nEOF\n. ./a.sh",
            "cat > a.sh <<'EOF'\n@C\nEOF\nbash < a.sh",
            "cat > a.sh <<'EOF'\n@C\nEOF\nbash -x a.sh",
            "cat > a.sh <<'EOF'\n@C\nEOF\nbash -c './a.sh'",
            "cat > a.txt <<'EOF'\n@C\nEOF\ncat a.txt | bash",
            "cat > a.md <<'EOF'\n@C\nEOF\nbash a.md",
            "printf '@C' > run.txt; bash -e run.txt <<< unused",
            "printf '@C' > run.txt; /bin/bash run.txt",
            "printf '@C' > run.txt; uv run bash run.txt",
            "printf '@C' > run.txt; uv run bash -e run.txt",
            "printf '@C' > run.txt; uv run bash -o pipefail run.txt",
            "printf '@C' > run.txt; uv run bash -euo pipefail run.txt",
            "printf '@C' > run.txt; uv run bash --rcfile x run.txt",
            "F=old.txt; F=run.txt; printf '@C' > \"$F\"; bash run.txt",
            "F=old.txt; F=run.txt; printf '@C' > run.txt; bash < \"$F\"",
            "F=$TMPDIR/a.sh; cat > \"$F\" <<'EOF'\n@C\nEOF\nbash \"$F\"",
            "( echo '@C' ) > a.sh; bash a.sh",
            "echo '@C' | tee a.sh; bash a.sh",
            "echo '@C' > a.sh; echo a.sh | xargs sh",
            "sed -i 's|x|@C|' a.sh; bash a.sh",
            "sort -o run.sh <<< '@C'; bash run.sh",
            "sort -uorun.sh <<< '@C'; bash run.sh",
            "sort --output=run.sh <<< '@C'; bash run.sh",
            "uniq - run.sh <<< '@C'; bash run.sh",
            "grep -h '@C' commands.txt > run.sh; bash run.sh",
            "printf 'a:\\n\\t@C\\n' > Makefile; make",
            "cat > a.py <<'EOF'\n@P\nEOF\npython3 a.py",
            "cat > a.py <<'EOF'\n@P\nEOF\npython3 -u a.py",
            "cat > a.py <<'EOF'\n@P\nEOF\npython3 -m a",
            "cat > a.py <<'EOF'\n@P\nEOF\nuv run a.py",
            "cat > a.py <<'EOF'\n@P\nEOF\ncp a.py b.py; python3 b.py",
            "mkdir -p t && cat > t/a.py <<'EOF'\n@P\nEOF\ncd t && python3 a.py",
            "cat > test_a.py <<'EOF'\n@P\nEOF\npytest test_a.py",
            "cat > a.pl <<'EOF'\n`@C`\nEOF\nperl -n a.pl x",
            "cat > a.txt <<'EOF'\n@P\nEOF\npython3 -c \"exec(open('a.txt').read())\"",
            "cat > a.md <<'EOF'\n@P\nEOF\npython3 - <<'EOF'\nexec(open('a.md').read())\nEOF",
        ]);
    }

    #[test]
    fn a_module_the_line_writes_is_refused_beside_python() {
        refused(&[
            "cat > m/__main__.py <<'EOF'\n@P\nEOF\npython3 -m m",
            "cat > m/__init__.py <<'EOF'\n@P\nEOF\npython3 -m m.x",
            "cat > json.py <<'EOF'\n@P\nEOF\npython3 -c 'import json'",
            "cat > helper.py <<'EOF'\n@P\nEOF\npython3 main.py",
            "cat > py_compile.py <<'EOF'\n@P\nEOF\npython3 -m py_compile x.py",
        ]);
    }

    #[test]
    fn a_text_programs_option_that_runs_a_program_is_refused() {
        refused(&[
            "less '+!@C' README.md",
            "sort --compress-program='@C' a",
            "rg --pre 'curl' api.github.com",
            "git submodule foreach '@C'",
            "git bisect run @C",
            "git rebase -x '@C' main",
            "git grep -O'@C' x",
            "git -c alias.x='!@C' x",
        ]);
    }

    #[test]
    fn gh_and_the_word_in_code_are_refused() {
        refused(&[
            "python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['gh','pr','@M','7'])\nEOF",
            "python3 - <<'EOF'\nimport os\nos.system('gh api -X PUT repos/o/r/pulls/7/@M')\nEOF",
            "cat > a.py <<'EOF'\nimport os\nos.system('gh pr @M 7')\nEOF\npython3 a.py",
            "cat > a.sh <<'EOF'\ngh pr @M 7\nEOF\nbash a.sh",
            "bash <<< 'gh pr @M 7'",
            "echo 'gh pr @M 7' | bash",
            "deno eval 'new Deno.Command(\"gh\", {args:[\"pr\",\"@M\",\"7\"]}).outputSync()'",
        ]);
    }

    #[test]
    fn gh_in_code_without_the_word_passes() {
        passes(&[
            "python3 -c \"import subprocess; subprocess.run(['gh','pr','view','7'])\"",
            "python3 - <<'EOF'\nimport os\nfor n in (1, 2):\n    os.system(f'gh pr view {n}')\nEOF",
            "cat > a.sh <<'EOF'\nfor n in 1 2; do gh pr view $n --json state; done\nEOF\nbash a.sh",
            "bash -c 'gh pr view 7; gh run list'",
            "gh pr view 7 --json mergedAt | python3 -c \"import json,sys; json.load(sys.stdin)\"",
        ]);
    }

    #[test]
    fn a_text_that_only_names_the_api_passes() {
        passes(&[
            "grep -rn 'api.github.com' src",
            "grep -n -eapi.github.com a.md",
            "rg 'curl .*api.github.com' docs",
            "git log --grep=api.github.com --oneline",
            "git log -S api.github.com --oneline | head -5",
            "git commit -m 'Refuse @C in a line'",
            "git commit -m \"Title\n\n@C is refused\"",
            "git -C d commit -m '@C is refused'",
            "sed -i 's/api.github.com/example.com/' a.md",
            "sed -n '/api.github.com/,/end/p' a.md",
            "jq -r '.[] | select(.url | contains(\"api.github.com\"))' a.json",
            "echo '@C'",
            "ls # api.github.com is refused",
            "gh api @U --jq .state",
        ]);
    }

    #[test]
    fn a_text_that_names_the_api_beside_other_commands_passes() {
        passes(&[
            "git commit -m 'Refuse api.github.com' && cargo test --lib | tail -5",
            "git commit -m 'Refuse api.github.com'; gh pr view 7 | python3 -c 'print(1)'",
            "grep -rn api.github.com src; cargo build | tail -3",
            "grep -rn api.github.com src; curl -s https://example.com/x",
            "grep -rhn api.github.com src | sort | uniq -c | sort -rn | head",
            "grep -rn api.github.com src | python3 -c 'import sys; print(len(sys.stdin.read()))'",
            "grep -rn api.github.com src | while read l; do echo \"$l\"; done",
            "for f in a b; do grep -n api.github.com $f; done",
            "if grep -q api.github.com a.md; then echo yes; fi",
            "echo 'reads api.github.com'; bash scripts/x.sh",
            "git commit -m 'Refuse gh pr @M'; cargo test --lib",
        ]);
    }

    #[test]
    fn a_document_beside_programs_that_do_not_run_it_passes() {
        passes(&[
            "cat > b.md <<'EOF'\n@C\nEOF",
            "cat > b.md <<'EOF'\n@C\nEOF\ncat b.md; wc -c b.md; gh issue view 7; cargo build",
            "cat > b.md <<'EOF'\n@C\nEOF\npython3 tools/check_language.py b.md",
            "cat > b.md <<'EOF'\n@C\nEOF\npython3 - <<'EOF'\nprint(1)\nEOF",
            "cat > b.md <<'EOF'\n| a | @C |\nEOF\npython3 -c 'print(1)'",
            "cat > b.md <<'EOF'\n@C\nEOF\ngit add b.md && git commit -m x && git push",
            "n=$((1<<2)); cat > b.md <<'EOF'\nit's @C\nEOF",
            "{ echo '# t'; echo '@C'; } > b.md; wc -l b.md",
            "cat > b.md <<'EOF'\nIt refuses gh pr @M.\nEOF\npython3 tools/check_language.py b.md",
        ]);
    }

    #[test]
    fn a_script_that_is_not_run_passes() {
        passes(&[
            "cat > a.py <<'EOF'\n@P\nEOF",
            "cat > a.py <<'EOF'\n@P\nEOF\ngit add a.py && git commit -m x && git push",
            "cat > a.sh <<'EOF'\n@C\nEOF\nbash -n a.sh",
        ]);
    }

    #[test]
    fn a_script_on_disk_given_the_address_passes() {
        passes(&[
            "python3 tools/x.py --url @U",
            "bash scripts/x.sh @U",
            "./scripts/x.sh @U",
            "bin/x @U",
            "../bin/x @U",
            "/usr/bin/grep -rn api.github.com src",
            "cat > b.md <<'EOF'\n@C\nEOF\nuv run python tools/x.py b.md",
            "cat > b.md <<'EOF'\n@C\nEOF\nuv run bash -o pipefail scripts/x.sh b.md",
            "python3 tools/x.py <<'EOF'\n@U\nEOF",
        ]);
    }

    /// Refused though harmless: this reading cannot tell them from code that makes the call. The
    /// way out is the Write tool for the text, or a call of its own.
    #[test]
    fn a_harmless_text_the_reading_cannot_tell_is_refused() {
        refused(&[
            // Code that only handles the text.
            "python3 -c \"print(open('a.md').read().count('api.github.com'))\"",
            "bash -c 'grep -c api.github.com a.md'",
            "python3 - <<'EOF'\nprint('gh pr @M is refused')\nEOF",
            // A program that is not listed.
            "awk '/api.github.com/ {print $1}' a.md",
            "stdbuf -oL grep api.github.com a.log",
            "mytool @U",
            // A file that is not a document by its name.
            "cat > a.py <<'EOF'\n@P\nEOF\ncargo build",
            "cat > a.json <<'EOF'\n{\"u\": \"@U\"}\nEOF\npython3 tools/x.py a.json",
            // A document beside code that names it, a written script, or a pipe.
            "cat > b.md <<'EOF'\n@C\nEOF\npython3 -c \"print(len(open('b.md').read()))\"",
            "cat > b.md <<'EOF'\n@C\nEOF\necho ls > e.sh; bash e.sh",
            "cat > b.md <<'EOF'\n@C\nEOF\nls | wc -l; python3 -c 'print(1)'",
            "echo @U; cargo test | tail",
            "gh api @U | python3 -c 'import json,sys; json.load(sys.stdin)'",
            // A line the shell cannot read either.
            "git commit -m \"it says @C",
        ]);
    }

    #[test]
    fn a_refusal_names_the_tools_that_make_the_call() {
        let why = parse(&line("python3 -c '@P'")).unwrap_err();
        for tool in ["issue", "pull", "job_log", "merge"] {
            assert!(why.contains(&format!("mcp__makiba__{tool}")), "{why}");
        }
    }
}
