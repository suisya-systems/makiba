//! The language settings (Issue 48, M6-7, carried from paddock's Q9; spec sections 12 and 13).
//!
//! A setting is the newest `config_set` event of its (project, key), `project` '' for the
//! organization. At a first launch one sentence of `roles/locale/` is appended to the task text:
//! the conversation language's to the secretary's, with the projects whose artifact language is not
//! English, and the project's artifact language (default `en`) to a worker's.
//!
//! Issue 1532: the words of an Issue, a title and a summary for the person in the conversation
//! language where the project's artifact language is another one. `makibad` has a light model
//! write them (Issue 1569, `translate`); the secretary writes them only to correct them. They are the
//! newest `issue_words_set` event of their (repository, Issue, language). Only what the person
//! reads shows them, and only for the title they were written for; no rule, brief or gate does.

use super::door::{Response, internal, refuse, str_arg, usage};
use crate::db::writer::{StateWriter, write_event};
use crate::pending::PendingContext;
use crate::spec::{DoorError, ErrorKind};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// `(kind, code, sentence)`: the files of `roles/locale/<kind>/<code>.md`, carried in the binary.
const SENTENCES: [(&str, &str, &str); 4] = [
    (
        CONVERSATION,
        "en",
        include_str!("../../roles/locale/conversation/en.md"),
    ),
    (
        CONVERSATION,
        "ja",
        include_str!("../../roles/locale/conversation/ja.md"),
    ),
    (
        ARTIFACT,
        "en",
        include_str!("../../roles/locale/artifact/en.md"),
    ),
    (
        ARTIFACT,
        "ja",
        include_str!("../../roles/locale/artifact/ja.md"),
    ),
];

pub const CONVERSATION: &str = "conversation";
pub const ARTIFACT: &str = "artifact";

/// The keys built here, with the kind of their sentences and whether a project names them.
pub fn kind_of(key: &str) -> Option<(&'static str, bool)> {
    match key {
        "conversation_language" => Some((CONVERSATION, false)),
        "artifact_language" => Some((ARTIFACT, true)),
        _ => None,
    }
}

/// The sentence of `code` for `kind`, if `roles/locale/` has one.
pub fn sentence(kind: &str, code: &str) -> Option<&'static str> {
    SENTENCES
        .iter()
        .find(|(k, c, _)| *k == kind && *c == code)
        .map(|(_, _, s)| s.trim())
}

/// The codes that have a sentence of `kind`.
pub fn codes(kind: &str) -> Vec<&'static str> {
    SENTENCES
        .iter()
        .filter(|(k, _, _)| *k == kind)
        .map(|(_, c, _)| *c)
        .collect()
}

/// The stored value of `key` for `project` ('' for the organization): the newest `config_set`.
pub fn get(c: &Connection, project: &str, key: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    c.query_row(
        "SELECT json_extract(payload_json, '$.value') FROM events
         WHERE kind = 'config_set' AND json_extract(payload_json, '$.project') = ?1
           AND json_extract(payload_json, '$.key') = ?2
         ORDER BY id DESC LIMIT 1",
        [project, key],
        |r| r.get(0),
    )
    .optional()
}

/// The variable of the secretary's launch that carries `makibad`'s `environment_language`, so
/// that the secretary's conversation-language hook falls back to the same language as `status`
/// (Issue 1018); unset in the launch when `makibad`'s environment names none.
pub const FALLBACK_ENV: &str = "MAKIBA_CONVERSATION_LANGUAGE_FALLBACK";

/// The language of `makibad`'s environment: the first non-empty of `LC_ALL`, `LC_MESSAGES`,
/// `LANG`, up to `_`, `.` or `@`; `C` and `POSIX` are English.
pub fn environment_language() -> Option<String> {
    let v = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))?;
    Some(code(&v))
}

/// The language code of a locale name: up to `_`, `.` or `@`, lower-cased; `C` and `POSIX` are
/// English.
pub fn code(v: &str) -> String {
    match v.split(['_', '.', '@']).next().unwrap_or("") {
        "C" | "POSIX" => "en".into(),
        c => c.to_ascii_lowercase(),
    }
}

/// The projects whose artifact language is set to something other than `en`, with it.
fn non_english_projects(c: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    let mut st = c.prepare(
        "SELECT json_extract(payload_json, '$.project'), json_extract(payload_json, '$.value')
         FROM events WHERE kind = 'config_set'
           AND json_extract(payload_json, '$.key') = 'artifact_language'
         ORDER BY id",
    )?;
    let mut all = BTreeMap::new();
    for row in st.query_map([], |r| <(String, String)>::try_from(r))? {
        let (p, v) = row?;
        all.insert(p, v);
    }
    all.retain(|_, v| v != "en");
    Ok(all)
}

/// The organization's conversation language in force: its setting, else `makibad`'s environment.
/// The secretary's launch sentence and the `conversation_language` of its `status` (Issue 770).
pub fn conversation_language(c: &Connection) -> rusqlite::Result<Option<String>> {
    Ok(match get(c, "", "conversation_language")? {
        Some(v) => Some(v),
        None => environment_language(),
    })
}

/// The language the person reads now (Issue 2122): [`conversation_language`], else English.
pub fn read_language(c: &Connection) -> rusqlite::Result<String> {
    Ok(conversation_language(c)?.unwrap_or_else(|| "en".into()))
}

/// Whether the plain words of a pending entry made at `created_at` are in another language than
/// the person reads now (Issue 2122). Words recorded without their language may have been written
/// at any time since the entry was made: they are stale unless the conversation language has been
/// the one read now all that time.
pub fn stale_plain(
    c: &Connection,
    context: &PendingContext,
    created_at: &str,
) -> rusqlite::Result<bool> {
    if context.plain().is_none() {
        return Ok(false);
    }
    let read = read_language(c)?;
    if let Some(written) = context.plain_language() {
        return Ok(written != read);
    }
    let at_creation: String = c
        .query_row(
            "SELECT json_extract(payload_json, '$.value') FROM events
             WHERE kind = 'config_set' AND json_extract(payload_json, '$.project') = ''
               AND json_extract(payload_json, '$.key') = 'conversation_language'
               AND occurred_at <= ?1
             ORDER BY occurred_at < ?1 DESC, id DESC LIMIT 1",
            [created_at],
            |r| r.get(0),
        )
        .optional()?
        .or_else(environment_language)
        .unwrap_or_else(|| "en".into());
    let changed: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events
           WHERE kind = 'config_set' AND json_extract(payload_json, '$.project') = ''
             AND json_extract(payload_json, '$.key') = 'conversation_language'
             AND occurred_at >= ?1 AND json_extract(payload_json, '$.value') <> ?2)",
        [created_at, &read],
        |r| r.get(0),
    )?;
    Ok(changed || at_creation != read)
}

/// The open and escalated questions whose plain words are stale ([`stale_plain`]), each with what it
/// is about, `task <id>` or `request <n>` (Issue 2882), in the order they were made (Issue 2122).
pub(super) fn stale_entries(c: &Connection) -> rusqlite::Result<Vec<(i64, String)>> {
    let mut st = c.prepare(
        "SELECT p.id, r.task_id, p.context_json, p.created_at
         FROM pending p LEFT JOIN runs r ON r.id = p.run_id
         WHERE p.status IN ('open', 'escalated') AND p.kind = 'question' AND p.prompt_text IS NULL
         ORDER BY p.id",
    )?;
    let rows: Vec<(i64, Option<String>, PendingContext, String)> = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, PendingContext>(2)?,
                r.get(3)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut stale = Vec::new();
    for (id, task, context, created_at) in rows {
        let about = match (task, context.request()) {
            (Some(task), _) => format!("task {task}"),
            (None, Some(request)) => format!("request {request}"),
            (None, None) => continue,
        };
        if stale_plain(c, &context, &created_at)? {
            stale.push((id, about));
        }
    }
    Ok(stale)
}

/// The task text of a first launch of `role`: `brief`, then its language sentences.
pub fn task_text(
    c: &Connection,
    role: &str,
    project: Option<&str>,
    brief: &str,
) -> rusqlite::Result<String> {
    let mut parts = vec![brief.to_string()];
    match role {
        "secretary" => {
            let code = conversation_language(c)?;
            parts.extend(
                code.and_then(|v| sentence(CONVERSATION, &v))
                    .map(String::from),
            );
            let set = non_english_projects(c)?;
            if !set.is_empty() {
                let list: Vec<String> = set.iter().map(|(p, v)| format!("{p} ({v})")).collect();
                parts.push(format!(
                    "Projects whose artifact language is not English: {}.",
                    list.join(", ")
                ));
            }
        }
        "worker" => {
            let code = match project {
                Some(p) => get(c, p, "artifact_language")?,
                None => None,
            };
            parts.extend(sentence(ARTIFACT, code.as_deref().unwrap_or("en")).map(String::from));
        }
        _ => {}
    }
    Ok(parts.join("\n\n"))
}

/// The most Issues one `range` `words` call names.
const WORDS_MAX: usize = 100;
const TITLE_MAX: usize = 120;
const SUMMARY_MAX: usize = 400;
const SUMMARY_LINES: usize = 3;

/// The newest words of each (repository, Issue, language), the repository's case aside.
pub fn all_issue_words(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut st =
        c.prepare("SELECT payload_json FROM events WHERE kind = 'issue_words_set' ORDER BY id")?;
    let mut newest = BTreeMap::new();
    for row in st.query_map([], |r| r.get::<_, String>(0))? {
        let p: Value = serde_json::from_str(&row?).unwrap_or_default();
        let (Some(repo), Some(issue), Some(language)) = (
            p["repo"].as_str(),
            p["issue"].as_i64(),
            p["language"].as_str(),
        ) else {
            continue;
        };
        // Issue 2181: the words of a task with no Issue are the task's own, with the Issue 0.
        let task = p["task_id"].as_str().unwrap_or_default().to_string();
        newest.insert((repo.to_lowercase(), issue, language.to_string(), task), p);
    }
    Ok(newest.into_values().collect())
}

/// Issue 2181: the words of `all` to show in `language` for the task `task` with no Issue, where
/// its title reads `title`; none when they were written for another title.
pub fn task_words<'a>(
    all: &'a [Value],
    language: &str,
    task: &str,
    title: &str,
) -> Option<&'a Value> {
    all.iter().find(|w| {
        w["task_id"] == task
            && w["language"] == language
            && w["for_title"]
                .as_str()
                .is_some_and(|t| t.trim() == title.trim())
    })
}

/// The words of `all` to show in `language` for the Issue `repo`#`issue` where its title reads
/// `title`; none when they were written for another title.
pub fn issue_words<'a>(
    all: &'a [Value],
    language: &str,
    repo: &str,
    issue: i64,
    title: &str,
) -> Option<&'a Value> {
    all.iter().find(|w| {
        w["task_id"].is_null()
            && w["language"] == language
            && w["issue"] == issue
            && w["repo"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case(repo))
            && w["for_title"]
                .as_str()
                .is_some_and(|t| t.trim() == title.trim())
    })
}

/// One line of text that is not blank, with no control character.
fn one_line<'a>(item: &'a Value, name: &str) -> Result<&'a str, DoorError> {
    let t = str_arg(item, name)?.trim();
    if t.is_empty() || t.chars().any(char::is_control) {
        return Err(usage(format!(
            "{name} is one line, not empty, with no control character"
        )));
    }
    Ok(t)
}

/// The payload of one item of `range` `words`, checked.
pub(super) fn words_of(item: &Value, repo: &str, language: &str) -> Result<Value, DoorError> {
    let issue = item["issue"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| usage("each item of words has the number of its issue"))?;
    let for_title = one_line(item, "for_title")?;
    let title = one_line(item, "title")?;
    if title.chars().count() > TITLE_MAX {
        return Err(usage(format!("title is at most {TITLE_MAX} characters")));
    }
    let summary = str_arg(item, "summary")?.trim();
    if summary.is_empty()
        || summary.lines().count() > SUMMARY_LINES
        || summary.chars().count() > SUMMARY_MAX
        || summary.chars().any(|c| c.is_control() && c != '\n')
    {
        return Err(usage(format!(
            "summary is 1 to {SUMMARY_LINES} lines, at most {SUMMARY_MAX} characters, with no control character"
        )));
    }
    Ok(
        json!({"repo": repo, "issue": issue, "language": language, "for_title": for_title,
              "title": title, "summary": summary}),
    )
}

/// `range` `words` (Issue 1532), in the door's transaction: the words of Issues of `project`, and
/// in `missing` those that still have none for the title recorded.
pub(super) fn set_issue_words(w: &StateWriter, actor: &str, args: &Value) -> Response {
    let c = w.conn();
    let conflict = |m: String| refuse(ErrorKind::Conflict, m, "");
    let slug = str_arg(args, "project")?;
    let (project, origin): (i64, Option<String>) = c
        .query_row(
            "SELECT id, origin_url FROM projects WHERE slug = ?1 AND status = 'active'",
            [slug],
            |r| r.try_into(),
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| {
            refuse(
                ErrorKind::NotFound,
                format!("no active project {slug:?}"),
                "",
            )
        })?;
    let repo = origin
        .as_deref()
        .and_then(super::owner_repo_from_url)
        .ok_or_else(|| conflict(format!("project {slug} has no GitHub repository")))?;
    let artifact = get(c, slug, "artifact_language")
        .map_err(internal)?
        .unwrap_or_else(|| "en".into());
    let language = conversation_language(c)
        .map_err(internal)?
        .filter(|l| *l != artifact)
        .ok_or_else(|| {
            conflict(format!(
                "the Issues of {slug} are written in {artifact}, and the conversation language is the same or not set: they need no words"
            ))
        })?;
    let items = args["words"]
        .as_array()
        .filter(|a| a.len() <= WORDS_MAX)
        .ok_or_else(|| usage(format!("words is a list of at most {WORDS_MAX} items")))?;
    let payloads = items
        .iter()
        .map(|i| words_of(i, &repo, &language))
        .collect::<Result<Vec<_>, _>>()?;
    for p in &payloads {
        write_event(w, "issue_words_set", actor, None, p).map_err(internal)?;
    }
    let all = all_issue_words(c).map_err(internal)?;
    let missing: Vec<Value> = recorded_titles(c, project, &repo)
        .map_err(internal)?
        .into_iter()
        .filter(|(n, t)| issue_words(&all, &language, &repo, *n, t).is_none())
        .map(|(n, t)| json!({"issue": n, "title": t}))
        .collect();
    Ok(
        json!({"project": slug, "language": language, "written": payloads.len(),
              "missing": missing}),
    )
}

/// The Issues of `project` the person may choose from, each with its title as read last: the
/// candidates of the newest scan and of the project's ranges not ended.
fn recorded_titles(
    c: &Connection,
    project: i64,
    repo: &str,
) -> rusqlite::Result<BTreeMap<i64, String>> {
    let read = read_titles(c, project, repo, &["candidates"])?;
    Ok(read.into_iter().map(|(_, n, t)| (n, t)).collect())
}

/// The Issues of `project` that `status` names with a title (Issue 1569), each with the one title
/// it is given words for and the event that read it: the candidates and left-out Issues of the
/// newest scan and the candidates of the ranges not ended, the title read last; for an Issue none
/// of those has, the Issue's title of a run not closed, with the event 0. That title is the one a
/// pending entry shows (`pending[].issue`): a range's run's own, else the one its dispatch read
/// (a one-off task's own title may differ from the Issue's), else the run's. `status` gives it as
/// `runs[].issue_title` (Issue 1904), the title the screen matches a task's words against.
pub(crate) fn named_titles(
    c: &Connection,
    project: i64,
    slug: &str,
    repo: &str,
) -> rusqlite::Result<BTreeMap<i64, (i64, String)>> {
    let mut st = c.prepare(
        "SELECT CASE WHEN r.range_id IS NOT NULL THEN r.title ELSE COALESCE(
                  (SELECT json_extract(e.payload_json, '$.issue_title') FROM events e
                   WHERE e.run_id = r.id AND e.kind = 'delegate_sent' ORDER BY e.id LIMIT 1),
                  r.title) END,
                r.issue_refs FROM runs r
         WHERE r.project_id = ?1 AND r.status NOT IN ('completed', 'abandoned') ORDER BY r.id",
    )?;
    let runs: Vec<(Option<String>, Option<String>)> = st
        .query_map([project], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    let mut all = BTreeMap::new();
    for (title, refs) in runs {
        // The Issue of a run, as `status` reads it: the first `<project>#<N>` of its refs.
        let refs: Vec<String> =
            serde_json::from_str(refs.as_deref().unwrap_or_default()).unwrap_or_default();
        let issue = refs.iter().find_map(|r| {
            let (s, n) = r.rsplit_once('#')?;
            (s == slug).then(|| n.parse::<i64>().ok()).flatten()
        });
        if let (Some(n), Some(t)) = (issue, title.filter(|t| !t.trim().is_empty())) {
            all.insert(n, (0, t));
        }
    }
    for (read, n, t) in read_titles(c, project, repo, &["candidates", "left_out"])? {
        all.insert(n, (read, t));
    }
    Ok(all)
}

/// (the event of the read, the Issue, its title), oldest read first: the candidates of the
/// project's ranges not ended and the `lists` of the newest scan.
fn read_titles(
    c: &Connection,
    project: i64,
    repo: &str,
    lists: &[&str],
) -> rusqlite::Result<Vec<(i64, i64, String)>> {
    // (the event of the read, the Issue, its title)
    let mut st = c.prepare(
        "SELECT k.read_id, k.issue, k.title FROM range_candidates k
         JOIN ranges g ON g.id = k.range_id
         WHERE g.project_id = ?1 AND g.status <> 'ended'",
    )?;
    let mut read: Vec<(i64, i64, String)> = st
        .query_map([project], |r| r.try_into())?
        .collect::<rusqlite::Result<_>>()?;
    let scan: Option<(i64, String)> = c
        .query_row(
            "SELECT id, payload_json FROM events WHERE kind = 'work_discovery_scanned'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.try_into(),
        )
        .optional()?;
    if let Some((id, payload)) = scan {
        let scan: Value = serde_json::from_str(&payload).unwrap_or_default();
        for k in lists
            .iter()
            .flat_map(|l| scan[*l].as_array().into_iter().flatten())
        {
            if let (Some(r), Some(n), Some(t)) =
                (k["repo"].as_str(), k["issue"].as_i64(), k["title"].as_str())
                && r.eq_ignore_ascii_case(repo)
            {
                read.push((id, n, t.to_string()));
            }
        }
    }
    read.retain(|(_, _, t)| !t.trim().is_empty());
    read.sort();
    Ok(read)
}
