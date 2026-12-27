//! `dispatch` (spec section 12): the Issue it reads, the private brief and the queued run.

use super::*;

/// A name that becomes a path component and part of an agent id: `[A-Za-z0-9._-]`, not starting
/// with `.` or `-`.
pub(crate) fn plain_name(what: &str, s: &str) -> Result<(), DoorError> {
    let ok = !s.is_empty()
        && !s.starts_with(['.', '-'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(usage(format!(
            "{what} is letters, digits, '.', '_' and '-', and does not start with '.' or '-': {s:?}"
        )))
    }
}

/// The project of a `document` dispatch given none (spec section 12 requires one for `code` only).
const DOCUMENTS_PROJECT: &str = "documents";

/// How long a dispatch waits for the Issue it names (Issue 317): under the 30 s `makiba dispatch`
/// waits for the door's answer.
pub(super) const ISSUE_READ_TIMEOUT: Duration = Duration::from_secs(20);

/// An Issue as a dispatch read it: its title, its text as the brief carries it, and the model its
/// body chooses (Issue 1513).
pub(super) struct ReadIssue {
    title: String,
    text: String,
    model: Option<&'static str>,
    /// The goal clause its `## Goal clause` section names (Issue 2483), kept in `delegate_sent`.
    clause: Option<u32>,
    /// Issue 2884: whether its text is only by the accounts `authors`, the ones the project took
    /// text from when it was read. When not, the fields above are empty.
    trusted: bool,
    authors: super::issue_authors::Ids,
    repo: String,
    /// Issue 2908: what was read of where it came from; `None` when nothing looked for it.
    walk: Option<super::request_start::Walk>,
}

/// The accounts the dispatch's project takes text from (`issue_authors::in_force`).
pub(super) fn dispatch_authors(
    w: &StateWriter,
    args: &Value,
) -> rusqlite::Result<Option<super::issue_authors::Ids>> {
    super::issue_authors::in_force(w.conn(), dispatch_project(args))
}

/// The Issue a dispatch names, or why it could not be read (Issue 317).
type IssueRead = Result<ReadIssue, String>;

/// The Issue a dispatch names, when it names a valid one.
/// Only for a dispatch whose kind and project are valid: the project becomes a path in the read
/// (`triage::repo_of`), so nothing is read for one that `dispatch` refuses. A code dispatch has a
/// project of its own: `documents` is a document's only (Issue 355).
pub(super) fn dispatch_issue(args: &Value) -> Option<i64> {
    let kind = args.get("kind").and_then(Value::as_str);
    let named = args
        .get("project")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !matches!(kind, Some("code" | "document"))
        || (kind == Some("code") && !named)
        || plain_name("project", dispatch_project(args)).is_err()
    {
        return None;
    }
    args.get("issue").and_then(Value::as_i64).filter(|n| *n > 0)
}

/// The GitHub URL of the dispatch's project, if it has one recorded.
pub(super) fn dispatch_origin(w: &StateWriter, args: &Value) -> rusqlite::Result<Option<String>> {
    let slug = dispatch_project(args);
    Ok(w.conn()
        .query_row(
            "SELECT origin_url FROM projects WHERE slug = ?1",
            [slug],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

fn dispatch_project(args: &Value) -> &str {
    args.get("project")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(DOCUMENTS_PROJECT)
}

/// Read Issue `n` of the dispatch's project with `gh issue view`, outside the door's lock: its
/// title, body and comments, in the form a range's brief has (`belt::issue_text`). `authors`: the
/// accounts whose text is taken; with `None`, the account `gh` is signed in with, which is asked
/// for and answered too, to be recorded. With `before`, the Issues above it are read too, for where
/// it came from (Issue 2908).
pub(super) fn read_issue(
    args: &Value,
    origin: Option<&str>,
    n: i64,
    authors: Option<super::issue_authors::Ids>,
    before: Option<super::request_start::Before>,
) -> (Option<i64>, IssueRead) {
    // One deadline for the whole read: the account, finding the repository, then `gh`.
    let started = Instant::now();
    if let Some(ids) = authors {
        return (None, read_issue_by(args, origin, n, ids, before, started));
    }
    let never = std::sync::atomic::AtomicBool::new(false);
    let deadline = Some(started + ISSUE_READ_TIMEOUT);
    match super::issue_authors::account(&super::gh::program(), &never, deadline) {
        Ok(id) => {
            let ids = super::issue_authors::Ids::from([id]);
            let read = read_issue_by(args, origin, n, ids, before, started);
            (Some(id), read)
        }
        Err(why) => (None, Err(why)),
    }
}

fn read_issue_by(
    args: &Value,
    origin: Option<&str>,
    n: i64,
    trusted: super::issue_authors::Ids,
    before: Option<super::request_start::Before>,
    started: Instant,
) -> IssueRead {
    let slug = dispatch_project(args);
    let repos = super::prepare::Places::from_env(Path::new("")).repos;
    let left = ISSUE_READ_TIMEOUT.saturating_sub(started.elapsed());
    let repo = super::triage::repo_of_within(slug, origin, &repos, left).ok_or_else(|| {
        format!("project {slug} has no GitHub repository, or its clone did not say in time")
    })?;
    let left = ISSUE_READ_TIMEOUT.saturating_sub(started.elapsed());
    if left.is_zero() {
        return Err("gh timed out".into());
    }
    let program = super::gh::program();
    let never = std::sync::atomic::AtomicBool::new(false);
    // Issue 2884: who wrote a text is asked after the text is read, in what is left of the time.
    let authors_of = |numbers: &[i64]| {
        let deadline = Some(started + ISSUE_READ_TIMEOUT);
        super::issue_authors::read(&program, &repo, numbers, &never, deadline)
    };
    let view = |n: i64, left: Duration| -> Result<Value, String> {
        let text = super::gh::run_gh_for(
            &program,
            &[
                "issue",
                "view",
                &n.to_string(),
                "--repo",
                &format!("github.com/{repo}"),
                "--json",
                "title,body,comments",
            ],
            &never,
            left,
        )
        .map_err(|e| match e {
            super::gh::GhError::Missing => format!("{program} not found"),
            super::gh::GhError::Cancelled => "cancelled".into(),
            super::gh::GhError::Failed(f) => f.message,
        })?;
        serde_json::from_str(&text).map_err(|_| "gh issue view wrote no JSON".to_string())
    };
    let mut v = view(n, left)?;
    super::issue_authors::judge(&mut v, n, &authors_of(&[n])?, &trusted);
    if !super::issue_authors::is_trusted(&v) {
        return Ok(ReadIssue {
            title: String::new(),
            text: String::new(),
            model: None,
            clause: None,
            trusted: false,
            authors: trusted,
            repo,
            walk: None,
        });
    }
    let comments = super::belt::named::gh_comments(&v);
    let title = v["title"].as_str().unwrap_or("");
    let body = v["body"].as_str().unwrap_or("");
    let mut walk = before.map(|b| super::request_start::Walk::new(b, &repo, n));
    if let Some(walk) = &mut walk {
        walk.tries(n);
        walk.saw(n, super::issue_authors::Text::Trusted, body);
    }
    // As a range's read: a project whose list was set before any account was recorded still needs
    // makibad's own. Asked once, and only where an Issue above is read.
    let own_account = std::cell::OnceCell::new();
    let own = |walk: &super::request_start::Walk| {
        *own_account.get_or_init(|| {
            let deadline = Some(started + ISSUE_READ_TIMEOUT);
            walk.account()
                .or_else(|| super::issue_authors::account(&program, &never, deadline).ok())
        })
    };
    // Issue 2454: the text of the Issues it names and the ledger it asks for, read here too.
    let mut text = super::belt::issue_text(n, title, body, &comments);
    let refs = super::belt::named::refs(body, n);
    let asks = super::belt::named::asks_ledger(body);
    if !refs.is_empty() || asks {
        let mut read = Vec::new();
        let (refs, mut unread) = super::belt::named::limit(refs);
        let mut views = Vec::new();
        for m in refs {
            if let Some(walk) = &mut walk {
                walk.tries(m);
            }
            let left = ISSUE_READ_TIMEOUT.saturating_sub(started.elapsed());
            let got = if left.is_zero() {
                Err("gh timed out".to_string())
            } else {
                view(m, left)
            };
            match got {
                Ok(v) => views.push((m, v)),
                Err(why) => unread.push((m, why)),
            }
        }
        let numbers: Vec<i64> = views.iter().map(|(m, _)| *m).collect();
        let answer = authors_of(&numbers);
        for (m, mut v) in views {
            match &answer {
                Ok(answer) => {
                    super::issue_authors::judge(&mut v, m, answer, &trusted);
                    if let Some(walk) = &mut walk {
                        let of = answer.text(m, &trusted, own(walk));
                        walk.saw(m, of, v["body"].as_str().unwrap_or(""));
                    }
                }
                Err(why) => {
                    unread.push((m, why.clone()));
                    continue;
                }
            }
            if super::issue_authors::is_trusted(&v) {
                read.push(super::belt::named::issue_of(m, &v));
            } else {
                unread.push((m, super::belt::named::NOT_TAKEN_FROM.into()));
            }
        }
        let ledger = asks.then(|| (repo.as_str(), super::belt::named::ledger_text(&repo)));
        text.push_str(&super::belt::named::section(&read, &unread, ledger));
    }
    // Issue 2908: every Issue above that the brief did not need, each once, until none is left or
    // the time is over. One whose text or author does not come stays unread.
    while let Some(walk) = &mut walk {
        let next = walk.next();
        if next.is_empty() {
            break;
        }
        let mut views = Vec::new();
        for m in next {
            walk.tries(m);
            let left = ISSUE_READ_TIMEOUT.saturating_sub(started.elapsed());
            if !left.is_zero()
                && let Ok(v) = view(m, left)
            {
                views.push((m, v));
            }
        }
        let numbers: Vec<i64> = views.iter().map(|(m, _)| *m).collect();
        if numbers.is_empty() {
            continue;
        }
        if let Ok(answer) = authors_of(&numbers) {
            for (m, v) in views {
                let of = answer.text(m, &trusted, own(walk));
                walk.saw(m, of, v["body"].as_str().unwrap_or(""));
            }
        }
    }
    Ok(ReadIssue {
        title: title.to_string(),
        text,
        model: super::belt::issue_model(body),
        clause: crate::work_discovery::goals::named_clause(body),
        trusted: true,
        authors: trusted,
        repo,
        walk,
    })
}

/// The arguments that become a brief, and what a refusal calls each: a `dispatch`'s brief, and a
/// `range`'s brief head, the head of every brief of its tasks (Issue 2085).
const BRIEF_ARGS: [(&str, &str); 2] = [("brief", "the brief"), ("brief_head", "the brief head")];

/// The arguments a refused caller's record keeps (Issue 2049): where `private_brief` refuses a
/// `dispatch` or a `range`, its briefs are left out of them. Issue 2882: a `request`'s text is left
/// out always, for its length and its sum.
pub(super) fn withheld<'a>(
    w: &StateWriter,
    state: &Path,
    verb: &str,
    args: &'a Value,
) -> Cow<'a, Value> {
    if verb == Verb::Request.as_str() {
        return Cow::Owned(request_verb::kept_args(args));
    }
    // Issues 2723, 2733, 2763: every text of an `issue`, `pull` or `job_log` call, the names of its
    // arguments too.
    if [Verb::Issue, Verb::Pull, Verb::JobLog]
        .iter()
        .any(|v| v.as_str() == verb)
    {
        return match private_issue(w, state, args) {
            Some(_) => Cow::Owned(json!({"withheld": true})),
            None => Cow::Borrowed(args),
        };
    }
    // No run comes of a refused caller's act, so no repository's name is left out of the list.
    if ![Verb::Dispatch.as_str(), Verb::Range.as_str()].contains(&verb)
        || private_brief(w, state, args, false).is_none()
    {
        return Cow::Borrowed(args);
    }
    let mut kept = args.clone();
    for (name, _) in BRIEF_ARGS {
        if args.get(name).is_some() {
            kept[name] = json!("<withheld>");
        }
    }
    Cow::Owned(kept)
}

/// Why a dispatch's brief or a range's brief head (`BRIEF_ARGS`) is refused, when it is (Issues
/// 2049, 2085): it holds a string makibad knows to be private to the person's machine, or the list
/// of those strings cannot be known. The list is the push's, from the hooks folder; without that
/// file it is made here as makibad makes it (`private_repos::list_now`). With `run`, the text is
/// read for the run of the project `args` names, which may write its own repository's name
/// (`private_repos::without_own`). Only the text as given is read: what makibad appends to it is
/// not the caller's. No value is shown.
pub(super) fn private_brief(
    w: &StateWriter,
    state: &Path,
    args: &Value,
    run: bool,
) -> Option<DoorError> {
    // A brief that is not a string is refused later, but recorded with that refusal.
    let briefs: Vec<(&str, String)> = BRIEF_ARGS
        .iter()
        .filter_map(|(name, what)| {
            let mut text = String::new();
            strings(args.get(name).filter(|b| !b.is_null())?, &mut text);
            Some((*what, text))
        })
        .collect();
    if briefs.is_empty() {
        return None;
    }
    let list = match known_strings(w, state) {
        Ok(list) => list,
        Err(e) => return Some(e),
    };
    let list = if run {
        private_repos::without_own(list, w.conn(), dispatch_project(args))
    } else {
        list
    };
    briefs
        .iter()
        .find_map(|(what, text)| holds_private(what, text, &list))
}

/// Every string makibad knows to be private to the person's machine: the push's list, from the
/// hooks folder, or without that file the one made here.
fn known_strings(w: &StateWriter, state: &Path) -> Result<Vec<private_strings::Known>, DoorError> {
    let hooks = super::prepare::Places::from_env(state)
        .settings
        .with_file_name("git-hooks");
    private_strings::read(&hooks)
        .or_else(|_| private_repos::list_now(w))
        .map_err(|why| {
            refuse(
                ErrorKind::Internal,
                format!(
                    "the list of known private strings cannot be read or derived ({why}); nothing was recorded"
                ),
                "",
            )
        })
}

/// The refusal of `text` (called `what`) when it holds a string of `list`: its kind and line, never
/// its value.
fn holds_private(what: &str, text: &str, list: &[private_strings::Known]) -> Option<DoorError> {
    let (kind, line) = private_strings::first(text.as_bytes(), list)?;
    Some(refuse(
        ErrorKind::Conflict,
        format!(
            "{what} holds {} (line {line}); nothing was recorded",
            kind.words()
        ),
        "write <home> (or ~ for a path under it), example.com, another project and the like in its place",
    ))
}

/// Why an `issue` or `pull` call is refused before anything is recorded or sent (Issues 2723, 2733,
/// step S-28), when it is: a text of its arguments holds a string of `known_strings`. As in the hook `merge-gate`,
/// the project's own name is not left out.
pub(super) fn private_issue(w: &StateWriter, state: &Path, args: &Value) -> Option<DoorError> {
    let list = match known_strings(w, state) {
        Ok(list) => list,
        Err(e) => return Some(e),
    };
    // `repo` says where the call goes, not what is written there: it may be a private repository.
    let no_repos: Vec<private_strings::Known> = list
        .iter()
        .filter(|k| k.kind != private_strings::Kind::PrivateRepo)
        .cloned()
        .collect();
    // Arguments of another shape are refused later, but may be recorded with that refusal.
    let Some(named) = args.as_object() else {
        let mut text = String::new();
        strings(args, &mut text);
        return holds_private("the call", &text, &list);
    };
    // Each argument by itself, so that the refusal names it and its line; its own name too, which
    // can hold anything where the verb does not take it.
    named.iter().find_map(|(name, v)| {
        let (what, list) = match name.as_str() {
            "title" | "body" | "labels" | "words" => (format!("the {name}"), &list),
            "repo" => ("the repo".to_string(), &no_repos),
            _ => ("an argument".to_string(), &list),
        };
        let mut text = String::new();
        strings(v, &mut text);
        holds_private(&what, &text, list).or_else(|| holds_private("an argument", name, list))
    })
}

/// `private_issue` for the token of an `issue` call, which its record holds beside the arguments.
pub(super) fn private_token(
    w: &StateWriter,
    state: &Path,
    idem: Option<&str>,
) -> Option<DoorError> {
    private_issue(w, state, &json!({"idem": idem?}))
}

/// Whether the record of an `issue` call may hold its answer `v` as it is: no string of
/// `known_strings` is in it, but for the name of `repo`, the repository the call names itself.
pub(super) fn keeps_answer(w: &StateWriter, state: &Path, v: &Value, repo: &str) -> bool {
    let Ok(mut list) = known_strings(w, state) else {
        return false;
    };
    list.retain(|k| {
        k.kind != private_strings::Kind::PrivateRepo || !k.value.eq_ignore_ascii_case(repo)
    });
    let mut text = String::new();
    strings(v, &mut text);
    private_strings::first(text.as_bytes(), &list).is_none()
}

/// Every string in `v`, its objects' keys too, one after another on lines of their own.
fn strings(v: &Value, out: &mut String) {
    let mut add = |s: &str| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(s);
    };
    match v {
        Value::String(s) => add(s),
        Value::Array(items) => items.iter().for_each(|i| strings(i, out)),
        Value::Object(map) => {
            for (key, value) in map {
                strings(&Value::String(key.clone()), out);
                strings(value, out);
            }
        }
        _ => {}
    }
}

/// Whether the start of Issue `n` goes, by where it came from (Issue 2908, `request_start`): work
/// that came from a request, or may have, waits for the person's yes, and the person's own start is
/// one. Everything goes while no request was ever held.
fn origin_checked(
    w: &StateWriter,
    actor: &str,
    project: &str,
    n: i64,
    issue_read: Option<&IssueRead>,
    held: &mut Option<super::request_start::Held>,
) -> Result<(), DoorError> {
    use super::request_start::{self, Start};
    let c = w.conn();
    if actor == crate::spec::AGENT_PERSON {
        let repo = match issue_read {
            Some(Ok(read)) => Some(read.repo.clone()),
            _ => dispatch_origin(w, &json!({"project": project}))
                .map_err(internal)?
                .as_deref()
                .and_then(super::triage::owner_repo_from_url),
        };
        return match repo {
            Some(repo) => request_start::person_starts(c, &repo, n).map_err(internal),
            None => Ok(()),
        };
    }
    let Some(Ok(read)) = issue_read else {
        if !any_request(c).map_err(internal)? {
            return Ok(());
        }
        let why = match issue_read {
            Some(Err(why)) => why.as_str(),
            _ => "it was not read",
        };
        return Err(refuse(
            ErrorKind::Conflict,
            format!(
                "Issue #{n}: makibad could not read its text now ({why}), so it does not know whether it came from a request"
            ),
            "dispatch again",
        ));
    };
    let start = request_start::decide(c, project, &read.repo, n, &read.title, read.walk.as_ref())
        .map_err(internal)?;
    match start {
        Start::Goes => Ok(()),
        Start::Again => Err(refuse(
            ErrorKind::Conflict,
            format!("Issue #{n}: what is recorded of where it came from changed meanwhile"),
            "dispatch again",
        )),
        Start::Held(h) => {
            *held = Some(h);
            // The caller says it whole, with the entry's number.
            Err(refuse(
                ErrorKind::Conflict,
                format!("Issue #{n} waits for the person's yes"),
                "",
            ))
        }
    }
}

/// `dispatch` (spec section 12): a `queued` run, its first `run_launch` row and `delegate_sent`.
/// The caller's transaction holds them together with the command's record. `issue` is the read of
/// the Issue it names, made before the transaction (Issue 317): its text follows the brief, and the
/// line naming the curated index follows that (`belt::index_line`); a dispatch without an Issue
/// keeps its brief as given. Issue 2908: a start that waits for the person's word is refused with
/// `held` set, whose entry the caller writes once this call's writes are rolled back.
pub(super) fn dispatch(
    w: &StateWriter,
    agent: &str,
    actor: &str,
    args: &Value,
    issue_read: Option<&IssueRead>,
    held: &mut Option<super::request_start::Held>,
) -> Response {
    let kind = str_arg(args, "kind")?;
    if !["code", "document"].contains(&kind) {
        return Err(usage(format!("kind is code or document, not {kind:?}")));
    }
    let task = str_arg(args, "task_id")?;
    plain_name("task_id", task)?;
    let title = str_arg(args, "title")?;
    let brief = str_arg(args, "brief")?;
    if title.trim().is_empty() || brief.trim().is_empty() {
        return Err(usage("the title and the brief are not empty"));
    }
    let opt = |name: &str| {
        args.get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let project = match (opt("project"), kind) {
        (Some(p), _) => p,
        (None, "code") => return Err(usage("--project is required for kind code")),
        (None, _) => DOCUMENTS_PROJECT,
    };
    plain_name("project", project)?;
    if kind == "code" && super::project::under_way(w, project).map_err(internal)? {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("the repository of project {project} is being fetched"),
            "dispatch once the notice says the project tool is done",
        ));
    }
    if run_exists(w, task)? {
        return Err(refuse(
            ErrorKind::Conflict,
            format!("task {task:?} was dispatched already"),
            "a task id is used once; dispatch under another id",
        ));
    }
    let issue = match args.get("issue") {
        None | Some(Value::Null) => None,
        Some(n) => Some(
            n.as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| usage("issue is an Issue number"))?,
        ),
    };
    // Issue 2884: the Issue's text is taken only by accounts the project trusts now, whatever
    // changed while GitHub was asked.
    if let (Some(n), Some(Ok(read))) = (issue, issue_read) {
        let key = super::settings::ISSUE_AUTHORS_KEY;
        let now = super::issue_authors::in_force(w.conn(), project).map_err(internal)?;
        if now.as_ref() != Some(&read.authors) {
            return Err(refuse(
                ErrorKind::Conflict,
                format!("Issue #{n}: {}", super::issue_authors::CHANGED),
                "dispatch again",
            ));
        }
        if !read.trusted {
            return Err(refuse(
                ErrorKind::Conflict,
                format!(
                    "Issue #{n} is not only by accounts project {project} takes Issues from ({key})"
                ),
                format!(
                    "the person adds an account with makiba config set {key} <ids> --project {project}; a dispatch without the Issue still works"
                ),
            ));
        }
    }
    // Issue 1548: what a code task of an early project is told, or nothing.
    let early = match kind {
        "code" => super::belt::early_line(w.conn(), project).map_err(internal)?,
        _ => String::new(),
    };
    // The brief the worker starts from, and what the answer says of the Issue's text.
    let (brief, issue_text) = match (issue, issue_read) {
        (Some(_), Some(Ok(read))) => (
            format!(
                "{}{}{early}{}",
                brief.trim_end(),
                read.text,
                super::belt::index_line()
            ),
            Some("read".into()),
        ),
        (Some(n), read) => {
            let why = match read {
                Some(Err(why)) => why.as_str(),
                _ => "it was not read",
            };
            (
                format!(
                    "{}\n\nIssue #{n}: makibad could not read its text at dispatch ({why}). Ask the secretary for it.\n{early}{}",
                    brief.trim_end(),
                    super::belt::index_line()
                ),
                Some(format!("unreadable: {why}")),
            )
        }
        (None, _) if early.is_empty() => (brief.to_string(), None),
        (None, _) => (format!("{}\n{early}", brief.trim_end()), None),
    };
    // Issue 337: a task whose test commit waits for the person's approval of its design.
    let design_first = match args.get("design_first") {
        None | Some(Value::Null) => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| usage("design_first is true or false"))?,
    };
    // Issue 1792: the pattern and the form of an approved skill candidate's task, which makibad
    // writes into the landing record when its pull request merges (form_landed.rs).
    let candidate = match (opt("pattern"), opt("form")) {
        (None, None) => None,
        (Some(pattern), Some(form)) => {
            kebab("pattern", pattern)?;
            if !FORMS.contains(&form) {
                return Err(usage(format!(
                    "form is one of {}, not {form:?}",
                    FORMS.join(", ")
                )));
            }
            Some((pattern, form))
        }
        _ => return Err(usage("pattern and form are given together")),
    };
    // Issue 1513: the model the dispatch names, else the one its Issue's line chooses.
    let model = opt("model").or(match (issue, issue_read) {
        (Some(_), Some(Ok(read))) => read.model,
        _ => None,
    });
    // Issue 2908: after every other check, so that nothing is asked for a start refused anyway.
    if let Some(n) = issue {
        origin_checked(w, actor, project, n, issue_read, held)?;
    }
    let refs = issue.map(|n| super::belt::issue_ref(project, n));
    let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
    let spawn = random_key().map_err(internal)?[..32].to_string();
    let worktree = super::prepare::Places::from_env(Path::new(""))
        .workplace(kind, project, task)
        .display()
        .to_string();
    let store = || -> crate::db::Result<()> {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: project,
            title: Some(title),
            status: Some("queued"),
            branch: opt("branch"),
            issue_refs: (!refs.is_empty()).then_some(&refs[..]),
            ..Default::default()
        })?;
        w.conn().execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, model, brief, worktree)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, ?3, ?4, ?5, ?6, ?7)",
            params![task, spawn, kind, agent, model, brief, worktree],
        )?;
        let mut sent = json!({"task_id": task, "spawn_id": spawn, "kind": kind});
        if design_first {
            sent["design_first"] = json!(true);
        }
        // Issue 2812: held while its changes touch the hold list and no design is approved.
        if kind == "code" {
            sent["trust_hold"] = json!(true);
        }
        if let Some((pattern, form)) = candidate {
            sent["pattern"] = json!(pattern);
            sent["form"] = json!(form);
        }
        // Issue 1437: the Issue's own title, which `title` (the task's) need not be.
        if let (Some(_), Some(Ok(read))) = (issue, issue_read)
            && !read.title.trim().is_empty()
        {
            sent["issue_title"] = json!(read.title);
        }
        // Issue 2483: the goal clause the Issue names; left out when it names none.
        if let (
            Some(_),
            Some(Ok(ReadIssue {
                clause: Some(c), ..
            })),
        ) = (issue, issue_read)
        {
            sent["goal_clause"] = json!(c);
        }
        write_event(w, "delegate_sent", actor, Some(task), &sent)?;
        Ok(())
    };
    store().map_err(internal)?;
    let mut answer = json!({"task_id": task, "spawn_id": spawn, "status": "queued"});
    if let Some(t) = issue_text {
        answer["issue_text"] = json!(t);
    }
    Ok(answer)
}
