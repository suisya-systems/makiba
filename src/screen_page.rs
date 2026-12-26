//! `makiba screen page` (Issue 2832): one page of a list of the screen's model that is read only
//! when the person opens it, so that no answer grows with the record. Its entries are made by the
//! functions that make the model's own (`screen`, `screen_usage`); this module owns what every
//! page shares: the cursor, the number of entries, the bound of the printed answer
//! (`MAX_BYTES`) and the exit codes. It reads through `status_local`, writes nothing and works
//! when `makibad` is down, as the other parts of `makiba screen` do.
//!
//! The answer is `{"page_interface", "list", "read_at", "total", "entries", "next", "about"}`,
//! described in docs/screen-model-fields.md.
//!
//! A cursor names the last entry given by its sort key, made of numbers and digests, never of a
//! name, so that it stays short. Where a new record can only put an entry nearer the first page,
//! that is enough for none to be given twice. The lists of a range (`REVISED`) can change their
//! order or be written anew: their cursor also carries what they were made from, and their first
//! page needs one too, which the model gives (`ranges[].page_from`), so that a detail is always
//! of the read the model shows.

use crate::cli::PageFlags;
use crate::screen::{self, Words};
use crate::screen_usage::{self as usage, list_of};
use crate::spec::ErrorKind;
use crate::{screen_sample, status_local};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::path::PathBuf;
use std::process::ExitCode;

/// The version of a page's shape, as `screen::INTERFACE` is the model's.
pub const PAGE_INTERFACE: i64 = 1;

/// The most bytes a page prints, its line end included.
pub const MAX_BYTES: usize = 256_000;

/// The lists a page is read of, as the model names them in `pages.lists`.
pub const LISTS: [&str; 10] = [
    "tasks", "rounds", "days", "clauses", "prs", "items", "not_now", "report", "unseen", "history",
];

/// The list of what is open, which only the model of interface 4 names (`screen_first`).
pub(crate) const OPEN: &str = "open";

/// The lists whose cursor carries what they were made from.
const REVISED: [&str; 3] = ["items", "not_now", "report"];

const LIMIT: u32 = 50;
/// The most characters of a text that is read, not one that names something.
const TEXT_CHARS: usize = 1000;
/// The most bytes of the files of one landing.
const FILES_BYTES: usize = 60_000;

/// The keys whose texts are read by the person and may be cut. No other text is: an id, a name or
/// a line to type is given whole or not at all.
const PROSE: [&str; 21] = [
    "title",
    "pr_title",
    "original",
    "summary",
    "detail",
    "words",
    "label",
    "why",
    "text",
    "note",
    "reason",
    "about",
    "state_words",
    "age_words",
    "bar_more_words",
    "cost_words",
    "cost_priced_words",
    "price_basis_words",
    "cache_share_words",
    "blurb",
    "heading",
];

/// Why there is no page; each has an exit code of its own.
#[derive(Debug)]
pub(crate) enum Fail {
    /// The record, or the part of it the list is made from, cannot be read.
    Unread(String),
    Usage(String),
    /// No such task, range, project or clause.
    Missing(String),
    /// The list is no longer the one the cursor is of.
    Changed,
}

impl From<String> for Fail {
    fn from(e: String) -> Fail {
        Fail::Unread(e)
    }
}

/// An entry's place in its list: the entries go by it, the smallest first.
pub(crate) type Key = (i64, i64, String);

pub(crate) fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], |a| a.as_slice())
}

/// 32 characters that stand for `v`.
pub(crate) fn digest(v: &Value) -> String {
    let mut d = crate::daemon::door::sha256_hex(&v.to_string());
    d.truncate(32);
    d
}

/// The place `i` of a list that is as it was, or its cursor is refused.
pub(crate) fn at(i: usize) -> Key {
    (i as i64, 0, String::new())
}

// ---- the cursor ----------------------------------------------------------------------------------

/// What a cursor says: the list with the arguments it was asked with, what the list was made from
/// (`REVISED`), the last entry given, none for a start the model gives, and whether an entry up to
/// it was too large to be shown.
pub(crate) struct Cursor {
    pub(crate) of: String,
    pub(crate) revision: Option<String>,
    pub(crate) after: Option<Key>,
    pub(crate) hid: bool,
}

/// What a cursor is bound to. The start the model gives is of a whole range, whatever the group; a
/// cursor of the sample is none of the live record.
fn asked(list: &str, f: &PageFlags, task: Option<&str>, start: bool, sample: bool) -> String {
    let group = if start { None } else { f.group.as_deref() };
    digest(&json!([
        sample, list, task, f.range, f.project, f.clause, group
    ]))
}

impl Cursor {
    pub(crate) fn text(&self) -> String {
        json!([PAGE_INTERFACE, self.of, self.revision, self.after, self.hid]).to_string()
    }

    pub(crate) fn parse(text: &str) -> Option<Cursor> {
        type Parts = (i64, String, Option<String>, Option<Key>, bool);
        let (interface, of, revision, after, hid): Parts = serde_json::from_str(text).ok()?;
        (interface == PAGE_INTERFACE).then_some(Cursor {
            of,
            revision,
            after,
            hid,
        })
    }
}

// ---- what the model says of pages ---------------------------------------------------------------

/// The model's `pages`: the lists, the words of a place that reads one, and the lists whose own
/// read failed in this model.
pub(crate) fn part(status: &Value, w: &Words) -> Value {
    let mut unread = Vec::new();
    for p in arr(&status["projects"]) {
        if p["unseen_unread"] == true {
            unread.push(json!({"list": "unseen", "project": p["slug"], "range": null}));
        }
    }
    for r in arr(&status["ranges"]) {
        if r["report_unread"] == true {
            unread.push(json!({"list": "report", "project": r["project"], "range": r["id"]}));
        }
    }
    json!({
        "interface": PAGE_INTERFACE, "sample": status["sample"] == true, "lists": LISTS,
        "words": {"more": w.get("page.more"), "reading": w.get("page.reading"),
                  "failed": w.get("page.failed"), "again": w.get("page.again")},
        "unread": unread,
    })
}

/// Each range of the model gets `page_from`: the cursor of the first page of its `items`, of its
/// proposal's `not_now` and of its `report`, null where it has none. `ranges` are those of
/// `status`, in its order.
pub(crate) fn add_starts(status: &Value, ranges: &mut Value) {
    let Some(ranges) = ranges.as_array_mut() else {
        return;
    };
    for (read, r) in arr(&status["ranges"]).iter().zip(ranges) {
        let flags = PageFlags {
            range: r["id"].as_i64(),
            ..Default::default()
        };
        let mut from = json!({});
        for list in REVISED {
            let there = match list {
                "items" => true,
                "not_now" => r["proposal"].is_object(),
                _ => r["report"].is_object(),
            };
            from[list] = json!((flags.range.is_some() && there).then(|| {
                Cursor {
                    of: asked(list, &flags, None, true, status["sample"] == true),
                    revision: Some(revision(list, read, r)),
                    after: None,
                    hid: false,
                }
                .text()
            }));
        }
        r["page_from"] = from;
    }
}

/// What the list of a range was made from: `read` is the status read's range, `r` the model's.
/// A proposal read again and a report written again are new ones though they name the same Issues:
/// their time tells them apart. The items are what the read says of them and what a page shows of
/// them: a range at work is read again and again (each ten minutes, and when a task of it closes),
/// and a read that changed nothing of them leaves their pages as they are.
fn revision(list: &str, read: &Value, r: &Value) -> String {
    let of = match list {
        "items" => listed_items(read, r)
            .into_iter()
            .map(|(i, shown)| json!([i, ageless(shown.clone())]))
            .collect(),
        "not_now" => json!([
            // Once it is approved it is a proposal no more.
            read["status"],
            read["read_id"],
            read["read_at"],
            read["read_complete"],
            ageless(r["proposal"]["not_now"].clone())
        ]),
        _ => read["report"].clone(),
    };
    digest(&of)
}

/// `v` without the ages the model counts from its own time: they change with no change of the list.
fn ageless(mut v: Value) -> Value {
    match &mut v {
        Value::Object(o) => {
            o.remove("age_s");
            o.remove("age_words");
            o.values_mut().for_each(|e| *e = ageless(e.take()));
        }
        Value::Array(a) => a.iter_mut().for_each(|e| *e = ageless(e.take())),
        _ => {}
    }
    v
}

/// The items that `active` of the model's range `r` does not hold, each as the status read has it
/// and as the model does: those not started in their order, then the finished ones, the newest
/// first.
fn listed_items<'a>(read: &'a Value, r: &'a Value) -> Vec<(&'a Value, &'a Value)> {
    let (mut open, mut done) = (Vec::new(), Vec::new());
    for (read, i) in arr(&read["items"]).iter().zip(arr(&r["items"])) {
        match i["place"].as_str().unwrap_or("") {
            "waiting_person" | "in_work" | "review" => {}
            "landed" | "closed" | "skipped" => {
                let since = read["since"].as_str();
                let since = since.and_then(crate::daemon::prwatch::parse_time);
                done.push((Reverse(since.unwrap_or(0)), (read, i)));
            }
            _ => open.push((read, i)),
        }
    }
    done.sort_by_key(|d| d.0);
    open.into_iter()
        .chain(done.into_iter().map(|d| d.1))
        .collect()
}

// ---- a page --------------------------------------------------------------------------------------

/// The entries of one page, before its bound is applied.
struct Page {
    total: usize,
    /// The key of each of `entries`.
    keys: Vec<Key>,
    entries: Vec<Value>,
    /// Whether the list goes on after them.
    more: bool,
    revision: Option<String>,
    about: About,
}

/// `about` of a page, once it is known which entry is the last one the page shows.
type About = Box<dyn Fn(Option<&Key>) -> Value>;

/// One call, its arguments checked.
struct Call {
    list: &'static str,
    task: Option<String>,
    flags: PageFlags,
    from: Option<Cursor>,
    limit: usize,
    /// None: the sample.
    path: Option<PathBuf>,
    lang: Option<String>,
}

fn nothing() -> About {
    Box::new(|_| Value::Null)
}

impl Call {
    fn new(
        task: Option<String>,
        lang: Option<String>,
        sample: bool,
        flags: PageFlags,
    ) -> Result<Call, String> {
        let name = flags
            .list
            .as_deref()
            .ok_or("page names a list with --list")?;
        let list = LISTS
            .into_iter()
            .find(|l| *l == name)
            .ok_or_else(|| format!("no list {name:?}: {}, {OPEN}", LISTS.join(", ")))?;
        if flags.of.is_some() {
            return Err(format!("the list {list} takes no --of here"));
        }
        let none = flags.clause.as_deref() == Some("none");
        // Each flag: whether it is given, whether this list needs it, whether it may have it.
        let of_task = matches!(list, "rounds" | "history");
        let of_range = REVISED.contains(&list);
        let of_project = list == "unseen" || (list == "prs" && !none);
        for (flag, given, needs, may) in [
            ("--task", task.is_some(), of_task, of_task),
            ("--range", flags.range.is_some(), of_range, of_range),
            ("--project", flags.project.is_some(), of_project, of_project),
            (
                "--clause",
                flags.clause.is_some(),
                list == "prs",
                list == "prs",
            ),
            ("--group", flags.group.is_some(), false, list == "items"),
            ("--from", flags.from.is_some(), of_range, true),
        ] {
            if needs && !given {
                return Err(format!("the list {list} needs {flag}"));
            }
            if given && !may {
                return Err(format!("the list {list} takes no {flag} here"));
            }
        }
        if let Some(c) = flags.clause.as_deref().filter(|_| !none)
            && c.parse::<u64>().is_err()
        {
            return Err(format!("--clause is a number or none, not {c:?}"));
        }
        if let Some(g) = flags.group.as_deref()
            && screen::in_folded(g, &Value::Null).is_none()
        {
            return Err(format!("no group {g:?}"));
        }
        let from = match flags.from.as_deref() {
            None => None,
            Some(t) => {
                let c = Cursor::parse(t).ok_or("--from is no cursor of this makiba")?;
                let start = c.after.is_none();
                if c.of != asked(list, &flags, task.as_deref(), start, sample)
                    || c.revision.is_some() != of_range
                {
                    return Err("--from is the cursor of another list".into());
                }
                Some(c)
            }
        };
        Ok(Call {
            list,
            task,
            limit: flags.limit.unwrap_or(LIMIT) as usize,
            flags,
            from,
            path: (!sample).then(|| crate::daemon::state_dir().join("state.db")),
            lang,
        })
    }

    fn after(&self) -> Option<&Key> {
        self.from.as_ref().and_then(|c| c.after.as_ref())
    }

    /// The places of this page's entries in a list with these keys, in order.
    fn window(&self, keys: &[Key]) -> std::ops::Range<usize> {
        let start = match self.after() {
            None => 0,
            Some(a) => keys.iter().position(|k| k > a).unwrap_or(keys.len()),
        };
        start..keys.len().min(start + self.limit)
    }

    /// The page of a list whose entries are all made already.
    fn cut(&self, all: Vec<(Key, Value)>) -> Page {
        let total = all.len();
        let (keys, mut entries): (Vec<Key>, Vec<Value>) = all.into_iter().unzip();
        let place = self.window(&keys);
        Page {
            total,
            more: place.end < total,
            keys: keys[place.clone()].to_vec(),
            entries: entries.drain(place).collect(),
            revision: None,
            about: nothing(),
        }
    }

    fn page(&self, w: &Words, now_ms: i64) -> Result<Page, Fail> {
        match self.list {
            "tasks" => self.tasks(w),
            "rounds" => self.rounds(w),
            "days" => self.days(w),
            "clauses" => self.clauses(w),
            "prs" => self.prs(w),
            "history" => self.history(w),
            _ => self.of_the_model(w, now_ms),
        }
    }

    /// `tasks` and `prices` of the status read's `usage`, of the tasks `pick` takes, in its order.
    fn usage_of(
        &self,
        pick: impl FnOnce(Vec<(String, Option<String>)>) -> Vec<String>,
    ) -> Result<Value, Fail> {
        let Some(path) = &self.path else {
            let u = screen_sample::status()["usage"].take();
            let all = arr(&u["tasks"]);
            let newest = all
                .iter()
                .map(|t| (id_of(t), usage::newest_of(t).map(String::from)))
                .collect();
            let tasks: Vec<&Value> = pick(newest)
                .iter()
                .filter_map(|id| all.iter().find(|t| id_of(t) == *id))
                .collect();
            return Ok(json!({"tasks": tasks, "prices": u["prices"]}));
        };
        Ok(status_local::usage_of(path, pick)?)
    }

    fn usage(&self) -> Result<Value, Fail> {
        match &self.path {
            Some(path) => Ok(status_local::usage(path)?),
            None => Ok(screen_sample::status()["usage"].clone()),
        }
    }

    fn tasks(&self, w: &Words) -> Result<Page, Fail> {
        let mut page = self.cut(Vec::new());
        let u = self.usage_of(|newest| {
            let mut all: Vec<(Key, String)> = newest
                .into_iter()
                .map(|(task, at)| {
                    let at = at.as_deref().and_then(crate::daemon::prwatch::parse_time);
                    let key = (at.map_or(i64::MAX, |at| -at), 0, digest(&json!(task)));
                    (key, task)
                })
                .collect();
            all.sort();
            let keys: Vec<Key> = all.iter().map(|a| a.0.clone()).collect();
            let place = self.window(&keys);
            page.total = all.len();
            page.more = place.end < all.len();
            page.keys = keys[place.clone()].to_vec();
            all.drain(place).map(|a| a.1).collect()
        })?;
        page.entries = arr(&u["tasks"])
            .iter()
            .map(|t| {
                let entry = usage::task_entry(t, &u["prices"], w);
                without(entry, &["rounds", "since_last_round"])
            })
            .collect();
        Ok(page)
    }

    fn rounds(&self, w: &Words) -> Result<Page, Fail> {
        let task = self.task_named()?;
        let u = self.usage_of(|_| vec![task.clone()])?;
        let Some(t) = arr(&u["tasks"]).first() else {
            self.known(&task)?;
            return Ok(self.cut(Vec::new()));
        };
        let mut entry = usage::task_entry(t, &u["prices"], w);
        let rounds = entry["rounds"].take();
        let mut all: Vec<(Key, Value)> = arr(&rounds)
            .iter()
            .enumerate()
            .map(|(n, r)| {
                let started = t["rounds"][n]["started"].as_i64().unwrap_or(n as i64);
                ((-started, 0, String::new()), r.clone())
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        let about = without(entry, &["rounds"]);
        Ok(Page {
            about: Box::new(move |_| about.clone()),
            ..self.cut(all)
        })
    }

    fn days(&self, w: &Words) -> Result<Page, Fail> {
        let u = self.usage()?;
        let mut all: Vec<(Key, Value)> = usage::days(&list_of(&u["days"]), &u["prices"], w)
            .into_iter()
            .map(|d| {
                let day = d["day"].as_str().map(|d| d.replace('-', ""));
                let day = day.and_then(|d| d.parse::<i64>().ok());
                ((day.map_or(i64::MAX, |d| -d), 0, String::new()), d)
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(self.cut(all))
    }

    fn clauses(&self, w: &Words) -> Result<Page, Fail> {
        // Their order is that of their projects' names, which a cursor does not hold: the clause
        // it names is looked for, and one that went is a list that changed.
        let mut all: Vec<(Key, Value)> = usage::clauses(&self.usage()?, w)
            .into_iter()
            .map(|mut c| {
                c["prs_total"] = json!(arr(&c["prs"]).len());
                let number = c["clause"].as_i64().unwrap_or(i64::MAX);
                let key = (number, 0, digest(&c["project"]));
                (key, without(c, &["prs"]))
            })
            .collect();
        let total = all.len();
        if let Some(a) = self.after() {
            let there = all.iter().position(|c| c.0 == *a).ok_or(Fail::Changed)?;
            all.drain(..=there);
        }
        let more = all.len() > self.limit;
        all.truncate(self.limit);
        let (keys, entries) = all.into_iter().unzip();
        Ok(Page {
            total,
            keys,
            entries,
            more,
            ..self.cut(Vec::new())
        })
    }

    fn prs(&self, w: &Words) -> Result<Page, Fail> {
        let u = match &self.path {
            Some(path) => status_local::landings(path)?,
            None => screen_sample::status()["usage"].clone(),
        };
        let clause = self.flags.clause.as_deref().and_then(|c| c.parse().ok());
        let found = usage::clauses(&u, w).into_iter().find(|c| {
            c["clause"].as_u64() == clause && c["project"].as_str() == self.flags.project.as_deref()
        });
        let Some(c) = found else {
            return match clause {
                // The tasks with no clause are a group of their own, though none landed.
                None => Ok(self.cut(Vec::new())),
                Some(n) => Err(Fail::Missing(format!("no clause {n} of this project"))),
            };
        };
        let mut all: Vec<(Key, Value)> = arr(&c["prs"])
            .iter()
            .enumerate()
            .map(|(n, p)| {
                let id = p["id"].as_i64().unwrap_or(n as i64);
                ((-id, 0, String::new()), without(p.clone(), &["id"]))
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(self.cut(all))
    }

    fn history(&self, w: &Words) -> Result<Page, Fail> {
        let task = self.task_named()?;
        self.known(&task)?;
        let events = match &self.path {
            Some(path) => crate::screen_verb::events_of(path, &task)?,
            None => arr(&screen_sample::events()).to_vec(),
        };
        let mut all: Vec<(Key, Value)> = arr(&screen::history(&events, w))
            .iter()
            .map(|e| {
                let id = e["id"].as_i64().unwrap_or(0);
                ((-id, 0, String::new()), e.clone())
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(self.cut(all))
    }

    /// `--task`, as the record has it: the screen knows a task by what a read showed of its id.
    fn task_named(&self) -> Result<String, Fail> {
        let shown = self.task.clone().unwrap_or_default();
        Ok(match &self.path {
            Some(path) => status_local::task_shown_as(path, &shown)?.ok_or_else(|| {
                Fail::Missing(format!("no task, or more than one, is shown as {shown:?}"))
            })?,
            None => shown,
        })
    }

    fn known(&self, task: &str) -> Result<(), Fail> {
        let known = match &self.path {
            Some(path) => status_local::has_task(path, task)?,
            None => {
                let s = screen_sample::status();
                let items = arr(&s["ranges"]).iter().flat_map(|r| arr(&r["items"]));
                arr(&s["runs"])
                    .iter()
                    .chain(arr(&s["usage"]["tasks"]))
                    .chain(items)
                    .any(|r| r["task_id"] == task)
            }
        };
        // The id as it was asked, so that no masked key is said here.
        let asked = self.task.as_deref().unwrap_or("");
        known
            .then_some(())
            .ok_or_else(|| Fail::Missing(format!("no task {asked:?}")))
    }

    /// The lists made from a range or a project of the model, which is built without `usage`.
    fn of_the_model(&self, w: &Words, now_ms: i64) -> Result<Page, Fail> {
        let status = match &self.path {
            Some(path) => status_local::read_without_usage(path)?,
            None => screen_sample::status(),
        };
        let model = screen::model(&status, now_ms, w);
        if self.list == "unseen" {
            let slug = self.flags.project.clone().unwrap_or_default();
            let of = |v: &Value| {
                arr(&v["projects"])
                    .iter()
                    .find(|p| p["slug"] == slug.as_str())
                    .cloned()
            };
            let (Some(read), Some(p)) = (of(&status), of(&model)) else {
                return Err(Fail::Missing(format!("no project {slug:?}")));
            };
            if read["unseen_unread"] == true {
                return Err(Fail::Unread(format!("cannot read what landed in {slug:?}")));
            }
            return Ok(self.unseen(slug, &read, &p));
        }
        let id = self.flags.range;
        let Some((read, r)) = arr(&status["ranges"])
            .iter()
            .zip(arr(&model["ranges"]))
            .find(|(r, _)| r["id"].as_i64() == id)
        else {
            let id = id.unwrap_or_default();
            return Err(Fail::Missing(format!("no approved work {id} in this read")));
        };
        if self.list == "report" && read["report_unread"] == true {
            return Err(Fail::Unread(format!(
                "cannot read the report of {}",
                read["id"]
            )));
        }
        let made_from = revision(self.list, read, r);
        let given = self.from.as_ref().and_then(|c| c.revision.as_deref());
        if given != Some(&made_from) {
            return Err(Fail::Changed);
        }
        let mut about = Value::Null;
        let entries: Vec<Value> = match self.list {
            "items" => listed_items(read, r)
                .into_iter()
                .map(|(_, i)| i)
                .filter(|i| {
                    let group = self.flags.group.as_deref();
                    group.is_none_or(|g| screen::in_folded(g, i) == Some(true))
                })
                .cloned()
                .collect(),
            "not_now" => arr(&r["proposal"]["not_now"]).to_vec(),
            _ => {
                about = report_about(&r["report"]);
                report_lines(&r["report"])
            }
        };
        let all = entries.into_iter().enumerate().map(|(n, e)| (at(n), e));
        Ok(Page {
            revision: Some(made_from),
            about: Box::new(move |_| about.clone()),
            ..self.cut(all.collect())
        })
    }

    /// `read` is the status read's project, `p` the model's. The mark reaches the last row of the
    /// page and no further, so that a landing not shown is not marked as seen.
    fn unseen(&self, slug: String, read: &Value, p: &Value) -> Page {
        let mut all: Vec<(Key, Value)> = arr(&p["unseen"]["rows"])
            .iter()
            .zip(arr(&read["unseen"]))
            .map(|(row, read)| {
                let key = (read["mark"].as_i64().unwrap_or(0), 0, String::new());
                let mut row = without(row.clone(), &["paths"]);
                row["files_total"] = json!(arr(&row["files"]).len());
                if let Some(files) = row.get_mut("files").and_then(Value::as_array_mut) {
                    // The list's brackets; the last entry has no comma.
                    let mut bytes = 1;
                    files.retain(|f| {
                        bytes += f.to_string().len() + 1;
                        bytes <= FILES_BYTES
                    });
                }
                (key, row)
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        let about = without(p["unseen"].clone(), &["rows"]);
        Page {
            about: Box::new(move |last| {
                let mut about = about.clone();
                if about.is_object() {
                    match last {
                        Some(k) if !about["mark"]["line"].is_null() => {
                            about["mark"]["line"] = screen::seen_line(k.0, &slug);
                        }
                        Some(_) => {}
                        None => about["mark"] = Value::Null,
                    }
                }
                about
            }),
            ..self.cut(all)
        }
    }

    /// The answer as it is printed: `page` cut to `MAX_BYTES`, entries going from its end. A page
    /// ends before an entry that does not fit beside the others; one that does not fit alone is
    /// given as `too_large`, so that the list goes on behind it.
    fn answer(&self, page: Page, read_at: &str, w: &Words) -> String {
        let too_large = json!({"too_large": true});
        let shaped = |mut v: Value| {
            usage::name_few_models(&mut v, w);
            // The title of a landing is its repository and number.
            cut_prose(&mut v, self.list == "unseen");
            v
        };
        let mut entries: Vec<Value> = page.entries.iter().cloned().map(shaped).collect();
        let hid = self.from.as_ref().is_some_and(|c| c.hid);
        let render = |entries: &[Value], whole: bool| {
            let shown = entries.iter().take_while(|e| **e != too_large).count();
            let last = entries.len().checked_sub(1).map(|n| &page.keys[n]);
            let more = page.more || entries.len() < page.keys.len();
            let next = last.filter(|_| more).map(|k| {
                Cursor {
                    of: asked(
                        self.list,
                        &self.flags,
                        self.task.as_deref(),
                        false,
                        self.path.is_none(),
                    ),
                    revision: page.revision.clone(),
                    after: Some(k.clone()),
                    hid: hid || shown < entries.len(),
                }
                .text()
            });
            let about = if whole {
                // The act of `about` reaches no entry the person was not shown, on this page or on
                // one before it.
                let reached = shown.checked_sub(1).filter(|_| !hid);
                shaped((page.about)(reached.map(|n| &page.keys[n])))
            } else {
                too_large.clone()
            };
            json!({"page_interface": PAGE_INTERFACE, "list": self.list, "read_at": read_at,
                   "total": page.total, "entries": entries, "next": next, "about": about})
            .to_string()
        };
        // The line end.
        let over = |text: &str| (text.len() + 1).saturating_sub(MAX_BYTES);
        let first = vec![too_large.clone(); entries.len().min(1)];
        let whole = over(&render(&first, true)) == 0;
        loop {
            let text = render(&entries, whole);
            let mut left = over(&text);
            if left == 0 {
                return text;
            }
            if entries.len() <= 1 {
                // Alone, so it is the entry: the rest fitted beside `too_large` above.
                if entries == first {
                    return text;
                }
                entries = first.clone();
                continue;
            }
            while left > 0 && entries.len() > 1 {
                let gone = entries.pop().map_or(0, |e| e.to_string().len() + 1);
                left = left.saturating_sub(gone);
            }
        }
    }
}

fn id_of(t: &Value) -> String {
    t["task_id"].as_str().unwrap_or("").to_string()
}

pub(crate) fn without(mut v: Value, keys: &[&str]) -> Value {
    if let Some(o) = v.as_object_mut() {
        for k in keys {
            o.remove(*k);
        }
    }
    v
}

fn cut_prose(v: &mut Value, title_names: bool) {
    match v {
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                if v.is_string() {
                    if PROSE.contains(&k.as_str()) && !(title_names && k == "title") {
                        usage::cut_text(v, TEXT_CHARS);
                    }
                } else {
                    cut_prose(v, title_names);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| cut_prose(v, title_names)),
        _ => {}
    }
}

/// The parts of a report, in the order a page gives them, each with the key of its note.
const REPORT: [(&str, &str); 3] = [("waiting", "ask"), ("unlanded", "why"), ("landed", "")];

fn report_lines(report: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for (part, note) in REPORT {
        for l in arr(&report[part]) {
            out.push(
                json!({"part": part, "issue": l["issue"], "pr": l["pr"], "text": l["text"],
                              "note": l[note]}),
            );
        }
    }
    out
}

pub(crate) fn report_about(report: &Value) -> Value {
    if !report.is_object() {
        return Value::Null;
    }
    let mut about = json!({"at": report["at"], "trigger": report["trigger"],
                           "reason": report["reason"], "language": report["language"]});
    for (part, _) in REPORT {
        about[format!("{part}_total")] = json!(arr(&report[part]).len());
    }
    about
}

/// `makiba screen page`: nothing on standard output but a whole answer.
pub(crate) fn main(
    task: Option<String>,
    lang: Option<String>,
    sample: bool,
    flags: PageFlags,
) -> ExitCode {
    if flags.id.is_some() || flags.interface.is_some() {
        let why = "page takes no --id or --interface".into();
        return finish(Err(Fail::Usage(why)));
    }
    if flags.list.as_deref() == Some(OPEN) {
        return finish(crate::screen_first::page(task, lang, sample, &flags));
    }
    let made = Call::new(task, lang, sample, flags)
        .map_err(Fail::Usage)
        .and_then(|call| {
            let (language, read_at) = match &call.path {
                Some(path) => status_local::language_and_now(path)?,
                None => ("en".into(), screen_sample::NOW.into()),
            };
            let now_ms = match call.path {
                Some(_) => crate::screen_verb::now_ms(),
                None => screen_sample::NOW_MS,
            };
            let w = Words::new(call.lang.as_deref().unwrap_or(&language));
            let page = call.page(&w, now_ms)?;
            Ok(call.answer(page, &read_at, &w))
        });
    finish(made)
}

/// Prints a whole answer, or nothing on standard output and the reason on the other.
pub(crate) fn finish(made: Result<String, Fail>) -> ExitCode {
    let (code, why) = match made {
        Ok(text) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(Fail::Unread(e)) => (ExitCode::FAILURE, e),
        Err(Fail::Usage(e)) => (kind(ErrorKind::Usage), format!("usage: {e}")),
        Err(Fail::Missing(e)) => (kind(ErrorKind::NotFound), format!("not_found: {e}")),
        Err(Fail::Changed) => (
            kind(ErrorKind::Stale),
            "stale: the list changed; read the model again, then its first page".into(),
        ),
    };
    eprintln!("makiba screen: {why}");
    code
}

fn kind(k: ErrorKind) -> ExitCode {
    crate::cli::exit(k.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(flags: PageFlags) -> Call {
        Call::new(None, None, true, flags).unwrap()
    }

    /// The answer of page `unseen` for the landings `rows`, two to a page.
    fn unseen(rows: &[(i64, Value)], from: Option<String>) -> Value {
        let c = call(PageFlags {
            list: Some("unseen".into()),
            project: Some("p".into()),
            limit: Some(2),
            from,
            ..Default::default()
        });
        let marks: Vec<Value> = rows.iter().map(|(m, _)| json!({"mark": m})).collect();
        let shown: Vec<&Value> = rows.iter().map(|(_, r)| r).collect();
        let read = json!({"slug": "p", "unseen": marks});
        let p = json!({"slug": "p", "unseen": {"count": rows.len(), "rows": shown,
                       "mark": {"key": "unseen.mark", "line": "a line"}}});
        let page = c.unseen("p".into(), &read, &p);
        serde_json::from_str(&c.answer(page, "", &Words::new("en"))).unwrap()
    }

    #[test]
    fn no_later_page_marks_a_landing_that_was_too_large_to_show() {
        let row = |title: &str| json!({"title": title});
        let rows = [
            (1, row("a")),
            (2, row(&"b".repeat(MAX_BYTES))),
            (3, row("c")),
            (4, row("d")),
            (5, row("e")),
        ];
        let mut from = None;
        let mut given = Vec::new();
        let mut lines = Vec::new();
        loop {
            let v = unseen(&rows, from);
            given.extend(arr(&v["entries"]).to_vec());
            lines.push(v["about"]["mark"]["line"].clone());
            from = v["next"].as_str().map(String::from);
            if from.is_none() {
                break;
            }
        }
        let many: Vec<bool> = given.iter().map(|e| e["too_large"] == true).collect();
        assert_eq!(many, [false, true, false, false, false]);
        // The first landing may be marked, and nothing past the one not shown, on any page.
        assert_eq!(lines[0], screen::seen_line(1, "p"));
        assert!(lines.len() > 1);
        assert!(lines[1..].iter().all(Value::is_null), "{lines:?}");
    }

    #[test]
    fn the_files_of_a_landing_are_held_to_their_bytes_as_printed() {
        // Entries of 100 bytes with their comma: 600 of them would be 60,001 bytes as a list.
        let path = "x".repeat(100 - 1 - json!({"path": ""}).to_string().len());
        let files = vec![json!({"path": path}); 700];
        let v = unseen(&[(1, json!({"title": "a", "files": files}))], None);
        let e = &v["entries"][0];
        assert_eq!(arr(&e["files"]).len(), 599);
        assert!(e["files"].to_string().len() <= FILES_BYTES);
        assert_eq!(e["files_total"], json!(700));
    }

    #[test]
    fn what_a_page_shows_of_approved_work_is_in_its_revision() {
        // The sample's first range has the landed #10 of task r1-10, its second one the left out #51.
        let start = |status: &Value, list: &str, now_ms: i64, lang: &str| {
            let range = if list == "items" { 0 } else { 1 };
            let model = screen::model(status, now_ms, &Words::new(lang));
            model["ranges"][range]["page_from"][list].clone()
        };
        let now = screen_sample::NOW_MS;
        let words = |issue: i64, title: &str| {
            json!([{"repo": "Sample-Org/sample-a", "issue": issue, "language": "en",
                    "for_title": title, "title": "In my words", "summary": "s"},
                   {"repo": "Sample-Org/sample-b", "issue": issue, "language": "en",
                    "for_title": title, "title": "In my words", "summary": "s"}])
        };
        let states = json!([{"task_id": "r1-10", "states": ["in_progress", "failed"]}]);
        let extended = json!([{"task_id": "r1-10", "count": 1}]);
        let first = json!({"items": "/ranges/0", "not_now": "/ranges/1"});
        for (list, at, v, stale) in [
            ("items", "/items/0/title", json!("New"), true),
            ("items", "/items/0/why", json!("y"), true),
            ("items", "/items/0/pr", json!(3), true),
            // An event that came late to a finished task changes no item, but the row of one.
            ("items", "task_states", states, true),
            ("items", "review_extensions", extended, true),
            ("items", "issue_words", words(10, "Sample issue 10"), true),
            // The words of an Issue no page of the list shows, and a read that changed nothing.
            ("items", "issue_words", words(99, "Sample issue 99"), false),
            ("items", "/read_id", json!(8), false),
            ("not_now", "/read_id", json!(8), true),
            ("not_now", "issue_words", words(51, "Sample issue 51"), true),
            // Approved between two pages: there is no proposal to page any more.
            ("not_now", "/status", json!("active"), true),
        ] {
            let mut status = screen_sample::status();
            let before = start(&status, list, now, "en");
            assert!(before.is_string());
            if at.starts_with('/') {
                let of = first[list].as_str().unwrap();
                *status.pointer_mut(&format!("{of}{at}")).unwrap() = v;
            } else {
                status[at] = v;
            }
            let after = start(&status, list, now, "en");
            assert_eq!(before != after, stale, "{list} {at}");
        }
        let status = screen_sample::status();
        for list in ["items", "not_now"] {
            let before = start(&status, list, now, "en");
            assert_eq!(before, start(&status, list, now + 7_200_000, "en"));
        }
        // The words of the places are in the language of the screen.
        let before = start(&status, "items", now, "en");
        assert_ne!(before, start(&status, "items", now, "ja"));
        // A title shown in one language only.
        let mut status = screen_sample::status();
        status["issue_words"] = words(51, "Sample issue 51");
        let before = start(&status, "not_now", now, "en");
        assert_ne!(before, start(&status, "not_now", now, "ja"));
    }

    #[test]
    fn a_task_whose_id_is_masked_has_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let w = crate::db::writer::StateWriter::open(&path).unwrap();
        let key = crate::daemon::door::issue_key(
            &w,
            crate::spec::Role::Curator,
            crate::spec::AGENT_CURATOR,
            None,
            None,
        )
        .unwrap();
        let named = format!("t-{key}");
        for (n, task) in [named.as_str(), "t-2"].into_iter().enumerate() {
            w.conn()
                .execute(
                    "INSERT INTO usage_calls (call_id, task_id, role, model, at)
                     VALUES (?1, ?2, 'worker', 'm', ?3)",
                    rusqlite::params![format!("c{n}"), task, format!("2026-11-24T10:0{n}:00.000Z")],
                )
                .unwrap();
        }
        let mut c = call(PageFlags {
            list: Some("tasks".into()),
            ..Default::default()
        });
        c.path = Some(path);
        let words = Words::new("en");
        let page = c.tasks(&words).unwrap();
        let ids: Vec<&Value> = page.entries.iter().map(|e| &e["task_id"]).collect();
        assert_eq!(ids, ["t-2", "t-<key>"]);
        // The screen asks for its pages by the id it was shown.
        w.ensure_project("p", None, None).unwrap();
        w.conn()
            .execute(
                "INSERT INTO runs (task_id, project_id, pattern, title)
                 VALUES (?1, (SELECT id FROM projects), 'B', 'T')",
                [&named],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO events (kind, actor, run_id, payload_json)
                 VALUES ('worker_reported', 'makibad', (SELECT id FROM runs), '{}')",
                [],
            )
            .unwrap();
        c.task = Some("t-<key>".into());
        let about = (c.rounds(&words).unwrap().about)(None);
        assert_eq!(about["calls"], json!(1));
        assert_eq!(c.history(&words).unwrap().total, 1);
        c.task = Some("u-<key>".into());
        assert!(matches!(c.history(&words), Err(Fail::Missing(_))));
        // A task with recorded calls and no run has no event, and is a task all the same.
        c.task = Some("t-2".into());
        assert_eq!(c.history(&words).unwrap().total, 0);
        // Its calls and its landing are its clause's.
        for (kind, payload) in [
            ("delegate_sent", r#"{"goal_clause": 7}"#),
            ("pr_merged", r#"{"repo": "example-org/widget", "pr": 9}"#),
        ] {
            w.conn()
                .execute(
                    "INSERT INTO events (kind, actor, run_id, payload_json)
                     VALUES (?1, 'makibad', (SELECT id FROM runs), ?2)",
                    [kind, payload],
                )
                .unwrap();
        }
        let all = c.clauses(&words).unwrap().entries;
        let of = all.iter().find(|e| e["clause"] == 7).unwrap();
        assert_eq!((&of["calls"], &of["prs_total"]), (&json!(1), &json!(1)));
        c.flags.clause = Some("7".into());
        c.flags.project = Some("p".into());
        assert_eq!(c.prs(&words).unwrap().total, 1);
        // Two tasks shown by one id: neither is taken for the other.
        w.conn()
            .execute(
                "INSERT INTO usage_calls (call_id, task_id, role, model, at)
                 VALUES ('c9', 't-<key>', 'worker', 'm', '2026-11-24T11:00:00.000Z')",
                [],
            )
            .unwrap();
        c.task = Some("t-<key>".into());
        assert!(matches!(c.rounds(&words), Err(Fail::Missing(_))));
        assert!(matches!(c.history(&words), Err(Fail::Missing(_))));
    }

    #[test]
    fn a_cursor_of_the_sample_is_none_of_the_live_record() {
        let flags = |from: Option<String>| PageFlags {
            list: Some("unseen".into()),
            project: Some("sample-a".into()),
            limit: Some(1),
            from,
            ..Default::default()
        };
        for sample in [true, false] {
            let cursor = Cursor {
                of: asked("unseen", &flags(None), None, false, sample),
                revision: None,
                after: Some(at(1)),
                hid: false,
            };
            let given = |s: bool| Call::new(None, None, s, flags(Some(cursor.text()))).is_ok();
            assert!(given(sample) && !given(!sample));
        }
    }
}
