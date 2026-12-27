//! Interface 4 of the screen's model (Issue 2836): a first answer that does not grow with the
//! record and has a bound of its own. Three calls share this module:
//!
//! - `makiba screen model --interface 4`: at most `ANSWER_BYTES`. What the person opens later is
//!   read by page (`screen_page`), and a list of what is open is given from its first entry as far
//!   as the room goes, with `<name>_total`, `<name>_left_out` and `<name>_next` beside it.
//! - `makiba screen page --list open --of <name>`: the entries after a cursor, whole.
//! - `makiba screen entry --of <name> --id <id>`: one entry whole, for the person's shell, with
//!   the commands that act on it.
//!
//! All three are made from one model, that of interface 3 before anything is cut
//! (`screen::model_with`), so that every row, count and word is the same; `first_form` turns an
//! entry into its form here. An entry is judged by its own size, never by what stands beside it: a
//! screen is told the same of it by the answer and by the page.

use crate::cli::PageFlags;
use crate::screen::{self, Words, unseen_counted};
use crate::screen_page::{Cursor, Fail, OPEN, PAGE_INTERFACE, arr, at, digest, report_about};
use crate::screen_usage::{self as usage, cut_text};
use crate::{screen_sample, status_local};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

pub const INTERFACE: i64 = 4;

/// The most bytes the answer, and a page of `open`, prints, its line end included.
pub const ANSWER_BYTES: usize = 2_000_000;

/// The most bytes the entries of all lists together take, the comma after each included. The rest
/// is for what stands around them, whose size this does not depend on.
pub const ENTRIES_BYTES: usize = 1_900_000;

/// The lists of what is open, by their place in the model, in the order they are filled.
pub const LISTS: [&str; 19] = [
    "answers.entries",
    "merges",
    "hand_merges",
    "setups",
    "requests",
    "band.rows",
    "failures.rows",
    "ranges",
    "one_off",
    "usage.running",
    "pull_requests",
    "projects",
    "settings.main",
    "settings.rest",
    "ready.needs_person",
    "ready.rows",
    "ready.held",
    "ready.not_ready",
    "ready.unranked",
];

/// The most names a list of names gives, and the most bytes of a name that is given at all: a name
/// is never shortened, or it would name something else.
const NAMES: usize = 50;
const NAME_BYTES: usize = 200;
/// The most projects the fold line of the failures names.
const STUCK_NAMES: usize = 5;
/// The most characters of the title that stands for a text or a name not given.
const TITLE_CHARS: usize = 200;
/// The most characters of a text that stands around the lists: more than `STUCK_NAMES` names take.
const TEXT_CHARS: usize = 2_000;
/// The most cells of a range's bar; one of more is not given.
const BAR_CELLS: usize = 16;

/// What a call is made from.
struct Source {
    status: Value,
    now_ms: i64,
    read_at: String,
    words: Words,
    sample: bool,
    /// The language the call named.
    lang: Option<String>,
}

impl Source {
    fn read(lang: Option<String>, sample: bool, with_usage: bool) -> Result<Source, String> {
        if sample {
            return Ok(Source {
                status: screen_sample::status(),
                now_ms: screen_sample::NOW_MS,
                read_at: screen_sample::NOW.into(),
                words: Words::new(lang.as_deref().unwrap_or("en")),
                sample,
                lang,
            });
        }
        let path = crate::daemon::state_dir().join("state.db");
        let status = status_local::read_first(&path, with_usage)?;
        let own = status["conversation_language"].as_str().unwrap_or("en");
        Ok(Source {
            words: Words::new(lang.as_deref().unwrap_or(own)),
            now_ms: crate::screen_verb::now_ms(),
            read_at: status["read_at"].as_str().unwrap_or_default().into(),
            status,
            sample,
            lang,
        })
    }

    /// The command that prints an entry whole, as this call would have given it.
    fn entry_command(&self, name: &str, id: &str) -> String {
        let mut line = format!("makiba screen entry --of {name} --id {id}");
        if self.sample {
            line.push_str(" --sample");
        }
        // Only what looks like a language code goes into a line for a shell.
        let code = |l: &&str| l.len() <= 16 && l.chars().all(|c| c.is_ascii_alphanumeric());
        if let Some(l) = self.lang.as_deref().filter(code).filter(|l| !l.is_empty()) {
            line.push_str(&format!(" --lang {l}"));
        }
        line
    }
}

/// One entry of a list.
struct Item {
    /// In the form of interface 4, whole. A setting has its `project`, as a page gives it.
    entry: Value,
    /// What stands for it within its list, the same in every read while it is the same one.
    id: String,
    /// Of a setting: its group's place and the group's project, none for the organization's.
    group: usize,
    project: Option<String>,
}

/// The model without the entries of its lists, and the lists.
struct Made {
    model: Value,
    lists: Vec<(&'static str, Vec<Item>)>,
}

/// An entry as it is given: itself, or what stands for one that is too large; and its size.
struct Given {
    entry: Value,
    size: usize,
}

// ---- the lists -----------------------------------------------------------------------------------

/// The place of the list `name` in the model: what holds it, and its key there.
fn place(name: &str) -> (String, &str) {
    match name.rsplit_once('.') {
        Some((of, key)) => (format!("/{of}"), key),
        None => (String::new(), name),
    }
}

fn make(src: &Source) -> Made {
    let w = &src.words;
    let mut model = screen::model_with(&src.status, src.now_ms, w, |_| {
        usage::first_part(&src.status, w)
    });
    say_unread(&src.status, &mut model);
    cut_names(&mut model, w);
    let lists = LISTS
        .into_iter()
        .map(|name| (name, items(name, taken(name, &mut model), w)))
        .collect();
    cut_texts(&mut model);
    Made { model, lists }
}

/// Holds each text around the lists, which the record gives no length, to a bound: the name of the
/// organization as that of a project, every other one cut where it is read. The lists are taken
/// out of `model` before: no entry's text is cut here.
fn cut_texts(model: &mut Value) {
    fn cut(v: &mut Value) {
        match v {
            Value::Object(o) => o.values_mut().for_each(cut),
            Value::Array(a) => a.iter_mut().for_each(cut),
            _ => {
                cut_text(v, TEXT_CHARS);
            }
        }
    }
    let name = model["top"]["organization"].as_str().map(String::from);
    if let Some(name) = name.filter(|n| n.len() > NAME_BYTES) {
        model["top"]["organization"] = Value::Null;
        model["top"]["organization_title"] = json!(beginning(&name));
    }
    cut(model);
}

/// Issue 2836: a project whose landings, and approved work whose report, could not be read says so
/// itself: `pages.unread` names only some.
fn say_unread(status: &Value, model: &mut Value) {
    let unread: HashSet<&str> = arr(&status["projects"])
        .iter()
        .filter(|p| p["unseen_unread"] == true)
        .filter_map(|p| p["slug"].as_str())
        .collect();
    for p in model["projects"].as_array_mut().into_iter().flatten() {
        if p["slug"].as_str().is_some_and(|s| unread.contains(s)) {
            p["unseen_unread"] = json!(true);
        }
    }
    // The model's ranges are those of the read, in its order.
    let ranges = model["ranges"].as_array_mut().into_iter().flatten();
    for (read, r) in arr(&status["ranges"]).iter().zip(ranges) {
        if read["report_unread"] == true {
            r["report_unread"] = json!(true);
        }
    }
}

/// Holds what stands around the lists to a bound: counts in place of rows given twice, and a few
/// of the names with their number.
fn cut_names(model: &mut Value, w: &Words) {
    let shown = arr(&model["failures"]["shown"]).len();
    let words = &model["failures"]["words"]["more_stuck"];
    if words.is_string() {
        let rows = arr(&model["failures"]["rows"]);
        model["failures"]["words"]["more_stuck"] = json!(more_stuck(&rows[shown..], w));
    }
    model["failures"]["shown"] = json!(shown);
    model["band"]["shown"] = json!(arr(&model["band"]["shown"]).len());

    let itself = |v: &Value| v.as_str().map_or(0, str::len);
    few(&mut model["top"], "needs_you_in", itself);
    few(&mut model["views"]["pull_requests"], "mark_names", itself);
    few(&mut model["pages"], "unread", |v| itself(&v["project"]));
    // A scan names at most four of its reads; the record holds that field to no form.
    let cut = arr(&model["ready"]["truncated"]);
    if cut.len() > NAMES || cut.iter().any(|v| itself(v) > NAME_BYTES) {
        few(&mut model["ready"], "truncated", itself);
    }
    if let Some(all) = model["top"]["failed_in"].as_object() {
        let mut most: Vec<(&String, &Value)> = all.iter().collect();
        most.sort_by_key(|(name, count)| (Reverse(count.as_i64()), *name));
        let total = most.len();
        let given: serde_json::Map<String, Value> = most
            .into_iter()
            .filter(|(name, _)| name.len() <= NAME_BYTES)
            .take(NAMES)
            .map(|(name, count)| (name.clone(), count.clone()))
            .collect();
        model["top"]["failed_in"] = Value::Object(given);
        model["top"]["failed_in_total"] = json!(total);
    }
    if let Some(lists) = model["pages"]["lists"].as_array_mut() {
        lists.push(json!(OPEN));
    }
    if model["usage"].is_object() {
        usage::name_few_models(&mut model["usage"]["overhead"], w);
    }
}

/// Keeps the first `NAMES` of the list `key` of `v` whose name, of `bytes` bytes, can be given;
/// `<key>_total` counts them all.
fn few(v: &mut Value, key: &str, bytes: impl Fn(&Value) -> usize) {
    let Some(all) = v[key].as_array_mut() else {
        return;
    };
    let total = all.len();
    all.retain(|name| bytes(name) <= NAME_BYTES);
    all.truncate(NAMES);
    v[format!("{key}_total")] = json!(total);
}

/// The words for the stuck rows among those past the fold: a few of their projects by name, and
/// how many more there are, one whose name is too long to give among them.
fn more_stuck(rows: &[Value], w: &Words) -> String {
    let stuck: Vec<&Value> = rows.iter().filter(|r| r["unattended"] == true).collect();
    let mut known = HashSet::new();
    let projects: Vec<&str> = stuck
        .iter()
        .filter_map(|r| r["project"].as_str())
        .filter(|p| known.insert(*p))
        .collect();
    let mut named: Vec<String> = projects
        .iter()
        .filter(|p| p.len() <= NAME_BYTES)
        .take(STUCK_NAMES)
        .map(|p| p.to_string())
        .collect();
    let more = projects.len() - named.len();
    if more > 0 {
        named.push(w.fill("list.more", &[("n", more.to_string())]));
    }
    let named = ("x", named.join(", "));
    w.fill("fail.fold_stuck", &[("n", stuck.len().to_string()), named])
}

/// The entries of the list `name`, taken out of the model, each with the place and the project of
/// its group (`settings`).
fn taken(name: &str, model: &mut Value) -> Vec<(Value, usize, Option<String>)> {
    let (of, key) = place(name);
    let take = |v: &mut Value| match v.get_mut(key).map(Value::take) {
        Some(Value::Array(all)) => all,
        _ => Vec::new(),
    };
    let Some(holder) = model.pointer_mut(&of) else {
        return Vec::new();
    };
    if of != "/settings" {
        return take(holder).into_iter().map(|e| (e, 0, None)).collect();
    }
    let mut out = Vec::new();
    let groups = holder["groups"].as_array_mut().into_iter().flatten();
    for (place, group) in groups.enumerate() {
        let project = group["project"].as_str().map(String::from);
        out.extend(take(group).into_iter().map(|e| (e, place, project.clone())));
    }
    out
}

fn items(name: &str, all: Vec<(Value, usize, Option<String>)>, w: &Words) -> Vec<Item> {
    let mut equal: HashMap<String, usize> = HashMap::new();
    all.into_iter()
        .map(|(entry, group, project)| {
            let same = identity(name, &entry, project.as_deref());
            // Entries with one identity are told apart by their order.
            let before = equal.entry(same.to_string()).or_default();
            let id = digest(&json!([name, same, *before]));
            *before += 1;
            let mut entry = first_form(name, entry, w);
            if name.starts_with("settings.") {
                name_project(&mut entry, project.as_deref());
            }
            Item {
                entry,
                id,
                group,
                project,
            }
        })
        .collect()
}

/// What makes an entry of interface 3 the same one in the next read, whatever its language and
/// whatever else changed inside it. An Issue in `ready` has no id of its own: the facts below tell
/// it, so one with another title or clause is another entry, and one with another size or other
/// blockers is the same (docs/screen-model-fields.md, "Page `open`").
fn identity(name: &str, e: &Value, project: Option<&str>) -> Value {
    match name {
        "setups" => json!([e["repo"], e["read"]]),
        "requests" => e["key"].clone(),
        "band.rows" | "failures.rows" => {
            json!([
                e["kind"],
                e["task_id"],
                e["project"],
                e["since"],
                e["reason"]
            ])
        }
        "one_off" | "usage.running" => e["task_id"].clone(),
        "pull_requests" => json!([e["repo"], e["pr"], e["task_id"]]),
        "projects" => e["slug"].clone(),
        "settings.main" | "settings.rest" => json!([project, e["key"]]),
        _ if name.starts_with("ready.") => {
            // The title as it is recorded: the person's own is in one language.
            let title = e.get("original").unwrap_or(&e["title"]);
            json!([
                title,
                e["repo"],
                e["issue"],
                e["project"],
                e["projects"],
                e["kind"],
                e["reason"],
                e["range_id"],
                e["clause_id"],
                e["what"]
            ])
        }
        _ => e["id"].clone(),
    }
}

/// An entry of interface 3 as interface 4 gives it: without what grows with the record, which a
/// page of its own gives.
fn first_form(name: &str, mut e: Value, w: &Words) -> Value {
    match name {
        "ranges" => {
            let items = e["items"].as_array().map_or(0, Vec::len);
            if let Some(o) = e.as_object_mut() {
                o.remove("items");
            }
            for g in e["groups"]["folded"].as_array_mut().into_iter().flatten() {
                if let Some(o) = g.as_object_mut() {
                    o.remove("issues");
                }
            }
            if items > BAR_CELLS {
                e["row"]["bar"] = Value::Null;
            }
            e["report"] = report_about(&e["report"]);
            if let Some(p) = e["proposal"].as_object_mut() {
                let left = p.remove("not_now").unwrap_or_default();
                p.insert("not_now_total".into(), json!(arr(&left).len()));
            }
        }
        "projects" => {
            if let Some(count) = e["unseen"]["count"].as_u64() {
                e["unseen"] = unseen_counted(w, count);
            }
        }
        _ => {}
    }
    usage::name_few_models(&mut e, w);
    e
}

/// Sets the `project` of a group of settings, or of a setting on a page. makiba holds a project's
/// name to no length, so one that is too long is null here, with its beginning beside it.
fn name_project(v: &mut Value, project: Option<&str>) {
    let short = project.filter(|p| p.len() <= NAME_BYTES);
    v["project"] = json!(short);
    if let Some(p) = project.filter(|_| short.is_none()) {
        v["project_title"] = json!(beginning(p));
    }
}

/// What stands beside a name that is too long to give.
fn beginning(name: &str) -> String {
    name.chars().take(TITLE_CHARS).collect()
}

/// A group of settings with none of its rows.
fn empty_group(project: Option<&str>) -> Value {
    let mut group = json!({"main": [], "rest": []});
    name_project(&mut group, project);
    group
}

// ---- the size of an entry ------------------------------------------------------------------------

/// What `v` takes in a list: its text and the comma after it.
fn bytes(v: &Value) -> usize {
    v.to_string().len() + 1
}

/// The most bytes `entry` can take, in the answer or on a page. A setting is counted with a group
/// of its own. A project is counted with a number of landings of 20 digits: that number is all an
/// entry holds of the older record, and it is not to push another entry out as it grows.
fn size(name: &str, entry: &Value, item: &Item, w: &Words) -> usize {
    match name {
        "settings.main" | "settings.rest" => {
            bytes(entry) + bytes(&empty_group(item.project.as_deref()))
        }
        "projects" if entry.get("unseen").is_some() => {
            let longest = unseen_counted(w, u64::MAX);
            bytes(entry) - bytes(&entry["unseen"]) + bytes(&longest)
        }
        _ => bytes(entry),
    }
}

/// The entry of `item` in the list `name`, or what stands for it where it is too large.
fn given(name: &str, item: &Item, src: &Source) -> Given {
    let whole = size(name, &item.entry, item, &src.words);
    if whole <= ENTRIES_BYTES {
        return Given {
            entry: item.entry.clone(),
            size: whole,
        };
    }
    let mut title = title(name, &item.entry);
    cut_text(&mut title, TITLE_CHARS);
    let line = src.entry_command(name, &item.id);
    let mut entry = json!({
        "too_large": true, "kind": kind(name, &item.entry), "title": title, "id": item.id,
        "words": src.words.fill("too_large.words", &[("x", line)]),
    });
    if name.starts_with("settings.") {
        name_project(&mut entry, item.project.as_deref());
    }
    let size = size(name, &entry, item, &src.words);
    Given { entry, size }
}

fn kind(name: &str, e: &Value) -> &'static str {
    match name {
        // Neither takes a yes or a no.
        "answers.entries" if e["shell"].is_object() || e["lines"]["yes"].is_null() => "step",
        "answers.entries" => "question",
        "merges" => "merge",
        "hand_merges" => "hand_merge",
        "setups" => "setup",
        "requests" => "request",
        "band.rows" | "failures.rows" => "failure",
        "ranges" if e["proposal"].is_object() => "proposal",
        "ranges" => "range",
        "one_off" | "usage.running" => "task",
        "pull_requests" => "pull_request",
        "projects" => "project",
        "settings.main" | "settings.rest" => "setting",
        _ => "issue",
    }
}

/// What tells the person which entry it is: the first of its names that is there.
fn title(name: &str, e: &Value) -> Value {
    let of_pr = match (e["repo"].as_str(), e["pr"].as_i64()) {
        (Some(repo), Some(pr)) => json!(format!("{repo}#{pr}")),
        _ => Value::Null,
    };
    let names = match name {
        "answers.entries" | "ranges" => vec![&e["heading"]],
        "merges" | "hand_merges" => vec![&of_pr, &e["row"]["title"]],
        "setups" => vec![&e["repo"]],
        "requests" => vec![&e["key"]],
        "band.rows" | "failures.rows" => vec![&e["row"]["title"], &e["words"]],
        "one_off" | "usage.running" => vec![&e["title"], &e["task_id"]],
        "pull_requests" => vec![&e["title"], &of_pr],
        "projects" => vec![&e["slug"]],
        "settings.main" | "settings.rest" => vec![&e["name"]],
        _ => vec![&e["title"], &e["ref"], &e["projects"][0], &e["words"]],
    };
    let there = |v: &&Value| v.as_str().is_some_and(|t| !t.is_empty());
    names.into_iter().find(there).cloned().unwrap_or_default()
}

// ---- the answer ----------------------------------------------------------------------------------

/// The state of a list: any entry that came, went or moved makes another.
fn revision(items: &[Item]) -> String {
    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    digest(&json!(ids))
}

/// What a cursor of the list `name` is bound to.
fn bound_to(name: &str, sample: bool) -> String {
    digest(&json!([sample, OPEN, name]))
}

/// The cursor of the page that goes on after the first `count` entries of the list.
fn cursor(name: &str, count: usize, revision: &str, sample: bool) -> String {
    Cursor {
        of: bound_to(name, sample),
        revision: Some(revision.into()),
        after: Some(at(count)),
        hid: false,
    }
    .text()
}

/// `makiba screen model --interface 4`: the whole text of the answer.
pub(crate) fn answer(lang: Option<String>, sample: bool) -> Result<String, Fail> {
    let src = Source::read(lang, sample, true)?;
    Ok(answer_of(&src)?)
}

fn answer_of(src: &Source) -> Result<String, String> {
    let Made { mut model, lists } = make(src);
    let revisions: Vec<String> = lists.iter().map(|(_, items)| revision(items)).collect();
    // What stands around the entries, its numbers and cursors at their longest.
    for ((name, items), revision) in lists.iter().zip(&revisions) {
        let next = json!(cursor(name, items.len(), revision, src.sample));
        beside(&mut model, name, items.len(), items.len(), next);
    }
    if model["settings"].is_object() {
        model["settings"]["groups"] = json!([]);
    }
    let text = |model: &Value| json!({"interface": INTERFACE, "model": model}).to_string();
    let around = text(&model).len() + 1;
    let mut room = ANSWER_BYTES
        .checked_sub(around)
        .ok_or("the model is too large without any entry of its lists")?
        .min(ENTRIES_BYTES);

    let mut groups: BTreeMap<usize, Value> = BTreeMap::new();
    for ((name, items), revision) in lists.iter().zip(&revisions) {
        let mut entries = Vec::new();
        for item in items {
            let one = given(name, item, src);
            if one.size > room {
                break;
            }
            room -= one.size;
            entries.push(one.entry);
        }
        let left = items.len() - entries.len();
        let next = (left > 0).then(|| cursor(name, entries.len(), revision, src.sample));
        beside(&mut model, name, items.len(), left, json!(next));
        let (of, key) = place(name);
        if of == "/settings" {
            // Its project stands once, on the group.
            for (mut row, item) in entries.into_iter().zip(items) {
                if let Some(o) = row.as_object_mut() {
                    o.remove("project");
                    o.remove("project_title");
                }
                let group = groups
                    .entry(item.group)
                    .or_insert_with(|| empty_group(item.project.as_deref()));
                if let Some(rows) = group[key].as_array_mut() {
                    rows.push(row);
                }
            }
        } else if let Some(list) = model.pointer_mut(&of).and_then(|v| v.get_mut(key)) {
            *list = Value::Array(entries);
        }
    }
    if model["settings"].is_object() {
        model["settings"]["groups"] = groups.into_values().collect();
    }
    Ok(text(&model))
}

/// Sets what stands beside the list `name`: how many it has, how many of them are left out, and
/// the page that goes on after the ones given. The list itself is empty where it was taken out.
fn beside(model: &mut Value, name: &str, total: usize, left: usize, next: Value) {
    let (of, key) = place(name);
    let Some(holder) = model.pointer_mut(&of).filter(|v| v.is_object()) else {
        return;
    };
    if let Some(list) = holder.get_mut(key) {
        *list = json!([]);
    }
    holder[format!("{key}_total")] = json!(total);
    holder[format!("{key}_left_out")] = json!(left);
    holder[format!("{key}_next")] = next;
}

// ---- a page, and one entry -----------------------------------------------------------------------

/// The list `--of` names.
fn named(flags: &PageFlags, part: &str) -> Result<&'static str, Fail> {
    let of = flags.of.as_deref();
    let of = of.ok_or_else(|| Fail::Usage(format!("{part} names a list with --of")))?;
    LISTS.into_iter().find(|l| *l == of).ok_or_else(|| {
        let known = LISTS.join(", ");
        Fail::Usage(format!("no list {of:?} of what is open: {known}"))
    })
}

fn list_of(name: &str, src: &Source) -> Vec<Item> {
    let lists = make(src).lists;
    let found = lists.into_iter().find(|(n, _)| *n == name);
    found.map(|(_, items)| items).unwrap_or_default()
}

/// Whether the entries of the list are made from the recorded calls.
fn needs_usage(name: &str) -> bool {
    matches!(name, "ranges" | "usage.running")
}

/// `makiba screen page --list open --of <name>`: the entries after the cursor while they fit.
pub(crate) fn page(
    task: Option<String>,
    lang: Option<String>,
    sample: bool,
    flags: &PageFlags,
) -> Result<String, Fail> {
    let name = named(flags, "the list open")?;
    let taken = PageFlags {
        list: flags.list.clone(),
        of: flags.of.clone(),
        limit: flags.limit,
        from: flags.from.clone(),
        ..Default::default()
    };
    if task.is_some() || *flags != taken {
        let why = "the list open takes --of, --from and --limit";
        return Err(Fail::Usage(why.into()));
    }
    let from = match flags.from.as_deref() {
        None => None,
        Some(t) => {
            let c = Cursor::parse(t);
            let c = c.ok_or_else(|| Fail::Usage("--from is no cursor of this makiba".into()))?;
            let start = c.after.as_ref().and_then(|k| usize::try_from(k.0).ok());
            match start.filter(|_| c.of == bound_to(name, sample)) {
                Some(start) => Some((start, c.revision)),
                None => return Err(Fail::Usage("--from is the cursor of another list".into())),
            }
        }
    };
    let src = Source::read(lang, sample, needs_usage(name))?;
    let items = list_of(name, &src);
    let now = revision(&items);
    let start = match from {
        None => 0,
        Some((start, Some(then))) if then == now && start <= items.len() => start,
        Some(_) => return Err(Fail::Changed),
    };
    let mut room = ENTRIES_BYTES;
    let mut entries = Vec::new();
    let most = flags.limit.map_or(usize::MAX, |n| n as usize);
    for item in items[start..].iter().take(most) {
        let one = given(name, item, &src);
        if one.size > room {
            break;
        }
        room -= one.size;
        entries.push(one.entry);
    }
    let end = start + entries.len();
    let next = (end < items.len()).then(|| cursor(name, end, &now, sample));
    Ok(
        json!({"page_interface": PAGE_INTERFACE, "list": OPEN, "read_at": src.read_at,
               "total": items.len(), "entries": entries, "next": next, "about": null})
        .to_string(),
    )
}

/// `makiba screen entry`: one entry whole, and the commands that act on what is printed.
pub(crate) fn entry(lang: Option<String>, sample: bool, flags: &PageFlags) -> Result<String, Fail> {
    let name = named(flags, "entry")?;
    let taken = PageFlags {
        of: flags.of.clone(),
        id: flags.id.clone(),
        ..Default::default()
    };
    let Some(id) = flags.id.as_deref().filter(|_| *flags == taken) else {
        return Err(Fail::Usage(
            "entry takes --of and --id, and needs both".into(),
        ));
    };
    let src = Source::read(lang, sample, needs_usage(name))?;
    let item = list_of(name, &src).into_iter().find(|i| i.id == id);
    let mut item = item.ok_or_else(|| Fail::Missing(format!("no entry {id:?} in {name}")))?;
    show_version(&mut item.entry);
    let commands = commands(name, &item, arr(&src.status["setups"]));
    let v = json!({"interface": INTERFACE, "of": name, "entry": item.entry,
                   "commands": commands});
    serde_json::to_string_pretty(&v).map_err(|e| Fail::Unread(e.to_string()))
}

/// Binds each answer line of the entry to the version printed with it: a line that is run answers
/// the text the person read, or is refused.
fn show_version(entry: &mut Value) {
    let Some(version) = entry["version"].as_str().map(String::from) else {
        return;
    };
    let lines = entry.get_mut("lines").and_then(Value::as_object_mut);
    for line in lines.into_iter().flat_map(|o| o.values_mut()) {
        if let Some(l) = line.as_str().filter(|l| l.starts_with("makiba answer ")) {
            *line = json!(format!("{l} --shown {version}"));
        }
    }
}

/// The lines that act on the entry, as its own controls give them; none is offered here that they
/// do not offer. Abandoning a task is left out: its line waits for a typed confirmation, and the
/// command itself would not ask.
fn commands(name: &str, item: &Item, setups: &[Value]) -> Vec<Value> {
    let e = &item.entry;
    let confirmed = |control: &Value| {
        let typed = control["confirm"]["id"].as_str().unwrap_or_default();
        screen::confirmed(control, typed)
    };
    let lines = |keys: &[&str]| keys.iter().map(|k| e["lines"][*k].clone()).collect();
    let mut out: Vec<Value> = match name {
        "answers.entries" => {
            let mut out = vec![e["shell"]["command"].clone()];
            out.extend::<Vec<Value>>(lines(&["yes", "no", "explain"]));
            out.push(confirmed(&e["resume"]));
            out
        }
        "merges" => vec![confirmed(&e["approve"]), e["lines"]["explain"].clone()],
        "setups" => vec![screen::setup_line(&e["approve"], setups)],
        "band.rows" | "failures.rows" => {
            let controls = arr(&e["controls"]).iter();
            controls.map(|c| c["line"].clone()).collect()
        }
        "ranges" => {
            let mut out = vec![confirmed(&e["approve"])];
            out.extend::<Vec<Value>>(lines(&["hold", "resume", "end"]));
            out
        }
        "settings.main" | "settings.rest" => {
            let sent = e["confirm"].is_object()
                || arr(&e["choices"]).iter().any(|c| c["line"].is_string());
            let key = e["key"].as_str().filter(|_| sent);
            let project = item.project.as_deref();
            key.map(|k| json!(screen::config_line(k, "<value>", project)))
                .into_iter()
                .collect()
        }
        "ready.rows" => {
            let of = arr(&e["lines"]).iter();
            of.map(|l| l["line"].clone()).collect()
        }
        _ => Vec::new(),
    };
    out.retain(Value::is_string);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_of_an_entry_too_large_reads_what_its_call_read() {
        let mut src = Source::read(Some("ja".into()), true, true).unwrap();
        for p in src.status["pending"].as_array_mut().unwrap() {
            p["question"] = json!("x".repeat(ENTRIES_BYTES));
        }
        let answer = answer_of(&src).unwrap();
        assert!(answer.len() < ANSWER_BYTES);
        let v: Value = serde_json::from_str(&answer).unwrap();
        let entries = arr(&v["model"]["answers"]["entries"]);
        let e = entries.iter().find(|e| e["too_large"] == true).unwrap();
        let line = format!(
            "makiba screen entry --of answers.entries --id {} --sample --lang ja",
            e["id"].as_str().unwrap()
        );
        assert!(e["words"].as_str().unwrap().ends_with(&line));

        // What is no code of a language goes into no line for a shell.
        src.lang = Some("en; true".into());
        let line = src.entry_command("merges", "0");
        assert_eq!(line, "makiba screen entry --of merges --id 0 --sample");
    }
}
