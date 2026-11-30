//! `makiba hook deny-dangerous-git` (M4-3): a `PreToolUse` hook on Bash that refuses git commands
//! that destroy history or uncommitted work (inventory HK-2, line L-K3). Ported from
//! claude-org-ja's `.hooks/block-dangerous-git.sh` with the cases of its test:
//!
//! - `push` with a plain force flag; `--force-with-lease` to a protected branch or to a target
//!   that cannot be read (none, `HEAD`, a wildcard, `--all`, `--mirror`, `--tags`, a ref outside
//!   `refs/heads/`);
//! - `reset --hard`, `branch -D` (or `--delete --force`), `clean` with a force flag,
//!   `checkout --`, `restore` from a source onto the worktree, `tag -d`, `update-ref -d` or
//!   `--stdin`, `reflog expire` or `delete` of everything;
//! - every `stash` that changes something (only `list` and `show` pass);
//! - `add` of everything (`-A`, `--all`, `.`).
//!
//! The hook reads only the command's own words (Issue 1093, docs/design/text-hook-refusals.md
//! section 5.1): each git call of the line's commands (`words`), behind a wrapper, as the words of
//! an unquoted `eval` and in a substitution the shell runs. A heredoc's body, a quoted message,
//! printf text or pattern, and the argument of `bash -c`, `sh -c` or a quoted `eval` are not
//! read, and a word is not searched for other words. Each git call is read twice, with the known
//! variables expanded and as written, and refused when either reading refuses, so an expanded
//! value never clears a command. A command that cannot be cut into words is read as before: each
//! segment (see `shell`) with its variables expanded and its substitutions flattened.

use super::re::Re;
use super::shell;
use super::words;
use serde_json::Value;

const PROTECTED: &[&str] = &["main", "master", "develop", "production"];

const KNOWN: &str = " add am annotate apply archive bisect blame branch bundle cat-file check-attr check-ignore checkout cherry-pick clean clone column commit commit-tree config count-objects credential describe diff difftool fetch filter-branch filter-repo for-each-ref format-patch fsck gc grep hash-object help init interpret-trailers lfs log ls-files ls-remote ls-tree maintenance merge merge-base mergetool mv name-rev notes p4 patch-id prune pull push range-diff read-tree rebase reflog remote repack replace request-pull reset restore rev-list rev-parse revert rm send-email shortlog show show-branch sparse-checkout status stripspace submodule svn switch symbolic-ref tag update-index update-ref var verify-commit verify-tag whatchanged worktree write-tree ";

/// git's own commands that `KNOWN` leaves out: with `KNOWN`, the names an alias cannot take over.
const BUILTIN_MORE: &str = " version stash stage hook rerere cherry init-db show-ref mktag mktree merge-file merge-tree pack-refs pack-objects unpack-objects index-pack verify-pack checkout-index check-ref-format bugreport diagnose upload-pack receive-pack ";

fn has(flat: &str, pattern: &str) -> bool {
    Re::new(pattern).any_line(flat)
}

/// True when `flat` runs git's `sub`, as far as the words tell.
pub fn has_git_subcmd(flat: &str, sub: &str) -> bool {
    has(
        flat,
        &format!(r"(^|[[:space:]])git[[:space:]]+{sub}([[:space:]]|$)"),
    ) || has(
        flat,
        &format!(r"(^|[[:space:]])git[[:space:]].*[[:space:]]{sub}([[:space:]]|$)"),
    )
}

/// The words after `push` in `flat` that are not options: the remote, then the refspecs.
fn push_positional(flat: &str) -> Vec<&str> {
    let mut args = Vec::new();
    for line in flat.split('\n') {
        let mut found = false;
        for f in line.split_whitespace() {
            if found {
                args.push(f);
            } else if f == "push" {
                found = true;
            }
        }
    }
    args.into_iter().filter(|t| !t.starts_with('-')).collect()
}

/// True when a `--force-with-lease` push of `flat` may reach a protected or unreadable target.
fn push_target_requires_deny(flat: &str) -> bool {
    if has(flat, r"(^|[[:space:]])--(all|mirror|tags)([[:space:]=]|$)") {
        return true;
    }
    let positional = push_positional(flat);
    if positional.len() < 2 {
        return true;
    }
    for refspec in &positional[1..] {
        let refspec = refspec.strip_prefix('+').unwrap_or(refspec);
        if refspec.contains(['"', '\'', '$', '`']) || refspec == "tag" {
            return true;
        }
        let dst = refspec.rsplit(':').next().unwrap_or(refspec);
        if dst.is_empty() || dst.contains(['*', '?', '[']) || dst == "HEAD" || dst == "@" {
            return true;
        }
        let target = if let Some(t) = dst.strip_prefix("refs/heads/") {
            t
        } else if dst.starts_with("refs/") {
            return true;
        } else {
            dst
        };
        if PROTECTED.contains(&target) || target.starts_with("release/") {
            return true;
        }
    }
    false
}

/// For each git invocation of `flat` that runs `target`, the words after it; `__alias__` for an
/// alias definition that names it.
pub fn subcommand_args(flat: &str, target: &str) -> Vec<String> {
    let takes_value = |t: &str| {
        matches!(
            t,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--exec-path"
                | "--super-prefix"
                | "--config-env"
                | "--attr-source"
        )
    };
    let loose_eq =
        Re::new(r"^--(git-dir|work-tree|namespace|exec-path|super-prefix|config-env|attr-source)=");
    let alias = Re::new(r"^alias\.[^=]*=");
    let word = Re::new(r"^[a-z][a-z0-9-]*$");
    let gitpath = Re::new(r"[/\\]git(\.exe)?$");
    let mut out = Vec::new();
    for line in flat.split('\n') {
        let f: Vec<&str> = line.split_whitespace().collect();
        for w in &f {
            if alias.is_match(w) && w.contains(target) {
                out.push("__alias__".to_string());
            }
        }
        for i in 0..f.len() {
            let name = f[i].to_lowercase();
            if name != "git" && name != "git.exe" && !gitpath.is_match(&name) {
                continue;
            }
            let mut j = i + 1;
            let mut loose = false;
            while j < f.len() {
                if f[j].starts_with('-') {
                    if takes_value(f[j]) {
                        j += 1;
                        loose = true;
                    } else if loose_eq.is_match(f[j]) {
                        loose = true;
                    }
                    j += 1;
                    continue;
                }
                if !word.is_match(f[j]) {
                    j += 1;
                    continue;
                }
                if f[j] == target {
                    break;
                }
                if KNOWN.contains(&format!(" {} ", f[j])) && !loose {
                    j = f.len() + 1;
                    break;
                }
                j += 1;
            }
            if j < f.len() && f[j] == target {
                out.push(f[j + 1..].join(" "));
            }
        }
    }
    out
}

/// The line this hook holds.
const LINE: &str = "L-K3";

pub fn check(payload: &Value) -> Result<(), super::Refusal> {
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    if let Some((matched, why)) = shell::unreadable_at(&command) {
        return Err(super::Refusal::new(LINE, matched, why));
    }
    match check_line(&command, 0, &[]) {
        Ok(Ok(())) => Ok(()),
        Ok(Err((shown, why))) => Err(super::Refusal::new(LINE, shown, why)),
        Err(words::Lost) => check_text(&command),
    }
}

/// How deep an alias may stand for another alias's call before the hook stops reading.
const ALIAS_DEPTH: usize = 8;

/// The git calls of the command line `text`: `Err(Lost)` when it cannot be cut into words, else
/// the first refusal, with the command as written. Each call is read with the known variables
/// expanded and as written, since the expansion can read a value the shell would not give
/// (Issue 1126): a command either reading refuses is refused.
#[allow(clippy::type_complexity)]
fn check_line(
    text: &str,
    depth: usize,
    known: &[Alias],
) -> Result<Result<(), (String, String)>, words::Lost> {
    let expanded = words::commands(text)?;
    let written = words::commands_as_written(text)?;
    for c in expanded.iter().chain(&written) {
        for at in c.calls("git") {
            let f: Vec<String> = c.words[at..].iter().map(|w| w.value.clone()).collect();
            if let Err(why) = check_call(&f, depth, known) {
                return Ok(Err((c.shown(), why)));
            }
        }
    }
    Ok(Ok(()))
}

/// An alias's name and text.
type Alias = (String, String);

/// One git call of the command's own words, `f[0]` naming git (maybe by a path), under the
/// aliases `known` an outer call defined with `-c` (git passes them on to the git calls an alias
/// runs). Its subcommand is the first word after git's options and their values, and only that
/// subcommand's checks apply, so a word of a message is never read as a subcommand. Each word
/// stays one word: a blank inside it is read as `_`, so a message is never searched for flags.
/// The alias the call runs is read as the call it stands for, with the call's words after it;
/// every other alias the call defines (`-c alias.x=...`, `config alias.x ...`) is read alone. A
/// `-c` alias whose text names stash or add is refused as before (ported call 139). A subcommand
/// the reader cannot know (`$X`, `$(…)`) is looked for among all the call's words, as the text
/// reading did.
fn check_call(f: &[String], depth: usize, known: &[Alias]) -> Result<(), String> {
    if depth > ALIAS_DEPTH {
        return Err("an alias that stands for other aliases this deep cannot be read; run the command by its own name".into());
    }
    let flat = std::iter::once("git".to_string())
        .chain(f[1..].iter().map(|w| w.replace(char::is_whitespace, "_")))
        .collect::<Vec<_>>()
        .join(" ");
    let mut j = 1;
    // The aliases in force for this call: the outer ones, then this call's `-c` ones (a later
    // definition of a name wins, as in git).
    let mut all: Vec<Alias> = known.to_vec();
    // The aliases this call defines, `-c` or `config`.
    let mut defined: Vec<Alias> = Vec::new();
    while j < f.len() && f[j].starts_with('-') {
        let value = match f[j].as_str() {
            "-c" => f.get(j + 1).map(String::as_str),
            w => w.strip_prefix("-c"),
        };
        if let Some((n, t)) = value.and_then(alias_key).and_then(|d| d.split_once('=')) {
            all.push((n.to_lowercase(), t.to_string()));
            defined.push((n.to_lowercase(), t.to_string()));
        }
        j += if shell::git_takes_value(&f[j]) { 2 } else { 1 };
    }
    let Some(sub) = f.get(j) else {
        return Ok(());
    };
    let by_c = defined.len();
    if sub == "config"
        && let Some(k) = f[j + 1..].iter().position(|w| alias_key(w).is_some())
    {
        let name = alias_key(&f[j + 1 + k]).unwrap_or_default().to_lowercase();
        defined.push((name, f[j + 2 + k..].join(" ")));
    }
    // git runs its own command of a name before an alias of that name.
    let run = all
        .iter()
        .rposition(|(n, _)| *n == sub.to_lowercase())
        .filter(|_| {
            let w = format!(" {sub} ");
            !KNOWN.contains(&w) && !BUILTIN_MORE.contains(&w)
        });
    if let Some(r) = run {
        check_alias(&all[r].1, &f[j + 1..], depth, &all)?;
    }
    for (name, text) in &defined {
        if run.is_none_or(|r| all[r].0 != *name) {
            check_alias(text, &[], depth, &all)?;
        }
    }
    if sub.contains(['$', '`']) {
        return check_flat(&flat);
    }
    let args = f[j + 1..]
        .iter()
        .map(|w| w.replace(char::is_whitespace, "_"))
        .collect::<Vec<_>>()
        .join(" ");
    check_with(&flat, &|s| s == sub, &|s| {
        let mut out: Vec<String> = defined[..by_c]
            .iter()
            .filter(|(_, t)| t.contains(s))
            .map(|_| "__alias__".to_string())
            .collect();
        if s == sub {
            out.push(args.clone());
        }
        out
    })
}

/// The alias name of a configuration key `alias.<name>`, the section in any case, as git reads
/// it.
fn alias_key(key: &str) -> Option<&str> {
    let head = key.get(..6)?;
    head.eq_ignore_ascii_case("alias.").then(|| &key[6..])
}

/// The alias text `text` run with the words `args` after it, under the aliases `known`, as git
/// runs it: a `!` alias is a shell command line the words are appended to, read once so and once
/// with its positional parameters (`$@`, `$*`, `$1`, `${1}`, ...) replaced by the words, since
/// the line may hand them on to a git call (`f() { git reset "$@"; }; f`); any other is split by
/// git's own quoting rules into git's words.
fn check_alias(text: &str, args: &[String], depth: usize, known: &[Alias]) -> Result<(), String> {
    if let Some(line) = text.strip_prefix('!') {
        let mut appended = line.to_string();
        for a in args {
            appended.push_str(&format!(" '{}'", a.replace('\'', r"'\''")));
        }
        for line in [appended, positional(line, args)] {
            match check_line(&line, depth + 1, known) {
                Ok(verdict) => verdict.map_err(|(_, why)| why)?,
                Err(words::Lost) => check_flat(&shell::plain_git(&line))?,
            }
        }
        return Ok(());
    }
    let Some(split) = git_split(text) else {
        return check_flat(&format!("git {text}"));
    };
    let f: Vec<String> = std::iter::once("git".to_string())
        .chain(split)
        .chain(args.iter().cloned())
        .collect();
    check_call(&f, depth + 1, known)
}

/// The shell line `line` with its positional parameters replaced by the words `args`: `$@`, `$*`,
/// `${@}`, `${*}` by all of them, `$N` and `${N}` by the Nth (empty when there is none). Inside
/// double quotes each word is single-quoted, the double quote closed around the words and opened
/// again, so each stays one word; outside quotes the words are put in as they are, so the reader
/// splits them at blanks as the shell does; inside single quotes nothing is replaced.
fn positional(line: &str, args: &[String]) -> String {
    let quote = |a: &str| format!("'{}'", a.replace('\'', r"'\''"));
    let all = args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
    let raw_all = args.join(" ");
    let c: Vec<char> = line.chars().collect();
    let (mut single, mut double) = (false, false);
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' if !single => {
                out.push(c[i]);
                i += 1;
                if let Some(&n) = c.get(i) {
                    out.push(n);
                    i += 1;
                }
                continue;
            }
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '$' if !single => {
                let braced = c.get(i + 1) == Some(&'{');
                let start = i + 1 + usize::from(braced);
                let end = if matches!(c.get(start), Some('@' | '*')) {
                    start + 1
                } else if braced {
                    (start..c.len())
                        .find(|&k| !c[k].is_ascii_digit())
                        .unwrap_or(c.len())
                } else {
                    // `$12` unbraced is `$1` then `2`, as the shell reads it.
                    (start..c.len().min(start + 1))
                        .find(|&k| !c[k].is_ascii_digit())
                        .unwrap_or(c.len().min(start + 1))
                };
                let closed = !braced || c.get(end) == Some(&'}');
                if end > start && closed {
                    let name: String = c[start..end].iter().collect();
                    // `$0` is the alias line itself, not a word of the call.
                    let nth = name
                        .parse::<usize>()
                        .ok()
                        .filter(|&n| n > 0)
                        .map(|n| args.get(n - 1).map(String::as_str).unwrap_or(""));
                    let words = match (name.as_str(), double) {
                        ("@" | "*", true) => Some(format!("\"{all}\"")),
                        ("@" | "*", false) => Some(raw_all.clone()),
                        (_, true) => nth.map(|a| format!("\"{}\"", quote(a))),
                        (_, false) => nth.map(str::to_string),
                    };
                    if let Some(words) = words {
                        out.push_str(&words);
                        i = end + usize::from(braced);
                        continue;
                    }
                }
            }
            _ => {}
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// `text` split into words as git splits an alias (its `split_cmdline`): at blanks outside
/// quotes, single and double quotes removed, a backslash outside single quotes taking the next
/// character as it is. `None` for a quote that does not close or a backslash at the end.
fn git_split(text: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', q) if q != Some('\'') => {
                word.push(chars.next()?);
                started = true;
            }
            ('\'' | '"', None) => {
                quote = Some(c);
                started = true;
            }
            (c, Some(q)) if c == q => quote = None,
            (c, None) if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (c, _) => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        out.push(word);
    }
    Some(out)
}

/// The hook as it read the command before Issue 1093, for a command that cannot be cut into
/// words.
fn check_text(command: &str) -> Result<(), super::Refusal> {
    let (segments, assigns) = shell::segments_and_assignments(command);
    for segment in segments.iter().filter(|s| !s.is_empty()) {
        let flat = shell::flat_segment(segment, &assigns);
        check_flat(&flat).map_err(|why| super::Refusal::new(LINE, flat.trim(), why))?;
    }
    Ok(())
}

/// The checks over the text `flat`, its git subcommands found by the text matchers.
fn check_flat(flat: &str) -> Result<(), String> {
    check_with(flat, &|s| has_git_subcmd(flat, s), &|s| {
        subcommand_args(flat, s)
    })
}

/// The checks over the words of `flat`: `is(sub)` tells whether it runs git's `sub`, and
/// `args_of(sub)` gives the words after each such subcommand (`__alias__` for an alias naming
/// it).
fn check_with(
    flat: &str,
    is: &dyn Fn(&str) -> bool,
    args_of: &dyn Fn(&str) -> Vec<String>,
) -> Result<(), String> {
    let refuse = |why: &str| Err(why.to_string());
    if is("push") {
        let lease = has(flat, r"(^|[[:space:]])--force-with-lease([[:space:]=]|$)");
        let plain = has(flat, r"(^|[[:space:]])--force([[:space:]=]|$)")
            || has(flat, r"(^|[[:space:]])-f([[:space:]]|$)")
            || has(flat, r"(^|[[:space:]])-[a-zA-Z]*f[a-zA-Z]*([[:space:]]|$)")
            // makiba's addition: a refspec starting with `+` forces that ref.
            || push_positional(flat).iter().skip(1).any(|r| r.starts_with('+'));
        if plain {
            return refuse(
                "a plain force push (--force, -f, a bundle holding f, or a +refspec) rewrites shared history; use --force-with-lease to an unprotected branch you name",
            );
        }
        if lease && push_target_requires_deny(flat) {
            return refuse(
                "--force-with-lease is allowed only to an unprotected branch named outright (not main, master, develop, production or release/*, and not HEAD, a wildcard, --all, --mirror or --tags)",
            );
        }
    }
    if is("reset") && has(flat, r"(^|[[:space:]])--hard([[:space:]=]|$)") {
        return refuse(
            "git reset --hard loses uncommitted work; to set work aside, commit it to your branch (git add -u) and undo with git reset --soft HEAD~1",
        );
    }
    if is("branch") {
        if has(flat, r"(^|[[:space:]])-D([[:space:]]|$)") {
            return refuse("git branch -D deletes an unmerged branch; try -d, or ask");
        }
        if has(flat, r"(^|[[:space:]])--delete([[:space:]]|$)")
            && has(flat, r"(^|[[:space:]])--force([[:space:]=]|$)")
        {
            return refuse("git branch --delete --force is -D; try -d, or ask");
        }
    }
    if is("clean")
        && (has(flat, r"(^|[[:space:]])--force([[:space:]=]|$)")
            || has(flat, r"(^|[[:space:]])-f([[:space:]]|$)")
            || has(flat, r"(^|[[:space:]])-[a-zA-Z]*f[a-zA-Z]*([[:space:]]|$)"))
    {
        return refuse(
            "git clean with a force flag loses untracked files; look at them and delete each by name",
        );
    }
    if is("checkout") && has(flat, r"(^|[[:space:]])--([[:space:]]|$)") {
        return refuse(
            "git checkout -- <path> loses uncommitted work; commit it to your branch first, and read the old content with git show HEAD:<path>",
        );
    }
    let index_only = || {
        let staged = has(flat, r"(^|[[:space:]])(--staged|-S)([[:space:]]|$)");
        staged && !has(flat, r"(^|[[:space:]])(--worktree|-W)([[:space:]]|$)")
    };
    if is("restore")
        && has(
            flat,
            r"(^|[[:space:]])(--source([[:space:]=])|-s([[:space:]=]|$|[^[:space:]]))",
        )
        && !index_only()
    {
        return refuse(
            "git restore --source=<ref> overwrites uncommitted work; restore the index only with --staged alone",
        );
    }
    if is("tag")
        && (has(flat, r"(^|[[:space:]])-d([[:space:]]|$)")
            || has(flat, r"(^|[[:space:]])--delete([[:space:]]|$)"))
    {
        return refuse("deleting a tag changes the shared tags; ask the secretary");
    }
    if is("update-ref")
        && (has(flat, r"(^|[[:space:]])-d([[:space:]]|$)")
            || has(flat, r"(^|[[:space:]])--stdin([[:space:]]|$)"))
    {
        return refuse(
            "git update-ref -d or --stdin rewrites refs directly; it is outside a worker's work",
        );
    }
    if is("reflog")
        && has(flat, r"(^|[[:space:]])(expire|delete)([[:space:]]|$)")
        && (has(flat, r"(^|[[:space:]])--all([[:space:]]|$)")
            || has(flat, r"(^|[[:space:]])--expire(=|[[:space:]])(now|0)")
            || has(
                flat,
                r"(^|[[:space:]])--expire-unreachable(=|[[:space:]])(now|0)",
            ))
    {
        return refuse("expiring the whole reflog loses its record");
    }
    for args in args_of("stash") {
        let first = args.split(' ').next().unwrap_or("");
        if first != "list" && first != "show" {
            return refuse(
                "a git stash that changes something is refused (only list and show pass); set work aside with a commit on your branch (git add -u) and undo it with git reset --soft HEAD~1",
            );
        }
    }
    for args in args_of("add") {
        for tok in args.split_whitespace() {
            let mut c = tok.chars();
            let bundle_a = c.next() == Some('-')
                && c.next().is_some_and(|l| l.is_ascii_alphabetic())
                && c.as_str().contains('A');
            if tok == "__alias__"
                || tok.starts_with("-A")
                || tok == "--all"
                || tok == "."
                || tok == "./"
                || bundle_a
            {
                return refuse(
                    "git add -A, --all or . stages everything; stage tracked changes with git add -u and new files by path",
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check;
    use serde_json::json;

    fn code(command: &str) -> i32 {
        match check(&json!({"tool_name": "Bash", "tool_input": {"command": command}})) {
            Ok(()) => 0,
            Err(_) => 2,
        }
    }

    /// Issue 1093's diff review: an alias the call defines is read with the call's words after
    /// it, and split by git's own quoting rules.
    #[test]
    fn an_alias_is_read_with_its_arguments_and_gits_quoting() {
        for command in [
            "git -c alias.r='reset' r --hard",
            "git -c alias.r='reset \"--hard\"' r",
            "git -c alias.r='reset \\--hard' r",
            "git -c alias.r='!git reset' r --hard",
            "git -c alias.r='!git reset \"--hard\"' r",
            "git -c alias.k=checkout k -- src",
        ] {
            assert_eq!(code(command), 2, "{command}");
        }
        for command in [
            "git -c alias.r=reset r --soft HEAD~1",
            "git -c alias.c=commit c -m 'reset --hard'",
            "git -c alias.st=status st",
        ] {
            assert_eq!(code(command), 0, "{command}");
        }
    }

    /// Round 2 of the diff review: an alias that runs another alias of the same call is read
    /// through it, with the call's words; a configured stash alias that only lists passes.
    #[test]
    fn a_chained_alias_is_read_through_and_a_listing_alias_passes() {
        for command in [
            "git -c alias.a=b -c alias.b='reset --quiet' a --hard",
            "git -c alias.a='!git b' -c alias.b=reset a --hard",
            "git -c alias.a=b -c alias.b=a a",
        ] {
            assert_eq!(code(command), 2, "{command}");
        }
        for command in [
            "git config alias.sl 'stash list'",
            "git -c alias.a=b -c alias.b=log a --oneline",
        ] {
            assert_eq!(code(command), 0, "{command}");
        }
    }

    /// Round 3 of the diff review: the alias section is read in any case, and a `!` alias's
    /// positional parameters carry the call's words into the git call they reach.
    #[test]
    fn an_alias_in_any_case_and_a_shell_alias_handing_on_its_words_are_read() {
        for command in [
            "git -c Alias.r='reset --hard' r",
            "git -c ALIAS.R=reset r --hard",
            "git config Alias.r 'reset --hard'",
            "git -c alias.r='!f() { git reset \"$@\"; }; f' r --hard",
            "git -c alias.r='!f() { git reset $*; }; f' r --hard",
            "git -c alias.r='!git reset ${1}' r --hard",
            "git -c alias.r='!git reset \"$2\"' r x --hard",
            // Round 4: a word handed on keeps its bounds, so a path is not read as a flag.
            "git -c alias.r='!f() { git restore \"$@\"; }; f' r --source=HEAD 'x --staged'",
            "git -c alias.r='!f() { git restore --source=HEAD \"${1}\"; }; f' r 'x --staged'",
            // Round 5: an unquoted parameter is split at blanks, as the shell splits it.
            "git -c alias.r='!f() { git reset $1; }; f' r '--hard HEAD'",
        ] {
            assert_eq!(code(command), 2, "{command}");
        }
        for command in [
            "git -c Alias.st=status st",
            "git -c alias.l='!f() { git log \"$@\"; }; f' l --oneline",
            // Round 5: git runs its own command before an alias of the same name.
            "git -c alias.version=version version",
            "git -c alias.status=status status",
        ] {
            assert_eq!(code(command), 0, "{command}");
        }
    }
}
