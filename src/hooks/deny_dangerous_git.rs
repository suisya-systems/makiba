//! `makiba hook deny-dangerous-git` (M4-3): a `PreToolUse` hook on Bash that refuses git commands
//! that destroy history or uncommitted work (inventory HK-2, line L-K3). Ported from
//! claude-org-ja's `.hooks/block-dangerous-git.sh` with the cases of its test:
//!
//! - `push` with a plain force flag; `--force-with-lease` to a protected branch or to a target
//!   that cannot be read (none, `HEAD`, a wildcard, `--all`, `--mirror`, `--tags`, a ref outside
//!   `refs/heads/`);
//! - `reset --hard`, `branch -D` (or `--delete --force`), `clean` with a force flag,
//!   `checkout --` and checkout of paths (`<rev> <path>`, `.`, pathspec magic,
//!   `--pathspec-from-file`; Issue 1374), every `restore` onto the worktree (only `--staged`
//!   without `--worktree` passes; Issue 1374), `tag -d`, `update-ref -d` or `--stdin`,
//!   `reflog expire` or `delete` of everything;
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
const LINE: crate::lines::Id = crate::lines::L_K3;

pub fn check(payload: &Value) -> Result<(), super::Refusal> {
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    if let Some((matched, why)) = shell::unreadable_at(&command) {
        return Err(super::Refusal::new(LINE, matched, why));
    }
    // Expanded both ways, and as written, since an expansion can read a value the shell would
    // not give (Issue 1126): a command any reading refuses is refused.
    let (Ok(expanded), Ok(written)) = (
        words::commands_both_ways(&command),
        words::commands_as_written(&command),
    ) else {
        return check_text(&command);
    };
    for c in expanded.iter().chain(&written) {
        for at in c.calls("git") {
            let f: Vec<&str> = c.words[at..].iter().map(|w| w.value.as_str()).collect();
            check_call(&f).map_err(|why| super::Refusal::new(LINE, c.shown(), why))?;
        }
    }
    Ok(())
}

/// One git call of the command's own words, `f[0]` naming git (maybe by a path). Its subcommand
/// is the first word after git's options and their values, and only that subcommand's checks
/// apply, so a word of a message is never read as a subcommand. Each word stays one word: a blank
/// inside it is read as `_`, so a message is never searched for flags. A subcommand the reader
/// cannot know (`$X`, `$(…)`) is looked for among all the call's words, as the text reading did.
///
/// An alias the call defines (`-c alias.x=...` with the section in any case, or `config alias.x
/// ...`) is read as text, as before: its text, flattened, followed by the call's words after the
/// subcommand, once with each word whole and once split at blanks, and refused when either reads
/// as a dangerous git command. Git's alias expansion (chained aliases, a `!` alias's shell, its
/// parameters and functions) is not modelled; the text reading leans to refusing it. A `-c` alias
/// whose text names stash or add is refused as before (ported call 139).
fn check_call(f: &[&str]) -> Result<(), String> {
    let whole = |w: &&str| w.replace(char::is_whitespace, "_");
    let flat = std::iter::once("git".to_string())
        .chain(f[1..].iter().map(whole))
        .collect::<Vec<_>>()
        .join(" ");
    let mut j = 1;
    // The text of each alias the call defines; the first `by_c` with `-c`.
    let mut aliases: Vec<String> = Vec::new();
    while j < f.len() && f[j].starts_with('-') {
        let value = match f[j] {
            "-c" => f.get(j + 1).copied(),
            w => w.strip_prefix("-c"),
        };
        if let Some((_, t)) = value.and_then(alias_key).and_then(|d| d.split_once('=')) {
            aliases.push(t.to_string());
        }
        j += if shell::git_takes_value(f[j]) { 2 } else { 1 };
    }
    let Some(&sub) = f.get(j) else {
        return Ok(());
    };
    let by_c = aliases.len();
    let mut args: &[&str] = &f[j + 1..];
    if sub == "config"
        && let Some(k) = f[j + 1..].iter().position(|w| alias_key(w).is_some())
    {
        aliases.push(f[j + 2 + k..].join(" "));
        args = &[];
    }
    for text in &aliases {
        let text = shell::flat_segment(text.trim_start_matches('!'), &[]);
        let kept = args.iter().map(whole).collect::<Vec<_>>().join(" ");
        check_flat(&format!("git {text} {kept}"))?;
        check_flat(&shell::plain_git(&format!("git {text} {}", args.join(" "))))?;
    }
    if sub.contains(['$', '`']) {
        return check_flat(&flat);
    }
    let after = f[j + 1..].iter().map(whole).collect::<Vec<_>>().join(" ");
    check_with(&flat, &|s| s == sub, &|s| {
        let mut out: Vec<String> = aliases[..by_c]
            .iter()
            .filter(|t| t.contains(s))
            .map(|_| "__alias__".to_string())
            .collect();
        if s == sub {
            out.push(after.clone());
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

/// The words after each `sub` call of `flat` that `args_of` gives (an alias naming it left out:
/// its text is read on its own); when it gives none, the words after the first `sub` word of
/// `flat`, so a call the reader could not cut is still judged.
fn words_after(flat: &str, sub: &str, args_of: &dyn Fn(&str) -> Vec<String>) -> Vec<String> {
    let found: Vec<String> = args_of(sub)
        .into_iter()
        .filter(|a| a != "__alias__")
        .collect();
    if !found.is_empty() {
        return found;
    }
    let mut words = flat.split_whitespace().skip_while(|w| *w != sub);
    words.next();
    vec![words.collect::<Vec<_>>().join(" ")]
}

/// The long option of `word` (`--name` or `--name=value`) that `name` abbreviates, as git's option
/// parser takes a prefix: `Some((full, has_value))`.
fn long_option<'a>(word: &str, names: &[&'a str]) -> Option<(&'a str, bool)> {
    let body = word.strip_prefix("--")?;
    let (name, value) = match body.split_once('=') {
        Some((n, _)) => (n, true),
        None => (body, false),
    };
    if name.is_empty() {
        return None;
    }
    let hits: Vec<&&str> = names.iter().filter(|n| n.starts_with(name)).collect();
    match hits.as_slice() {
        [one] => Some((one, value)),
        _ => names.iter().find(|n| **n == name).map(|n| (*n, value)),
    }
}

/// True when the words `args` after `restore` restore the index only: `--staged` (`-S`) without
/// `--worktree` (`-W`), options read up to `--`, a short word as a bundle of letters and a long
/// option by any prefix git takes (Issue 1374).
fn restore_index_only(args: &str) -> bool {
    let names = [
        "staged",
        "worktree",
        "source",
        "ours",
        "theirs",
        "merge",
        "conflict",
        "patch",
        "quiet",
        "progress",
        "no-progress",
        "overlay",
        "no-overlay",
        "ignore-unmerged",
        "ignore-skip-worktree-bits",
        "recurse-submodules",
        "no-recurse-submodules",
        "pathspec-from-file",
        "pathspec-file-nul",
    ];
    let (mut staged, mut worktree) = (false, false);
    let mut words = args.split_whitespace();
    while let Some(w) = words.next() {
        if w == "--" {
            break;
        }
        if w.starts_with("--") {
            match long_option(w, &names) {
                Some(("staged", _)) => staged = true,
                Some(("worktree", _)) => worktree = true,
                Some(("source" | "conflict" | "pathspec-from-file", false)) => {
                    words.next();
                }
                Some(_) => {}
                // A negated option, as git takes `--no-<name>`; any other option git would
                // refuse, or one this reader does not know, is read as writing the worktree.
                None => match w
                    .strip_prefix("--no-")
                    .and_then(|n| long_option(&format!("--{n}"), &names))
                {
                    Some(("staged", false)) => staged = false,
                    Some(("worktree", false)) => worktree = false,
                    Some((_, false)) => {}
                    _ => worktree = true,
                },
            }
        } else if let Some(letters) = w.strip_prefix('-') {
            for (i, l) in letters.char_indices() {
                match l {
                    'S' => staged = true,
                    'W' => worktree = true,
                    's' => {
                        if i + 1 == letters.len() {
                            words.next();
                        }
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    staged && !worktree
}

/// True when the words `args` after `checkout` name paths (Issue 1374): two or more words that
/// are not options or their values (`<rev> <path>…`), one that is `.`, `./` or pathspec magic
/// (`:…`), or `--pathspec-from-file`. Options are read up to `--`, which is refused on its own.
fn checkout_of_paths(args: &str) -> bool {
    let names = [
        "orphan",
        "conflict",
        "pathspec-from-file",
        "pathspec-file-nul",
        "track",
        "no-track",
        "detach",
        "force",
        "merge",
        "quiet",
        "progress",
        "no-progress",
        "ours",
        "theirs",
        "patch",
        "guess",
        "no-guess",
        "ignore-skip-worktree-bits",
        "ignore-other-worktrees",
        "overwrite-ignore",
        "no-overwrite-ignore",
        "recurse-submodules",
        "no-recurse-submodules",
        "overlay",
        "no-overlay",
    ];
    let mut positional: Vec<&str> = Vec::new();
    let mut words = args.split_whitespace();
    while let Some(w) = words.next() {
        if w == "--" {
            break;
        }
        if w.starts_with("--") {
            match long_option(w, &names) {
                Some(("pathspec-from-file", _)) => return true,
                Some(("orphan" | "conflict", false)) => {
                    words.next();
                }
                _ => {}
            }
        } else if w == "-" {
            // The previous branch: a revision, so `checkout - <path>` names paths.
            positional.push(w);
        } else if let Some(letters) = w.strip_prefix('-') {
            if let Some(i) = letters.find(['b', 'B'])
                && i + 1 == letters.len()
            {
                words.next();
            }
        } else {
            positional.push(w);
        }
    }
    positional.len() >= 2
        || positional
            .first()
            .is_some_and(|p| *p == "." || *p == "./" || p.starts_with(':'))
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
    if is("checkout")
        && (has(flat, r"(^|[[:space:]])--([[:space:]]|$)")
            || words_after(flat, "checkout", args_of)
                .iter()
                .any(|a| checkout_of_paths(a)))
    {
        return refuse(
            "git checkout -- <path> loses uncommitted work; commit it to your branch first, and read the old content with git show HEAD:<path>",
        );
    }
    if is("restore")
        && words_after(flat, "restore", args_of)
            .iter()
            .any(|a| !restore_index_only(a))
    {
        return refuse(
            "git restore onto the worktree overwrites uncommitted work; restore the index only with --staged alone",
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

    /// Issue 1093's diff review (rounds 1 to 6): an alias the call defines is read as text with
    /// the call's words after it, each word whole and split at blanks, the section of its key in
    /// any case; a refusal in either reading refuses.
    #[test]
    fn an_alias_is_read_as_text_with_the_calls_words() {
        for command in [
            "git -c alias.r='reset' r --hard",
            "git -c alias.r='reset \"--hard\"' r",
            "git -c alias.r='reset \\--hard' r",
            "git -c alias.r='!git reset' r --hard",
            "git -c alias.r='!git reset \"--hard\"' r",
            "git -c alias.k=checkout k -- src",
            // Chained aliases.
            "git -c alias.a=b -c alias.b='reset --quiet' a --hard",
            "git -c alias.a='!git b' -c alias.b=reset a --hard",
            // The section in any case.
            "git -c Alias.r='reset --hard' r",
            "git -c ALIAS.R=reset r --hard",
            "git config Alias.r 'reset --hard'",
            // A shell alias handing on its parameters or fixed words to a function.
            "git -c alias.r='!f() { git reset \"$@\"; }; f' r --hard",
            "git -c alias.r='!f() { git reset $*; }; f' r --hard",
            "git -c alias.r='!git reset ${1}' r --hard",
            "git -c alias.r='!f() { git reset \"$@\"; }; f --hard' r",
            // A word kept whole is not read as a flag; split, it is not either (refused whole).
            "git -c alias.r='!f() { git restore \"$@\"; }; f' r --source=HEAD 'x --staged'",
            "git -c alias.r='!f() { git reset $1; }; f' r '--hard HEAD'",
            // An alias named after a command git may not have.
            "git -c alias.lfs=reset lfs --hard",
        ] {
            assert_eq!(code(command), 2, "{command}");
        }
        for command in [
            "git -c alias.r=reset r --soft HEAD~1",
            "git -c alias.st=status st",
            "git -c Alias.st=status st",
            "git config alias.sl 'stash list'",
            "git -c alias.a=b -c alias.b=log a --oneline",
            "git -c alias.l='!f() { git log \"$@\"; }; f' l --oneline",
            "git -c alias.version=version version",
        ] {
            assert_eq!(code(command), 0, "{command}");
        }
    }
}
