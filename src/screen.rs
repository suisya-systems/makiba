//! The screen's model (Issue 169, step 1 of docs/design/screen.md section 7): the read surface in
//! the person's words. A pure function from what `makiba status --json` prints, and from one
//! task's events as `makiba events --json --task` prints them, to what each region of the screen
//! shows. It reads no table and no file, holds nothing between calls and reads no clock (the
//! caller passes `now`); `status_local` stays the one reader of `state.db`, and this is a client
//! of its output, as the screen is (Issue 169: "it opens no table").
//!
//! Every word comes from the wording files `roles/locale/screen/<lang>.tsv` (screen.md 2.2, 2.4).
//! Every control is a line to type (screen.md section 4), built only from a verb, numbers, a
//! repository and a task id that pass their checks and the screen's own fixed sentences; never
//! from a title, a question, a reason or any other text of a record. Where a repository is
//! registered by several projects, the rules of screen.md section 2, "After Issue 415", hold.
//!
//! The two acts that need a typed confirmation, "Approve exactly this" and "Abandon and close…"
//! (docs/design/screen-acts.md section 5, Issue 570), have no line in the model: their control
//! carries the id to type, and `confirmed` gives the line only when the typed text equals it.

use crate::daemon::language;
use crate::daemon::prwatch::parse_time;
use crate::daemon::settings::{self, Kind, Loosens, Setting};
use crate::shell::quote;
pub use crate::words::Words;
use serde_json::{Map, Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

/// The version of the JSON `makiba screen` prints (Issue 939): every output carries it as
/// `interface`, and a frame outside the binary draws only the version it was written for. Raised
/// whenever the shape of what `model`, `history` or `confirmed` return changes; a field added
/// beside the others, which a frame of the same version may ignore, does not raise it.
/// 2 (Issue 721): `band` and `conv`, and `failures` holds the task failures only.
/// 2, added (Issue 1262): each entry's `row` (title, detail, state key, state words, bar), the
/// left column's `line`, `headings`, and `top.tiles` and `top.updated_words`, beside the words.
/// 2, added (Issue 1406): a task entry's `row.bar` from the status read's `task_states`, and its
/// `row.bar_more_words`.
/// 2, added (Issue 1532): `original` and `summary` of an entry whose title is the person's own.
/// 2, added (Issue 1665): `resume`, a typed control, of the answer card of a paused range.
/// 2, added (Issues 1673 and 1678): `answers.confirm_words` and `outcome_words`.
/// 2, added (Issue 1729): `settings`.
/// 2, added (Issue 1991): `behind_words`.
/// 2, added (Issue 2148): `answers.card_words` and each answer entry's `plain`.
/// 2, added (Issue 2174): `answers.explain_words`, and of each answer and merge entry `explain`
/// and, where it takes the person's explain, `lines.explain`.
/// 2, filled (Issue 1272): `row.age_words` and `top.updated_words`, null before.
/// 3 (Issue 2386): each row of `ready.not_ready` and `ready.held` carries `blocked_by`, the Issues
/// its dependency lines name as `{repo, issue, open, alone}`, null when the scan did not read
/// them; `alone` marks the one open blocker of a row that nothing else the scan reads holds back
/// (no label, `Test only:` line, unreadable goal clause or missing goal ledger; a merged pull
/// request that already built the Issue is not foreseen).
/// 3, added (Issue 2832): `pages` and `ranges[].page_from`, for `makiba screen page`.
/// Nothing else is renamed or removed.
pub const INTERFACE: i64 = 3;

/// The places of a range's items, in the order the band and the counts show them (screen.md 3.3).
pub const PLACE_ORDER: [&str; 7] = [
    "landed",
    "closed",
    "waiting_person",
    "review",
    "in_work",
    "not_in",
    "skipped",
];

/// Issue 1831: the endings of a run with no pull request (`ranges[].items[].ended`), in the order
/// their folded groups show them.
const ENDINGS: [&str; 4] = ["decided", "declined", "backlog", "not_landed"];

/// Whether the item `i` of `ranges[].items` is in the group `key` of `groups.folded`; `None` for a
/// key no such group has.
pub(crate) fn in_folded(key: &str, i: &Value) -> Option<bool> {
    Some(match key {
        "place.merged" => i["place"] == "landed",
        "place.closed" => i["place"] == "closed" && i["ended"].is_null(),
        "place.not_started" => i["place"] == "not_in",
        "place.skipped" => i["place"] == "skipped" && i["ended"].is_null(),
        _ => {
            let e = key.strip_prefix("place.closed.")?;
            ENDINGS.contains(&e).then(|| i["ended"] == e)?
        }
    })
}

/// The anomaly rules the screen has words for, and so the kinds a fixed sentence may name.
const RULES: [(&str, &str); 14] = [
    ("no_status", "fail.silent"),
    ("gone", "fail.gone"),
    ("error", "fail.error"),
    ("blocked_question", "fail.stuck_question"),
    ("blocked_auth", "fail.stuck_login"),
    ("blocked_permission", "fail.stuck_permission"),
    ("done_no_report", "fail.no_report"),
    ("secretary_gone", "fail.secretary_gone"),
    ("secretary_still", "fail.secretary_still"),
    ("binary_replaced", "fail.replaced"),
    ("hooks_program_missing", "fail.hooks_program"),
    ("suite_marker_stuck", "fail.suite_marker"),
    ("holding_unreadable", "fail.unreadable_folder"),
    ("unasked_question", "fail.unasked_question"),
];

fn n(v: impl ToString) -> (&'static str, String) {
    ("n", v.to_string())
}

fn str_of(v: &Value) -> Option<&str> {
    v.as_str()
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], |a| a.as_slice())
}

/// The first character a letter or digit, the rest letters, digits, `.`, `_` or `-`.
fn word_ok(s: &str, more: &[char]) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphanumeric())
        && c.all(|ch| ch.is_ascii_alphanumeric() || more.contains(&ch))
}

fn task_ok(t: &str) -> bool {
    word_ok(t, &['.', '_', '-'])
}

fn slug_ok(s: &str) -> bool {
    word_ok(s, &['.', '_', '-'])
}

fn repo_ok(r: &str) -> bool {
    match r.split_once('/') {
        Some((o, name)) => word_ok(o, &['.', '_', '-']) && word_ok(name, &['.', '_', '-']),
        None => false,
    }
}

fn send_line(sentence: &str) -> String {
    format!("makiba send secretary {}", quote(sentence))
}

fn ask_to_start(repo: &str, issue: i64, slug: Option<&str>) -> Value {
    if !repo_ok(repo) {
        return Value::Null;
    }
    match slug {
        None => json!(send_line(&format!("Please take up {repo}#{issue}."))),
        Some(s) if slug_ok(s) => json!(send_line(&format!(
            "Please take up {repo}#{issue} for the project {s}."
        ))),
        Some(_) => Value::Null,
    }
}

fn rule_key(rule: &str) -> Option<&'static str> {
    RULES.iter().find(|(r, _)| *r == rule).map(|(_, k)| *k)
}

fn eq_repo(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Issue 1262: the parts of a row's detail line, each a non-empty string, joined by " · " (the
/// separator the words use); null when none is left.
fn joined(parts: &[Value]) -> Value {
    let kept: Vec<&str> = parts
        .iter()
        .filter_map(|p| p.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if kept.is_empty() {
        Value::Null
    } else {
        json!(kept.join(" \u{b7} "))
    }
}

/// The first non-empty string of `options`, as a row's title.
fn title_of(options: &[&Value]) -> Value {
    options
        .iter()
        .find(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        .map_or(Value::Null, |v| (*v).clone())
}

/// Issue 1262 (makiba-screen#65's approved design): a three-layer row beside an entry's words.
/// `state` is one of the screen's fixed state keys, or none (no tag, and no words). `age_words`
/// is null here; `age_words` below fills it for an entry that has an age.
fn row(title: Value, detail: Value, state: Option<&str>, state_words: Value, bar: Value) -> Value {
    let state_words = if state.is_some() {
        state_words
    } else {
        Value::Null
    };
    json!({"title": title, "detail": detail, "state": state, "state_words": state_words,
           "age_words": null, "bar": bar})
}

/// The most cells of a task's history bar (Issue 1406); the newest are kept.
const BAR_CELLS: usize = 16;

/// Issue 1406: a task entry's history bar on its row: the task's changes of state the status
/// read lists (`task_states`), then the row's own state when it differs from the last change, so
/// the last cell is the state the row shows. At most `BAR_CELLS`, the newest kept, with the
/// model's words for the cells left out in `bar_more_words`. Null when nothing is recorded.
fn task_bar(c: &Ctx, row: &mut Value, task: Option<&str>) {
    let states = task.and_then(|t| {
        arr(&c.st["task_states"])
            .iter()
            .find(|e| e["task_id"] == t)
            .map(|e| arr(&e["states"]))
            .filter(|s| !s.is_empty())
    });
    let (bar, more) = match states {
        None => (Value::Null, Value::Null),
        Some(states) => {
            let mut cells: Vec<Value> = states.to_vec();
            if !row["state"].is_null() && cells.last() != Some(&row["state"]) {
                cells.push(row["state"].clone());
            }
            let left_out = cells.len().saturating_sub(BAR_CELLS);
            let more = if left_out > 0 {
                json!(c.w.fill("list.more", &[n(left_out)]))
            } else {
                Value::Null
            };
            (json!(cells.split_off(left_out)), more)
        }
    };
    row["bar"] = bar;
    row["bar_more_words"] = more;
    // Issue 2420: how often makibad extended review rounds for the task without being asked.
    let extended = task
        .and_then(|t| {
            arr(&c.st["review_extensions"])
                .iter()
                .find(|e| e["task_id"] == t)
                .and_then(|e| e["count"].as_i64())
        })
        .unwrap_or(0);
    row["review_extensions"] = json!(extended);
    row["review_extensions_words"] = if extended > 0 {
        json!(c.w.fill("row.review_extensions", &[n(extended)]))
    } else {
        Value::Null
    };
}

/// Issue 1262: a left-column line: its name, the count it shows, and its state.
fn column_line(name: &str, count: usize, state: Option<&str>, state_words: Value) -> Value {
    let state_words = if state.is_some() {
        state_words
    } else {
        Value::Null
    };
    json!({"name": name, "count": count, "state": state, "state_words": state_words})
}

/// The state key of a range item's place (a cell of a range's bar).
fn place_state(place: &str, did_not_start: bool) -> Option<&'static str> {
    if did_not_start {
        return Some("failed");
    }
    match place {
        "landed" => Some("merged"),
        "closed" | "skipped" => Some("ended"),
        "waiting_person" => Some("needs_you"),
        "review" => Some("in_review"),
        "in_work" => Some("in_progress"),
        "not_in" => Some("not_started"),
        _ => None,
    }
}

/// The state key of a range's status.
fn range_state(status: &str) -> Option<&'static str> {
    match status {
        "active" => Some("in_progress"),
        "proposed" => Some("proposed"),
        "paused" => Some("paused"),
        "ended" => Some("ended"),
        _ => None,
    }
}

/// Issue 1532: the title shown: the person's words', else `title`.
fn own_title(words: Option<&Value>, title: &Value) -> Value {
    words.map_or_else(|| title.clone(), |w| w["title"].clone())
}

/// Issue 1532: beside a title that is the person's own, the `original` it stands for and the
/// `summary`; an entry with no words gets neither key.
fn add_words(entry: &mut Value, words: Option<&Value>, original: &Value) {
    if let Some(w) = words {
        entry["original"] = original.clone();
        entry["summary"] = w["summary"].clone();
    }
}

struct Ctx<'a> {
    st: &'a Value,
    now: i64,
    w: &'a Words,
    projects: Vec<(String, Option<String>)>,
    /// The ids of the entries another entry of their pull request stands for (`left_out`).
    left_out: HashSet<i64>,
}

impl<'a> Ctx<'a> {
    fn age_s(&self, at: &Value) -> Value {
        match at.as_str().and_then(parse_time) {
            Some(t) => json!((self.now - t).max(0) / 1000),
            None => Value::Null,
        }
    }

    fn ms(&self, at: &Value) -> Option<i64> {
        at.as_str().and_then(parse_time)
    }

    fn run(&self, task: &str) -> Option<&'a Value> {
        arr(&self.st["runs"]).iter().find(|r| r["task_id"] == task)
    }

    fn range(&self, id: &Value) -> Option<&'a Value> {
        arr(&self.st["ranges"]).iter().find(|r| &r["id"] == id)
    }

    /// The range item naming `task`, with its range.
    fn item(&self, task: &str) -> Option<(&'a Value, &'a Value)> {
        arr(&self.st["ranges"]).iter().find_map(|r| {
            arr(&r["items"])
                .iter()
                .find(|i| i["task_id"] == task)
                .map(|i| (r, i))
        })
    }

    fn anomaly(&self, task: &str) -> Option<&'a Value> {
        arr(&self.st["anomalies"])
            .iter()
            .find(|a| a["task_id"] == task)
    }

    fn escalated(&self, task: &str) -> Option<&'a Value> {
        arr(&self.st["pending"])
            .iter()
            .find(|p| p["task_id"] == task && p["status"] == "escalated")
    }

    /// Whether the entry `p` has a card of its own (Issue 1681).
    fn drawn(&self, p: &Value) -> bool {
        p["id"]
            .as_i64()
            .is_none_or(|id| !self.left_out.contains(&id))
    }

    fn launch_failed(&self, task: &str) -> bool {
        self.run(task)
            .is_some_and(|r| r["status"] == "failed" && r["stage"] == "failed")
    }

    fn repo_of(&self, slug: &str) -> Option<&str> {
        self.projects
            .iter()
            .find(|(s, _)| s == slug)
            .and_then(|(_, r)| r.as_deref())
    }

    /// Every project of `repo`: those that register it (case aside) and those a left-out entry
    /// of it names, by name.
    fn projects_of_repo(&self, repo: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .projects
            .iter()
            .filter(|(_, r)| r.as_deref().is_some_and(|r| eq_repo(r, repo)))
            .map(|(s, _)| s.clone())
            .collect();
        for e in arr(&self.st["next_work"]["left_out"]) {
            if str_of(&e["repo"]).is_some_and(|r| eq_repo(r, repo))
                && let Some(p) = str_of(&e["project"])
            {
                out.push(p.to_string());
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The project of a task: its run's, else its range's.
    fn project_of_task(&self, task: &str) -> Option<String> {
        if let Some(p) = self.run(task).and_then(|r| str_of(&r["project"])) {
            return Some(p.to_string());
        }
        self.item(task)
            .and_then(|(r, _)| str_of(&r["project"]))
            .map(String::from)
    }

    /// The project of a pending entry: its task's, else its range's (a stop of a whole range).
    fn project_of_pending(&self, p: &Value) -> Option<String> {
        if let Some(t) = str_of(&p["task_id"]) {
            return self.project_of_task(t);
        }
        self.range(&p["range_id"])
            .and_then(|r| str_of(&r["project"]))
            .map(String::from)
    }

    /// Issue 1532: the person's words for the Issue `repo`#`issue` where its title reads `title`.
    fn words(&self, repo: Option<&str>, issue: &Value, title: &Value) -> Option<&'a Value> {
        language::issue_words(
            arr(&self.st["issue_words"]),
            &self.w.lang,
            repo?,
            issue.as_i64()?,
            title.as_str()?,
        )
    }

    /// The person's words for the Issue of `task`, written for the title the Issue is given words
    /// for (`runs[].issue_title`, Issue 1904: a one-off task's own title may differ); for the
    /// task's title only where the status names no such title.
    fn words_of_task(&self, task: &str) -> Option<&'a Value> {
        let project = self.project_of_task(task)?;
        // Issue 2181: a task with no Issue has words of its own, for the title it is shown with.
        if self.issue_of_task(task).is_null() {
            return language::task_words(
                arr(&self.st["issue_words"]),
                &self.w.lang,
                task,
                self.title_of_task(task).as_str()?,
            );
        }
        let named = self.run(task).map(|r| &r["issue_title"]);
        let title = match named.filter(|t| t.is_string()) {
            Some(t) => t.clone(),
            None => self.title_of_task(task),
        };
        self.words(self.repo_of(&project), &self.issue_of_task(task), &title)
    }

    fn title_of_task(&self, task: &str) -> Value {
        if let Some((_, i)) = self.item(task) {
            return i["title"].clone();
        }
        self.run(task).map_or(Value::Null, |r| r["title"].clone())
    }

    fn issue_of_task(&self, task: &str) -> Value {
        if let Some(i) = self.run(task).map(|r| &r["issue"]).filter(|i| i.is_i64()) {
            return i.clone();
        }
        self.item(task)
            .map_or(Value::Null, |(_, i)| i["issue"].clone())
    }

    fn reference(&self, project: &Option<String>, issue: &Value) -> Value {
        match (project, issue.as_i64()) {
            (Some(p), Some(i)) => json!(format!("{p}#{i}")),
            _ => Value::Null,
        }
    }

    fn anomaly_words(&self, rule: &str) -> String {
        rule_key(rule).map_or_else(|| rule.to_string(), |k| self.w.get(k))
    }
}

/// The screen's model of one read of `makiba status --json` at `now_ms` (milliseconds since 1970).
pub fn model(status: &Value, now_ms: i64, words: &Words) -> Value {
    // Issue 2482: the tokens and their cost at the person's prices, only where some are recorded.
    // Last of the model's parts: it keeps the tasks the parts above name.
    model_with(status, now_ms, words, |parts| {
        crate::screen_usage::part(status, parts, words)
    })
}

/// The screen's model with the `usage` that `usage` makes beside its other parts, which it is
/// given: interfaces 3 and 4 (Issue 2836) differ there, and share every row, count and word.
pub(crate) fn model_with(
    status: &Value,
    now_ms: i64,
    words: &Words,
    usage: impl FnOnce(&Value) -> Option<Value>,
) -> Value {
    let projects = arr(&status["projects"])
        .iter()
        .filter_map(|p| {
            let slug = str_of(&p["slug"])?.to_string();
            Some((slug, str_of(&p["repo"]).map(String::from)))
        })
        .collect();
    let c = Ctx {
        st: status,
        now: now_ms,
        w: words,
        projects,
        left_out: left_out(status),
    };
    let (band, failures) = failures(&c);
    let (mut ranges, others, others_more) = ranges(&c);
    // Issue 2482: the tokens and cost of each range's tasks, where the status read has usage.
    crate::screen_usage::add_to_ranges(status, &mut ranges, words);
    // Issue 2832: where a page of each range's lists starts.
    crate::screen_page::add_starts(status, &mut ranges);
    let ready = ready(&c);
    let one_off = one_off(&c);
    let pull_requests = pull_requests(&c);
    let answers = answers(&c);
    let merges = merges(&c);
    let conv = conv(&c, &answers);
    let all: Vec<Value> = arr(&band["rows"])
        .iter()
        .chain(arr(&failures["rows"]))
        .cloned()
        .collect();
    let views = views(&c, &all, &ready, &one_off, &pull_requests);
    let top = top(&c, &all);
    // Issue 1192: the words of the bands that are lists, beside them.
    let empty = |list: &Value, key: &str| {
        if arr(list).is_empty() {
            json!(c.w.get(key))
        } else {
            Value::Null
        }
    };
    let one_off_words = json!({"heading": c.w.get("tab.one_off"),
                               "none": empty(&one_off, "one_off.none")});
    let pull_requests_words = json!({"heading": c.w.get("tab.prs"),
                                     "none": empty(&pull_requests, "pr.none")});
    // Issue 1594: the button that folds an entry's `summary` and `original`.
    let summary_words = json!({"open": c.w.get("summary.open")});
    // Issue 1508: the labels and buttons of the confirmation the screen draws for a merge.
    // Issue 1602: `if_yes` and `if_no` label a card's `if_yes_words` and `if_no_words`.
    let merges_words = json!({
        "pull_request": c.w.get("merge.confirm.pull_request"),
        "head": c.w.get("merge.confirm.head"),
        "method": c.w.get("merge.confirm.method"),
        "verdict": c.w.get("merge.confirm.verdict"),
        "warnings": c.w.get("merge.confirm.warnings"),
        "no_warnings": c.w.get("merge.confirm.no_warnings"),
        "cancel": c.w.get("merge.confirm.cancel"),
        "send": c.w.get("merge.confirm.send"),
        "if_yes": c.w.get("merge.confirm.if_yes"),
        "if_no": c.w.get("merge.confirm.if_no"),
    });
    let others_words = json!({"more": match others_more.as_u64() {
        Some(k) if k > 0 => json!(c.w.fill("list.more", &[n(k)])),
        _ => Value::Null,
    }});
    let views_words = json!({"heading": c.w.get("col.more"),
                             "history": c.w.get("tab.history")});
    let projects_words = json!({"heading": c.w.get("projects.all")});
    let projects = project_rows(&c, &ranges, &failures);
    // Issue 1262: each part's heading; its count is the screen's (the entries it draws).
    let heading = |key: &str| json!({"words": c.w.get(key)});
    let headings = json!({
        "answers": heading("answer.title"), "failures": heading("fail.title"),
        "ranges": heading("tab.approved_items"), "ready": heading("ready.title"),
        "one_off": heading("tab.one_off"), "pull_requests": heading("tab.prs"),
    });
    let mut model = json!({
        "headings": headings,
        "top": top,
        "answers": answers,
        "merges": merges,
        "merges_words": merges_words,
        "band": band,
        "failures": failures,
        "conv": conv,
        "ranges": ranges,
        "others": others,
        "others_more": others_more,
        "others_words": others_words,
        "ready": ready,
        "one_off": one_off,
        "one_off_words": one_off_words,
        "pull_requests": pull_requests,
        "pull_requests_words": pull_requests_words,
        "summary_words": summary_words,
        "views": views,
        "views_words": views_words,
        "projects": projects,
        "projects_words": projects_words,
    });
    // Issue 2832: the lists `makiba screen page` reads, and its words.
    model["pages"] = crate::screen_page::part(status, words);
    // Issue 1583: in every model, null where there is nothing to say.
    model["update"] = update(&c);
    model["build_words"] = build_words(&c);
    // Issue 1991: in every model too.
    model["behind_words"] = behind_words(&c);
    // Issue 1678: the button that dismisses an outcome line.
    model["outcome_words"] = json!({"dismiss": c.w.get("outcome.dismiss")});
    // Issue 1447: only when there is one.
    let hand = hand_merges(&c);
    if !hand.is_empty() {
        model["hand_merges"] = json!(hand);
    }
    // Issue 2883: in every model, empty with no request.
    model["requests"] = json!(arr(&status["requests"]));
    // Issue 1580: only when a proposal is kept.
    let setups = setups(&c);
    if !setups.is_empty() {
        model["setups"] = json!(setups);
    }
    // Issue 1729: a status read that has none (an older one) gives none.
    if status["settings"].is_array() {
        model["settings"] = settings_part(&c);
    }
    if let Some(usage) = usage(&model) {
        model["usage"] = usage;
    }
    age_words(&c, &mut model);
    model
}

/// The words of an age of `s` seconds.
fn age(c: &Ctx, s: i64) -> String {
    let (key, count) = match s {
        ..60 => ("age.s", s),
        60..3600 => ("age.min", s / 60),
        3600..86400 => ("age.h", s / 3600),
        _ => ("age.d", s / 86400),
    };
    c.w.fill(key, &[n(count)])
}

/// Issue 2803: that `task` waits for its turn to build or test, and which tasks have one now, or
/// that it builds or tests (`runs[].build_turn`, the worker's own word); null when neither. Its
/// age moves on, so it stands only in the rows of tasks at work, which no page's cursor is made of.
fn turn_words(c: &Ctx, task: &str) -> Value {
    let turn = c.run(task).map_or(&Value::Null, |r| &r["build_turn"]);
    match str_of(&turn["state"]) {
        Some("holding") => json!(c.w.fill("turn.holding", &[n(&turn["places"])])),
        Some("waiting") => {
            let Some(waited) = c.age_s(&turn["since"]).as_i64() else {
                return Value::Null;
            };
            let mut now: Vec<(Option<i64>, &str)> = arr(&c.st["runs"])
                .iter()
                .filter(|r| r["build_turn"]["state"] == "holding")
                .filter_map(|r| Some((c.ms(&r["build_turn"]["since"]), str_of(&r["task_id"])?)))
                .collect();
            now.sort_unstable();
            let tasks: Vec<&str> = now.into_iter().map(|(_, t)| t).collect();
            let waited = ("age", age(c, waited));
            json!(if tasks.is_empty() {
                c.w.fill("turn.waiting.alone", &[waited])
            } else {
                c.w.fill("turn.waiting", &[waited, ("tasks", tasks.join(", "))])
            })
        }
        _ => Value::Null,
    }
}

/// Issue 1272: beside an entry's `age_s`, its row's `age_words`.
fn age_words(c: &Ctx, v: &mut Value) {
    match v {
        Value::Object(o) => {
            if let Some(s) = o.get("age_s").and_then(Value::as_i64)
                && let Some(row) = o.get_mut("row")
            {
                row["age_words"] = json!(age(c, s));
            }
            o.values_mut().for_each(|e| age_words(c, e));
        }
        Value::Array(a) => a.iter_mut().for_each(|e| age_words(c, e)),
        _ => {}
    }
}

/// The update of makiba the screen offers (Issue 1583): only while a `makibad` that can do it
/// runs. Where it read the newest release (Issue 1588), that version is named and is what is typed
/// and confirmed, and nothing is offered when it is not newer than what runs; where it read none,
/// what is typed and confirmed is `latest`.
fn update(c: &Ctx) -> Value {
    let makibad = &c.st["makibad"];
    if makibad["running"] != true || makibad["can_upgrade"] != true {
        return Value::Null;
    }
    let latest = str_of(&makibad["latest_release"]).filter(|v| crate::upgrade::is_version(v));
    let running = str_of(&makibad["version"]);
    if let (Some(latest), Some(running)) = (latest, running)
        && crate::upgrade::not_newer(latest, running)
    {
        return Value::Null;
    }
    let id = latest.unwrap_or("latest");
    let next = latest.map(|v| c.w.fill("update.next", &[("version", v.to_string())]));
    let filled = |key: &str| c.w.fill(key, &[("id", id.to_string())]);
    let word = |key: &str| c.w.get(key);
    let now =
        str_of(&makibad["version"]).map(|v| c.w.fill("update.now", &[("version", v.to_string())]));
    json!({
        "key": "update.latest",
        "words": {
            "button": word("update.button"),
            "confirm": word("update.confirm"),
            "type_words": filled("update.type"),
            "cancel": word("update.cancel"),
            "send": word("update.send"),
            "running": word("update.running"),
            "done": word("update.done"),
            "failed": word("update.failed"),
            "check_failed": word("update.check_failed"),
            "mismatch": filled("update.mismatch"),
        },
        "now_words": now,
        "next_words": next,
        "confirm": {"act": "update", "id": id},
    })
}

/// The running build (Issue 1583): its version and the first digits of its commit.
fn build_words(c: &Ctx) -> Value {
    let Some(version) = str_of(&c.st["makibad"]["version"]) else {
        return Value::Null;
    };
    match str_of(&c.st["makibad"]["build_commit"]) {
        Some(commit) => json!(format!("{version} ({})", crate::build::short(commit))),
        None => json!(version),
    }
}

/// How far the running build is behind (Issue 1991): one row, from the status read's newest
/// `build_behind` of the running build, only when its default branch has later changes to `src/`.
fn behind_words(c: &Ctx) -> Value {
    let b = &c.st["makibad"]["behind"];
    match (str_of(&b["branch"]), b["src_changes"].as_i64()) {
        (Some(branch), Some(count)) if count > 0 => {
            json!(c.w.fill("build.behind", &[("branch", branch.to_string()), n(count)]))
        }
        _ => Value::Null,
    }
}

/// The range a project's entry shows (Issue 1192; screen.md section 2): the first of its ranges
/// not ended, active before paused before proposed, the newest id first within each.
fn shown_range<'r>(ranges: &'r [Value], slug: &str, statuses: &[&str]) -> Option<&'r Value> {
    statuses.iter().find_map(|s| {
        ranges
            .iter()
            .filter(|r| r["project"] == slug && r["status"] == *s)
            .max_by_key(|r| r["id"].as_i64().unwrap_or(0))
    })
}

fn project_rows(c: &Ctx, ranges: &Value, failures: &Value) -> Value {
    let ranges = arr(ranges);
    let rows: Vec<Value> = c
        .projects
        .iter()
        .map(|(slug, repo)| {
            let others: Vec<String> = repo
                .as_deref()
                .map(|r| {
                    c.projects
                        .iter()
                        .filter(|(s, o)| s != slug && o.as_deref().is_some_and(|o| eq_repo(o, r)))
                        .map(|(s, _)| s.clone())
                        .collect()
                })
                .unwrap_or_default();
            let heading = match (repo, others.is_empty()) {
                (Some(r), false) => json!(c.w.fill(
                    "shared.heading",
                    &[("repo", r.clone()), ("x", others.join(", "))]
                )),
                _ => Value::Null,
            };
            // Issue 1192: the entry's range, budget and state line, a proposal waiting beside its
            // range, and the words for a project with no repository recorded.
            let shown = shown_range(ranges, slug, &["active", "paused", "proposed"]);
            let of = |k: &str| shown.map_or(Value::Null, |r| r[k].clone());
            let proposal = match shown {
                Some(r) if r["status"] != "proposed" => shown_range(ranges, slug, &["proposed"])
                    .map_or(Value::Null, |p| {
                        json!({"range_id": p["id"], "range_words": p["heading"],
                               "status_words": p["status_words"]})
                    }),
                _ => Value::Null,
            };
            // Issue 1492: by the rule of the top number.
            let (needs, _) = waiting(c, Some(slug));
            let failed = arr(&failures["rows"])
                .iter()
                .filter(|r| r["project"] == slug.as_str())
                .count();
            let mut parts = Vec::new();
            if needs > 0 {
                parts.push(c.w.fill("tab.mark_needs_you", &[n(needs)]));
            }
            if failed > 0 {
                parts.push(c.w.fill("tab.mark_failed", &[n(failed)]));
            }
            let state_words = if parts.is_empty() {
                Value::Null
            } else {
                json!(parts.join(" \u{b7} "))
            };
            let no_repo = if repo.is_none() {
                json!(c.w.get("notready.no_repo"))
            } else {
                Value::Null
            };
            // Issue 1262: the left column's line, from the same counts as the words above.
            let line = if failed > 0 {
                column_line(
                    slug,
                    failed,
                    Some("failed"),
                    json!(c.w.fill("tab.mark_failed", &[n(failed)])),
                )
            } else if needs > 0 {
                column_line(
                    slug,
                    needs,
                    Some("needs_you"),
                    json!(c.w.fill("tab.mark_needs_you", &[n(needs)])),
                )
            } else {
                let open = arr(&c.st["runs"])
                    .iter()
                    .filter(|r| r["project"] == slug.as_str())
                    .count();
                let state = shown.and_then(|r| range_state(str_of(&r["status"]).unwrap_or("")));
                column_line(slug, open, state, of("status_words"))
            };
            // Issue 1545: the phase, and what it let through that the person has not looked at.
            let read = arr(&c.st["projects"])
                .iter()
                .find(|p| p["slug"] == slug.as_str());
            let phase = read.and_then(|p| str_of(&p["phase"]));
            let phase_words = match phase {
                Some("early") => json!(c.w.get("phase.early")),
                Some("stable") => json!(c.w.get("phase.stable")),
                _ => Value::Null,
            };
            // Issue 2836: a read that counted the landings (`status_local::read_first`) has no rows.
            let unseen = read.map_or(Value::Null, |p| match p["unseen_count"].as_u64() {
                Some(count) => unseen_counted(c.w, count),
                None => unseen(c, slug, arr(&p["unseen"])),
            });
            json!({"slug": slug, "repo": repo, "shared_with": others, "heading_words": heading,
                   "phase": phase, "phase_words": phase_words, "unseen": unseen,
                   "no_repo_words": no_repo, "range_id": of("id"), "range_words": of("heading"),
                   "status_words": of("status_words"), "budget_words": of("budget_words"),
                   "total_words": of("total_words"),
                   "proposal": proposal, "state_words": state_words, "line": line})
        })
        .collect();
    json!(rows)
}

/// Issue 1765: the pull request's page, built from the repository and the number alone; none when
/// either does not look like one.
fn unseen_pr_url(repo: &Value, pr: &Value) -> Option<String> {
    let repo = str_of(repo)?;
    let pr = pr.as_i64().filter(|p| *p > 0)?;
    let mut parts = repo.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    (parts.next().is_none() && ok(owner) && ok(name))
        .then(|| format!("https://github.com/{owner}/{name}/pull/{pr}"))
}

/// A path that can be linked: not empty, and without a control character.
fn path_ok(path: &str) -> bool {
    !path.is_empty() && !path.chars().any(char::is_control)
}

/// Issue 1545: null when there is nothing to look at. `mark` is the control that marks every row
/// shown, and nothing that lands later.
fn unseen(c: &Ctx, slug: &str, list: &[Value]) -> Value {
    let Some(newest) = list.iter().filter_map(|r| r["mark"].as_i64()).max() else {
        return Value::Null;
    };
    let rows: Vec<Value> = list
        .iter()
        .map(|r| {
            let title = match (str_of(&r["repo"]), r["pr"].as_i64()) {
                (Some(repo), Some(pr)) => json!(format!("{repo}#{pr}")),
                _ => Value::Null,
            };
            let mut row =
                json!({"title": title, "repo": r["repo"], "pr": r["pr"], "paths": r["paths"]});
            // Issue 1765: added to the row, nothing changed. Where an older makiba recorded no
            // title, none is sent; an address is built from the repository, number and path.
            if let Some(t) = str_of(&r["pr_title"]) {
                row["pr_title"] = json!(t);
            }
            let base = unseen_pr_url(&r["repo"], &r["pr"]);
            if let Some(b) = &base {
                row["url"] = json!(b);
            }
            let files: Vec<Value> = arr(&r["paths"])
                .iter()
                .filter_map(|p| str_of(p))
                .map(|path| {
                    let mut f = json!({"path": path});
                    if let Some(b) = base.as_ref().filter(|_| path_ok(path)) {
                        f["url"] = json!(format!(
                            "{b}/files#diff-{}",
                            crate::daemon::door::sha256_hex(path)
                        ));
                    }
                    let why = str_of(&r["why"][path]).and_then(|k| match k {
                        "test_edited" => Some("unseen.why.test_edited"),
                        "helper_changed" => Some("unseen.why.helper_changed"),
                        _ => None,
                    });
                    if let Some(key) = why {
                        f["why"] = json!(c.w.get(key));
                    }
                    f
                })
                .collect();
            if !files.is_empty() {
                row["files"] = json!(files);
            }
            row
        })
        .collect();
    let line = seen_line(newest, slug);
    let mut v = unseen_counted(c.w, rows.len() as u64);
    v["rows"] = json!(rows);
    v["mark"] = control(c, "unseen.mark", line);
    v
}

/// What says that `count` landings wait to be looked at, with none of them named.
pub(crate) fn unseen_counted(w: &Words, count: u64) -> Value {
    json!({"count": count, "words": w.fill("unseen.count", &[n(count)]),
           "about": w.get("unseen.about")})
}

/// The line that marks the landings of project `slug` up to `newest`, a row's `mark`, as seen.
pub(crate) fn seen_line(newest: i64, slug: &str) -> Value {
    if slug_ok(slug) {
        json!(format!(
            "makiba config set phase_seen {newest} --project {slug}"
        ))
    } else {
        Value::Null
    }
}

/// The secretary's line, folded (screen.md 3.4): its terminal's state and age from the row of
/// `terminals[]` whose role is `secretary`, and how many questions are with it. Blocked is
/// `waiting_input`; no row is `no_secretary`. "Sent" is the frame's memory of its send: the
/// model gives its words (`sent_only`, `sent`) and those of a line sent or not sent
/// (`sent_text`, `send_failed`, with `{text}` left for the frame to fill with the line); the
/// frame decides when to show them. Both forms also give the panel's words (`open`, `close`,
/// `size_quarter`, `size_half`, `size_whole`, `in_terminal` where no terminal is beside the
/// screen, and the panel's failures `open_failed`, `press_failed`, `size_max` and `several`).
fn conv(c: &Ctx, answers: &Value) -> Value {
    let open = answers["with_secretary"].as_u64().unwrap_or(0);
    let with = if open > 0 {
        json!(c.w.fill("conv.with_secretary", &[n(open)]))
    } else {
        Value::Null
    };
    let Some(t) = arr(&c.st["terminals"])
        .iter()
        .find(|t| t["role"] == "secretary")
    else {
        let words = json!(c.w.get("conv.no_secretary"));
        // Issue 1262: the secretary's row.
        let row = row(
            json!(c.w.get("conv.secretary")),
            joined(std::slice::from_ref(&with)),
            Some("failed"),
            words.clone(),
            Value::Null,
        );
        return json!({
            "state": "no_secretary", "key": "conv.no_secretary", "name": null,
            "term_state": null, "since": null, "age_s": null, "with_secretary": open,
            "words": conv_words(c, words, with, Value::Null), "row": row,
        });
    };
    let term_state = str_of(&t["state"]);
    let (state, key) = match term_state {
        Some("blocked") => ("waiting_input", Some("conv.waiting_input".to_string())),
        Some(s) => ("ordinary", Some(format!("term.{s}"))),
        None => ("ordinary", None),
    };
    let where_words = str_of(&t["name"]).map(|nm| c.w.fill("conv.where", &[("x", nm.to_string())]));
    let state_words = json!(key.as_deref().map(|k| c.w.get(k)));
    // Issue 1262: the secretary's row: waiting for the person, working, or no tag.
    let row_state = match term_state {
        Some("blocked") => Some("needs_you"),
        Some("working") => Some("in_progress"),
        _ => None,
    };
    // Issue 2393: the task the secretary marked as under way, until it ends it.
    let task = match str_of(&c.st["secretary_task"]["label"]) {
        Some(label) => json!(c.w.fill("conv.in_task", &[("x", label.to_string())])),
        None => Value::Null,
    };
    let row = row(
        json!(c.w.get("conv.secretary")),
        joined(&[json!(where_words), with.clone(), task]),
        row_state,
        state_words.clone(),
        Value::Null,
    );
    json!({
        "state": state, "key": key, "name": t["name"], "term_state": t["state"],
        "since": t["since"], "age_s": c.age_s(&t["since"]), "with_secretary": open,
        "words": conv_words(c, state_words, with, json!(where_words)), "row": row,
    })
}

/// The words of the secretary's line and of the conversation panel, the same in both forms of
/// the line; `state`, `with_secretary` and `where` are the form's own.
fn conv_words(c: &Ctx, state: Value, with: Value, where_words: Value) -> Value {
    json!({"secretary": c.w.get("conv.secretary"),
           "state": state, "with_secretary": with, "where": where_words,
           "sent_only": c.w.get("conv.sent_only"), "sent": c.w.get("conv.sent"),
           "sent_text": c.w.get("conv.sent_text"),
           "send_failed": c.w.get("conv.send_failed"),
           "open": c.w.get("conv.open"), "close": c.w.get("conv.close"),
           "size_quarter": c.w.get("conv.size_quarter"),
           "size_half": c.w.get("conv.size_half"), "size_whole": c.w.get("conv.size_whole"),
           "in_terminal": c.w.get("conv.in_terminal"),
           "open_failed": c.w.get("conv.open_failed"),
           "press_failed": c.w.get("conv.press_failed"),
           "size_max": c.w.get("conv.size_max"), "several": c.w.get("conv.several")})
}

fn top(c: &Ctx, rows: &[Value]) -> Value {
    let (needs_you, needs_in) = waiting(c, None);
    let mut failed_in = Map::new();
    for r in rows {
        let key = str_of(&r["project"]).unwrap_or("organization").to_string();
        let v = failed_in.entry(key).or_insert(json!(0));
        *v = json!(v.as_i64().unwrap_or(0) + 1);
    }
    let unattended = rows.iter().filter(|r| r["unattended"] == true).count();
    let running = c.st["makibad"]["running"] == true;
    let hb = c.age_s(&c.st["makibad"]["heartbeat_at"]);
    let mut w = Map::new();
    w.insert(
        "needs_you".into(),
        json!(c.w.fill("top.needs_you", &[n(needs_you)])),
    );
    w.insert(
        "failed".into(),
        json!(c.w.fill("top.failed", &[n(rows.len())])),
    );
    if unattended > 0 {
        w.insert(
            "unattended".into(),
            json!(c.w.fill("top.unattended", &[n(unattended)])),
        );
    }
    let state = if running {
        c.w.fill("top.running", &[n(hb.as_i64().unwrap_or(0))])
    } else {
        c.w.fill("top.stopped", &[n(hb.as_i64().unwrap_or(0) / 60)])
    };
    w.insert("running".into(), json!(state));
    // Issue 1262: the large numbers, organization-wide as the line above: the tasks being
    // worked on are the runs in use or in review; the merged ones, the pull requests listed
    // merged (those of runs not closed, and those merged today).
    let working = arr(&c.st["runs"])
        .iter()
        .filter(|r| r["status"] == "in_use" || r["status"] == "review")
        .count();
    let merged = arr(&c.st["pull_requests"])
        .iter()
        .filter(|p| p["state"] == "merged")
        .count();
    let tile = |key: &str, count: usize, words: &str| json!({"key": key, "count": count, "words": c.w.get(words)});
    let tiles = json!([
        tile("needs_you", needs_you, "answer.title"),
        tile("failed", rows.len(), "tab.failures"),
        tile("in_progress", working, "place.working.long"),
        tile("merged", merged, "place.merged"),
    ]);
    json!({
        "tiles": tiles,
        "updated_words": hb.as_i64().filter(|_| running).map(|s| c.w.fill("top.updated", &[n(s)])),
        "organization": c.st["organization"],
        "needs_you": needs_you,
        "needs_you_in": needs_in,
        "failed": rows.len(),
        "failed_in": failed_in,
        "unattended": unattended,
        "running": running,
        "heartbeat_age_s": hb,
        "words": Value::Object(w),
    })
}

/// Issue 1533: the five texts of a question makibad wrote itself, in `w`'s language, from the
/// case and values of `plain.fixed` (`pending::PendingContext::own`; Issue 1553: for a worker's
/// prompt, `status_local`). Issue 1552: a merge entry's case has no recommendation, so its
/// `recommend` and `why` are null.
pub(crate) fn own_words(w: &Words, plain: &mut Value) {
    let fixed = plain["fixed"].clone();
    let case = fixed["case"].as_str().unwrap_or_default();
    // Issue 2139: a transfer's file name and size. Issue 2176: a shell step's reason. Issue
    // 2491: the head a known limit is accepted for, in its short form.
    let mut values: Vec<(&str, String)> = [
        "n", "pr", "id", "task", "path", "project", "name", "size", "why", "head", "since",
    ]
    .into_iter()
    .filter_map(|name| match &fixed[name] {
        Value::Null => None,
        Value::String(s) => Some((name, s.clone())),
        v => Some((name, v.to_string())),
    })
    .collect();
    // A command to type is not a word of the screen: it is built here, as the controls' lines are.
    match case {
        "pause_gate" | "pause_launch" => {
            values.push(("cmd", format!("makiba range resume {}", fixed["n"])));
        }
        "merge" | "merge_sign" | "merge_sign_limits" => {
            values.push(("cmd", format!("makiba merge refuse {}", fixed["id"])));
        }
        // Issue 2933: each reason in the reader's words, with its Issues.
        "idle" => {
            let reasons: Vec<String> = fixed["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    let class = r["class"].as_str().unwrap_or("other");
                    let x = r["issues"].as_str().unwrap_or_default().to_string();
                    w.fill(&format!("idle.reason.{class}"), &[("x", x)])
                })
                .collect();
            values.push(("x", reasons.join(" ")));
        }
        // Issue 2176: the step's command, built again from its checked parts.
        "shell_step" => {
            if let Some(line) = crate::daemon::shell_step::line_of(&fixed) {
                values.push(("cmd", line));
            }
        }
        _ => {}
    }
    let merge = matches!(
        case,
        "merge" | "merge_sign" | "merge_sign_limits" | "hand" | "hand_pass_asks"
    );
    for part in crate::pending::PLAIN_PARTS {
        plain[part] = if merge && matches!(part, "recommend" | "why") {
            Value::Null
        } else {
            json!(w.fill(&format!("own.{case}.{part}"), &values))
        };
    }
}

/// Why the person is asked to merge by hand, for the cause `cause` of a hand-merge request.
/// Issue 2865: with `asks` (the case `hand_pass_asks`) the entry offers a pass too, so its words
/// do not say that makiba cannot land it.
pub(crate) fn hand_cause(w: &Words, cause: &str, asks: bool) -> String {
    match cause {
        "no_test" | "protected_path" | "approved_changed" if asks => {
            w.get(&format!("hand.pass.{cause}"))
        }
        _ => w.get(&format!("hand.{cause}")),
    }
}

/// Issue 1552: what yes and no do of the merge entry `p`, in `w`'s language, put into `out` as
/// `if_yes_words` and `if_no_words`; both null when the entry has no plain words. The model gives
/// no merge command before the typed id, so the refusal of a merge to approve is said without the
/// command `makiba status` shows (`own.<case>.if_no_screen`).
fn yes_no_words(w: &Words, p: &Value, out: &mut Value) {
    let mut plain = p["plain"].clone();
    if plain["fixed"].is_object() {
        own_words(w, &mut plain);
        if let Some(case @ ("merge" | "merge_sign" | "merge_sign_limits")) =
            plain["fixed"]["case"].as_str()
        {
            plain["if_no"] = json!(w.get(&format!("own.{case}.if_no_screen")));
        }
    }
    out["if_yes_words"] = plain["if_yes"].clone();
    out["if_no_words"] = plain["if_no"].clone();
}

/// Issue 1529: an answer entry whose question is also kept in plain words shows those, with the
/// files a yes lets be edited under the question (Issue 843), and the question as it was asked
/// before the background, which the card folds. Issue 1533: makibad's own words are worded again
/// in the screen's language, and the other lines a yes is about stay under the question.
fn plain_words(w: &Words, entry: &mut Value, p: &Value) {
    let mut plain = p["plain"].clone();
    if !plain.is_object() {
        return;
    }
    if plain["fixed"].is_object() {
        own_words(w, &mut plain);
    }
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let mut background = text(&p["question"]);
    if let Some(b) = p["context"]["background"].as_str() {
        background = format!("{background}\n{b}");
    }
    let mut question = text(&plain["question"]);
    let tests: Vec<String> = arr(&plain["tests"]).iter().map(text).collect();
    if !tests.is_empty() {
        question = format!("{question}\n{}", tests.join(", "));
    }
    for line in arr(&plain["shown"]) {
        question = format!("{question}\n{}", text(line));
    }
    entry["question"] = json!(question);
    entry["background"] = json!(background);
    for part in ["if_yes", "if_no", "recommend", "why"] {
        entry[part] = plain[part].clone();
    }
    // Issue 2148: the parts in the person's language beside the fields above, whose `background`
    // is the question and its background as they were asked.
    entry["plain"] = json!({
        "question": question, "if_yes": plain["if_yes"], "if_no": plain["if_no"],
        "recommend": plain["recommend"], "why": plain["why"],
        "background": plain["background"],
    });
}

/// Issue 1665: the card of the stop of a range `makibad` paused offers `resume`, behind the typed
/// range id, while the range is paused. Yes and no stay beside it, so that a frame which draws no
/// `resume` shows what it did before; neither of them resumes. Issue 1676: `replaces_words` says
/// what `range resume` prints before it asks, one sentence per range replaced.
fn offer_resume(c: &Ctx, entry: &mut Value, p: &Value) {
    let fixed = &p["plain"]["fixed"];
    let (Some("pause_gate" | "pause_launch"), Some(n)) =
        (str_of(&fixed["case"]), fixed["n"].as_i64())
    else {
        return;
    };
    let Some(range) = c.range(&fixed["n"]).filter(|r| r["status"] == "paused") else {
        return;
    };
    entry["resume"] = typed_control(
        c,
        "range.resume",
        json!({"act": "resume", "id": n.to_string()}),
    );
    let replaces: Vec<String> = crate::status_local::replaced_by_resume(c.st, range)
        .into_iter()
        .map(|(n, status)| {
            let state = match status {
                "active" => "range.in_progress",
                _ => "range.paused",
            };
            c.w.fill(
                "range.resume.replaces",
                &[("n", n.to_string()), ("x", c.w.get(state))],
            )
        })
        .collect();
    entry["resume"]["replaces_words"] = json!(replaces);
}

fn answers(c: &Ctx) -> Value {
    let mut entries: Vec<&Value> = arr(&c.st["pending"])
        .iter()
        .filter(|p| p["status"] == "escalated" && !is_hand(p) && c.drawn(p))
        .collect();
    entries.sort_by_key(|p| {
        (
            c.ms(&p["created_at"]).unwrap_or(0),
            p["id"].as_i64().unwrap_or(0),
        )
    });
    let rows: Vec<Value> = entries
        .iter()
        .map(|p| {
            let stop = arr(&c.st["ranges"])
                .iter()
                .flat_map(|r| arr(&r["stops"]))
                .find(|s| s["id"] == p["id"]);
            // Issue 2176: a step for the person's own shell, which is run, not answered.
            let shell = p["shell"].is_object();
            let kind = if shell {
                "answer.kind_shell"
            } else if stop.is_some() {
                "answer.kind_decision"
            } else if p["kind"] == "prompt" || p["plain"]["fixed"]["case"] == "permission_unknown" {
                "answer.kind_permission"
            } else if p["request"].is_i64() {
                // Issue 2882: a question about a request for new work, which has no task.
                "answer.kind_request"
            } else {
                "answer.kind_question"
            };
            let original = str_of(&p["task_id"]).map_or(Value::Null, |t| c.title_of_task(t));
            let words = str_of(&p["task_id"]).and_then(|t| c.words_of_task(t));
            let title = own_title(words, &original);
            let heading = match title.as_str() {
                Some(t) => format!("{} \u{b7} {t}", c.w.get(kind)),
                None => c.w.get(kind),
            };
            // Issue 1416: a range's stop as before, else the entry's own stored answer.
            let recommended = stop
                .map_or(&p["recommend_answer"], |s| &s["recommend_answer"])
                .as_str()
                .filter(|a| *a == "yes" || *a == "no")
                .map_or(Value::Null, |a| json!(a));
            // Issue 1562: the door takes no answer to a prompt that was not recognized.
            let answerable = p["plain"]["fixed"]["case"] != "permission_unknown" && !shell;
            let lines = match p["id"].as_i64().filter(|_| answerable) {
                Some(id) => json!({"yes": format!("makiba answer {id} yes"),
                                   "no": format!("makiba answer {id} no")}),
                None => json!({"yes": null, "no": null}),
            };
            let ctx = &p["context"];
            // Issue 1262: the row; the kind goes to the detail when the title is the task's.
            let kind_words = json!(c.w.get(kind));
            let row = row(
                title_of(&[&title, &kind_words]),
                joined(&[
                    json!(c.project_of_pending(p)),
                    p["task_id"].clone(),
                    if title.as_str().is_some_and(|t| !t.is_empty()) {
                        kind_words.clone()
                    } else {
                        Value::Null
                    },
                ]),
                Some("needs_you"),
                json!(c.w.get("place.needs_you")),
                Value::Null,
            );
            let mut entry = json!({
                "row": row,
                "id": p["id"], "task_id": p["task_id"], "project": c.project_of_pending(p),
                "heading": heading, "question": p["question"],
                "background": ctx["background"], "if_yes": ctx["if_yes"], "if_no": ctx["if_no"],
                "recommend": ctx["recommend"], "why": ctx["why"],
                "recommended_answer": recommended, "age_s": c.age_s(&p["created_at"]),
                "plain": null,
                "range_id": p["range_id"], "stop_line": p["stop_line"],
                "stop_kind": stop.map_or(Value::Null, |s| s["kind"].clone()),
                "lines": lines,
                "shell": shell_part(&p["shell"]),
            });
            add_asked(&mut entry, p);
            add_words(&mut entry, words, &original);
            plain_words(c.w, &mut entry, p);
            // Issue 2907: under the question, as the other lines a yes is about.
            for line in add_requests(c, &mut entry, p) {
                let line = str_of(&line).unwrap_or_default();
                let question = str_of(&entry["question"]).unwrap_or_default();
                entry["question"] = json!(format!("{question}\n{line}"));
                if entry["plain"].is_object() {
                    entry["plain"]["question"] = entry["question"].clone();
                }
            }
            offer_resume(c, &mut entry, p);
            add_issue(c, &mut entry, p);
            offer_explain(c, &mut entry, p);
            entry
        })
        .collect();
    // Issue 1417: an open merge entry waits for the person, not the secretary (spec.md section
    // 11, `secretary_still`).
    let open = arr(&c.st["pending"])
        .iter()
        .filter(|p| p["status"] == "open" && p["kind"] != "merge")
        .count();
    // The card's "Discuss it first" and its mark "Discussing" (screen.md 3.4), the same on
    // every card.
    // Issue 1673: the words of the confirmation the screen draws for an answer, of the card's
    // buttons and of the outcome lines; `{id}` and `{text}` are the screen's to fill.
    let confirm_words: Map<String, Value> = ANSWER_CONFIRM
        .iter()
        .map(|k| {
            (
                k.to_string(),
                json!(c.w.get(&format!("answer.confirm.{k}"))),
            )
        })
        .collect();
    let card_words: Map<String, Value> = ANSWER_CARD
        .iter()
        .map(|k| (k.to_string(), json!(c.w.get(&format!("answer.card.{k}")))))
        .collect();
    // Issue 2174: the words of "explain more", its confirmation, its outcome and its waiting mark.
    let explain_words: Map<String, Value> = ANSWER_EXPLAIN
        .iter()
        .map(|k| {
            (
                k.to_string(),
                json!(c.w.get(&format!("answer.explain.{k}"))),
            )
        })
        .collect();
    json!({"entries": rows, "with_secretary": open,
           "words": {"discuss": c.w.get("answer.discuss"),
                     "discussing": c.w.get("answer.discussing")},
           "card_words": card_words,
           "confirm_words": confirm_words,
           "explain_words": explain_words})
}

/// The keys of `answers.explain_words` (Issue 2174), each from the row `answer.explain.<key>`;
/// the screen puts the entry's id where `{id}` stands and the note or the explanation where
/// `{text}` stands.
const ANSWER_EXPLAIN: [&str; 8] = [
    "control",
    "confirm",
    "send",
    "running",
    "ok",
    "waiting",
    "asked",
    "explained",
];

/// Issue 2174: an entry of the person that takes their explain (the status read's
/// `pending[].explain` is an object) offers it as `lines.explain`, built from its id alone; an
/// entry that takes none has no such key. Each entry carries `explain` as the read has it, null
/// for one that takes none, with the age of each record beside its time.
fn offer_explain(c: &Ctx, entry: &mut Value, p: &Value) {
    let mut explain = p["explain"].clone();
    if !explain.is_object() {
        entry["explain"] = Value::Null;
        return;
    }
    for part in ["asked", "explained"] {
        if explain[part].is_object() {
            explain[part]["age_s"] = c.age_s(&explain[part]["at"]);
        }
    }
    entry["explain"] = explain;
    if let Some(id) = p["id"].as_i64() {
        if !entry["lines"].is_object() {
            entry["lines"] = json!({});
        }
        entry["lines"]["explain"] = json!(format!("makiba answer {id} explain"));
    }
}

/// Issue 2176: an answer entry's `shell`, the step to run in the person's own shell, null for
/// any other entry. Its `command` is built again here from the parts and their checks
/// (`shell_step::line_of`), never taken from the record: null when a part fails them.
fn shell_part(s: &Value) -> Value {
    if !s.is_object() {
        return Value::Null;
    }
    json!({
        "step": s["step"], "command": crate::daemon::shell_step::line_of(s),
        "key": s["key"], "project": s["project"], "value": s["value"], "how": s["how"],
        "version": s["version"], "repo": s["repo"], "after": s["after"], "task": s["task"],
    })
}

/// The keys of `answers.card_words` (Issue 2148), each from the row `answer.card.<key>`; the
/// screen puts the part where `{text}` stands.
const ANSWER_CARD: [&str; 8] = [
    "recommend",
    "if_yes",
    "if_no",
    "background",
    "why",
    "more",
    "copy",
    "after_entry",
];

/// The keys of `answers.confirm_words` (Issue 1673), each from the row `answer.confirm.<key>`.
const ANSWER_CONFIRM: [&str; 16] = [
    "line_yes",
    "line_no",
    "recommended_yes",
    "recommended_no",
    "note",
    "note_sent",
    "note_refused",
    "cancel",
    "send_yes",
    "send_no",
    "card_yes",
    "card_no",
    "running",
    "ok_yes",
    "ok_no",
    "failed",
];

/// Issue 2387: the time the entry was asked (`asked_at`) and the version of what it asks, as the
/// status read gives it (Issue 2390: the one the door compares an answer's `shown` with). A made-up
/// status that names none (`screen_sample`) gets the version of the parts it has.
fn add_asked(entry: &mut Value, p: &Value) {
    entry["asked_at"] = p["created_at"].clone();
    entry["version"] = match p["version"].as_str() {
        Some(v) => json!(v),
        None => json!(
            crate::pending::PendingContext::of(p["context"].clone())
                .version(p["question"].as_str().unwrap_or(""))
        ),
    };
}

/// Issue 1414: an entry of `pending[]` that is a merge the person can approve.
fn is_merge(p: &Value) -> bool {
    p["kind"] == "merge" && p["status"] == "open" && p["id"].is_i64()
}

/// Issue 1681: of an entry of `pending[]` that asks the person about landing a pull request, that
/// pull request (repository in lower case, number) and the entry's rank among those of it, the
/// first the lowest: a hand-merge request; a refusal of the gate; a merge to approve, whose yes
/// lands it; a stop about its tests; a read of GitHub that failed. `None` for every other entry.
fn landing(p: &Value) -> Option<((String, i64), u8)> {
    let m = &p["merge"];
    if is_hand(p) || is_merge(p) {
        let pr = (str_of(&m["repo"])?.to_ascii_lowercase(), m["pr"].as_i64()?);
        let rank = if is_hand(p) { 0 } else { 2 };
        return (is_merge(p) || p["status"] == "escalated").then_some((pr, rank));
    }
    // Only a stop makibad wrote has a case (`pending::PendingContext::own`).
    let fixed = &p["plain"]["fixed"];
    let rank = match str_of(&fixed["case"])? {
        "gate" | "gate_unread" | "gate_pass" | "gate_pass_asks" | "language" => 1,
        "tests" | "test_files" => 3,
        "gate_read" => 4,
        _ => return None,
    };
    let (repo, number) = str_of(&fixed["pr"])?.rsplit_once('#')?;
    let pr = (repo.to_ascii_lowercase(), number.parse().ok()?);
    (p["status"] == "escalated").then_some((pr, rank))
}

/// Issue 1681: one pull request waiting for the person is one card. The ids of the entries that
/// have none: all of a pull request's (`landing`) but the one of the lowest rank, the newest of it.
fn left_out(status: &Value) -> HashSet<i64> {
    let mut entries: Vec<((String, i64), u8, Reverse<i64>)> = arr(&status["pending"])
        .iter()
        .filter_map(|p| {
            let (pr, rank) = landing(p)?;
            Some((pr, rank, Reverse(p["id"].as_i64()?)))
        })
        .collect();
    entries.sort();
    entries
        .windows(2)
        .filter(|w| w[0].0 == w[1].0)
        .map(|w| w[1].2.0)
        .collect()
}

/// What waits for the person, in `project` or (with none given) in all of them, and the projects
/// it is in: the escalated entries of `pending[]`, the merges to approve (Issue 1474) and the
/// proposed ranges (Issue 1464). The entries of one pull request (`landing`) are one.
fn waiting(c: &Ctx, project: Option<&str>) -> (usize, Vec<String>) {
    let here = |p: &Option<String>| project.is_none() || p.as_deref() == project;
    let entries: Vec<(&Value, Option<String>)> = arr(&c.st["pending"])
        .iter()
        .filter(|p| p["status"] == "escalated" || is_merge(p))
        .map(|p| (p, c.project_of_pending(p)))
        .filter(|(_, at)| here(at))
        .collect();
    let mut prs = HashSet::new();
    let count = entries
        .iter()
        .filter(|(p, _)| landing(p).is_none_or(|(pr, _)| prs.insert(pr)))
        .count();
    let proposed: Vec<Option<String>> = arr(&c.st["ranges"])
        .iter()
        .filter(|r| r["status"] == "proposed")
        .map(|r| str_of(&r["project"]).map(String::from))
        .filter(here)
        .collect();
    let setups: Vec<Option<String>> = arr(&c.st["setups"])
        .iter()
        .filter_map(setup_to_approve)
        .map(|slug| Some(slug.to_string()))
        .filter(here)
        .collect();
    let count = count + proposed.len() + setups.len();
    let mut places: Vec<String> = entries
        .into_iter()
        .map(|(_, at)| at)
        .chain(proposed)
        .chain(setups)
        .flatten()
        .collect();
    places.sort();
    places.dedup();
    (count, places)
}

/// Issue 1414: the pending merge entries the person can approve (`kind` `merge`, `status` `open`,
/// as `makiba merge approve` reads them), oldest first. Each shows what the verb prints, copied
/// from `pending[].merge` as the status read gave it, and its control waits for the typed id.
fn merges(c: &Ctx) -> Value {
    let mut entries: Vec<&Value> = arr(&c.st["pending"])
        .iter()
        .filter(|p| is_merge(p) && c.drawn(p))
        .collect();
    entries.sort_by_key(|p| {
        (
            c.ms(&p["created_at"]).unwrap_or(0),
            p["id"].as_i64().unwrap_or(0),
        )
    });
    let rows: Vec<Value> = entries
        .iter()
        .map(|p| {
            let m = &p["merge"];
            let project = c.project_of_pending(p);
            let title = match (str_of(&m["repo"]), m["pr"].as_i64()) {
                (Some(repo), Some(pr)) => json!(format!("{repo}#{pr}")),
                _ => Value::Null,
            };
            let row = row(
                title,
                joined(&[json!(project), p["task_id"].clone()]),
                Some("needs_you"),
                json!(c.w.get("place.needs_you")),
                Value::Null,
            );
            let id = p["id"].as_i64().unwrap_or_default();
            let words = str_of(&p["task_id"]).and_then(|t| c.words_of_task(t));
            let mut approve = typed_control(
                c,
                "range.approve",
                json!({"act": "merge_approve", "id": id.to_string()}),
            );
            // Issue 1469: the words name the merge; the key stays, which the screen checks.
            approve["words"] = json!(c.w.get("merge.approve"));
            let mut card = merge_card(c, m, words);
            yes_no_words(c.w, p, &mut card);
            let mut entry = json!({
                "row": row,
                "card": card,
                "id": p["id"], "task_id": p["task_id"], "project": project,
                "repo": m["repo"], "pr": m["pr"], "head": m["head"], "method": m["method"],
                "verdict": m["verdict"], "reason": m["reason"], "warnings": m["warnings"],
                "approval": m["approval"], "age_s": c.age_s(&p["created_at"]),
                "approve": approve,
            });
            // Issue 2907: after what the gate's words say; no part of what is approved.
            let requests = add_requests(c, &mut entry, p);
            if !requests.is_empty() {
                let gate = [vec![entry["card"]["gate_words"].take()], requests].concat();
                entry["card"]["gate_words"] = joined(&gate);
            }
            add_asked(&mut entry, p);
            // Issue 1603: the warnings in the model's language, for an entry that keeps their
            // parts; `warnings` stays the English the approval is bound to.
            if m["warning_parts"].is_array() {
                let english: Vec<&str> = arr(&m["warnings"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                entry["warning_lines"] = json!(crate::warning_words::lines(
                    &c.w.lang,
                    &english,
                    &m["warning_parts"]
                ));
            }
            add_issue(c, &mut entry, p);
            offer_explain(c, &mut entry, p);
            entry
        })
        .collect();
    json!(rows)
}

/// Issue 1469: what a merge entry's card says, of `pending[].merge`: the pull request's `title`
/// as recorded, or the person's `words` for its Issue, and beside it only fixed phrases and numbers.
fn merge_card(c: &Ctx, m: &Value, words: Option<&Value>) -> Value {
    let warnings = arr(&m["warnings"]).len() as i64;
    let mut card = json!({
        "title": own_title(words, &m["title"]),
        "ask_words": m["pr"].as_i64().map(|pr| c.w.fill("merge.ask", &[n(pr)])),
        "gate_words": joined(&[
            json!(merge_ci(c, m)),
            json!(merge_review(c, &m["review"])),
            merge_build(c, m),
        ]),
        "warnings_words": (warnings > 0).then(|| counted(c, "merge.warnings", warnings)),
        "reason_words": c.w.get("merge.reason"),
    });
    add_words(&mut card, words, &m["title"]);
    card
}

/// Issue 2401: the build manifests the merge entry's test commit declares (`Acceptance-Build`),
/// as the gate recorded them after the acceptance check judged them; null when it declares none.
fn merge_build(c: &Ctx, m: &Value) -> Value {
    let files: Vec<&str> = arr(&m["build_declared"])
        .iter()
        .filter_map(|f| f.as_str())
        .collect();
    if files.is_empty() {
        return Value::Null;
    }
    json!(c.w.fill("merge.build", &[("files", files.join(", "))]))
}

/// `count` in the words of `key`: its `.one` for 1, else its `.many`.
fn counted(c: &Ctx, key: &str, count: i64) -> String {
    let form = if count == 1 { "one" } else { "many" };
    c.w.fill(&format!("{key}.{form}"), &[n(count)])
}

/// The CI of a merge entry: at its test commit, when it declares one, and at its head. Issue
/// 1530: an entry of a repository without CI (`verdict` `no_ci`) says so instead, and one of a
/// repository whose workflows only publish (`no_ci_publish`, Issue 1539) says what a yes also says.
fn merge_ci(c: &Ctx, m: &Value) -> String {
    match str_of(&m["verdict"]) {
        Some("no_ci") => return c.w.get("merge.ci.none").to_string(),
        Some("no_ci_publish") => return c.w.get("merge.ci.publish").to_string(),
        _ => {}
    }
    let result = |v: &Value| {
        c.w.get(match str_of(v) {
            Some("passed") => "merge.ci.passed",
            Some("failed") => "merge.ci.failed",
            Some("running") => "merge.ci.running",
            _ => "merge.ci.not_read",
        })
    };
    let head = ("b", result(&m["ci_head"]));
    if m["test_commit"].is_string() {
        let test = ("a", result(&m["ci_test_commit"]));
        c.w.fill("merge.ci.test", &[test, head])
    } else {
        c.w.fill("merge.ci.head", &[head])
    }
}

/// The diff review of a merge entry, as its gate event judged it.
fn merge_review(c: &Ctx, review: &Value) -> String {
    let f = &review["findings"];
    let counts = match (
        f["blocker"].as_i64(),
        f["major"].as_i64(),
        f["minor"].as_i64(),
    ) {
        (Some(b), Some(ma), Some(mi)) => Some([
            ("a", counted(c, "merge.blocker", b)),
            ("b", counted(c, "merge.major", ma)),
            ("c", counted(c, "merge.minor", mi)),
        ]),
        _ => None,
    };
    match (str_of(&review["state"]), counts) {
        (Some("passed"), Some(k)) => c.w.fill("merge.review.passed", &k),
        (Some("passed"), None) => c.w.get("merge.review.passed_only"),
        (Some("blockers"), Some(k)) => c.w.fill("merge.review.found", &k),
        (Some("not-required"), _) => c.w.get("merge.review.not_required"),
        (Some("none"), _) => c.w.get("merge.review.none"),
        (Some("stale"), _) => c.w.get("merge.review.stale"),
        (Some(_), _) => c.w.get("merge.review.not_established"),
        (None, _) => c.w.get("merge.review.not_read"),
    }
}

/// Issue 1447: an entry of `pending[]` that asks the person to merge a pull request by hand.
fn is_hand(p: &Value) -> bool {
    p["merge"]["hand"] == true
}

/// Issue 1447: the pull requests the person must merge on GitHub, oldest first. A row has no line
/// and no control: the merge closes it.
fn hand_merges(c: &Ctx) -> Vec<Value> {
    let mut entries: Vec<&Value> = arr(&c.st["pending"])
        .iter()
        .filter(|p| p["status"] == "escalated" && is_hand(p) && c.drawn(p))
        .collect();
    entries.sort_by_key(|p| {
        (
            c.ms(&p["created_at"]).unwrap_or(0),
            p["id"].as_i64().unwrap_or(0),
        )
    });
    entries
        .iter()
        .map(|p| {
            let m = &p["merge"];
            let project = c.project_of_pending(p);
            let (repo, pr) = (str_of(&m["repo"]).unwrap_or(""), m["pr"].as_i64());
            let (name, link) = match pr {
                Some(pr) if !repo.is_empty() => (
                    json!(format!("{repo}#{pr}")),
                    json!(format!("https://github.com/{repo}/pull/{pr}")),
                ),
                _ => (Value::Null, Value::Null),
            };
            let title = arr(&c.st["pull_requests"])
                .iter()
                .find(|q| {
                    pr.is_some()
                        && q["pr"].as_i64() == pr
                        && str_of(&q["repo"]).is_some_and(|r| r.eq_ignore_ascii_case(repo))
                })
                .map_or(Value::Null, |q| q["title"].clone());
            let words = str_of(&p["task_id"]).and_then(|t| c.words_of_task(t));
            let (original, title) = (title.clone(), own_title(words, &title));
            // The secretary's own line for a case it told; else the cause's words.
            let reason = match str_of(&m["cause"]) {
                Some("told") | None => m["reason"].clone(),
                Some(cause) => {
                    let asks = p["plain"]["fixed"]["case"] == "hand_pass_asks";
                    json!(hand_cause(c.w, cause, asks))
                }
            };
            let mut detail = vec![
                json!(project),
                p["task_id"].clone(),
                json!(c.w.get("hand.title")),
            ];
            // Issue 1574: what goes first, in this screen's own language.
            detail.extend(arr(&m["after"]).iter().filter_map(|a| {
                let key = if a["after"] == "issue" {
                    "pr.order.issue"
                } else {
                    "pr.order.pr"
                };
                Some(json!(c.w.fill(key, &[n(a["number"].as_i64()?)])))
            }));
            detail.extend(from_requests(c, p));
            let row = row(
                title_of(&[&title, &name]),
                joined(&detail),
                Some("needs_you"),
                json!(c.w.get("place.needs_you")),
                Value::Null,
            );
            let mut entry = json!({
                "row": row,
                "id": p["id"], "task_id": p["task_id"], "project": project,
                "repo": m["repo"], "pr": m["pr"], "title": title, "head": m["head"],
                "link": link, "cause": m["cause"], "reason": reason,
                "age_s": c.age_s(&p["created_at"]),
            });
            add_requests(c, &mut entry, p);
            add_asked(&mut entry, p);
            add_words(&mut entry, words, &original);
            yes_no_words(c.w, p, &mut entry);
            entry
        })
        .collect()
}

/// Issue 1437: the Issue of the task of the pending entry `p` (`repo`, `number`, `title`), as
/// `pending[].issue` gave it, as `issue` of its row; a row without one has no such key.
fn add_issue(c: &Ctx, row: &mut Value, p: &Value) {
    let i = &p["issue"];
    if i["number"].is_i64() {
        let words = c.words(str_of(&i["repo"]), &i["number"], &i["title"]);
        let mut issue = json!({"repo": i["repo"], "number": i["number"],
                               "title": own_title(words, &i["title"])});
        add_words(&mut issue, words, &i["title"]);
        row["issue"] = issue;
    }
}

/// Issue 2907: the requests the work of the pending entry `p` came from (`{request, source}`), as
/// `from_requests` of its entry, empty for any other. Answers the sentences that say so.
fn add_requests(c: &Ctx, entry: &mut Value, p: &Value) -> Vec<Value> {
    entry["from_requests"] = arr(&p["from_requests"])
        .iter()
        .map(|r| json!({"request": r["request"], "source": r["source"]}))
        .collect();
    from_requests(c, p)
}

fn control(c: &Ctx, key: &str, line: Value) -> Value {
    json!({"key": key, "words": c.w.get(key), "line": line, "confirm": null})
}

/// A control whose line waits for the person to type `id` (screen-acts.md section 5): no line,
/// and in `confirm` what `confirmed` builds it from and what the person is asked to type.
fn typed_control(c: &Ctx, key: &str, mut confirm: Value) -> Value {
    let id = confirm["id"].as_str().unwrap_or_default().to_string();
    confirm["type_words"] = json!(c.w.fill("act.type_id", &[("id", id)]));
    let mut ctl = control(c, key, Value::Null);
    ctl["confirm"] = confirm;
    ctl
}

/// The settings a person may change (Issue 1729): the organization's, then each project's, those
/// a person really changes (`main`) apart from the rest.
fn settings_part(c: &Ctx) -> Value {
    let all = arr(&c.st["settings"]);
    let group = |project: Option<&str>| {
        let of = |main: bool| -> Vec<Value> {
            all.iter()
                .filter(|v| str_of(&v["project"]) == project)
                .filter_map(|v| {
                    let s = settings::find(str_of(&v["key"])?)?;
                    (s.main == main).then(|| setting_entry(c, s, v, project))
                })
                .collect()
        };
        json!({"project": project, "main": of(true), "rest": of(false)})
    };
    let groups: Vec<Value> = std::iter::once(None)
        .chain(c.projects.iter().map(|(slug, _)| Some(slug.as_str())))
        .map(group)
        .collect();
    let word = |key: &str| c.w.get(&format!("settings.{key}"));
    json!({
        "words": {"open": word("open"), "close": word("close"), "main": word("main"),
                  "rest": word("rest"), "organization": word("organization"),
                  "change": word("change"), "cancel": word("cancel"), "send": word("send")},
        "groups": groups,
    })
}

/// One setting: `v` is its row of the status read. A choice has its line; a value the person types
/// has it from [`confirmed`]. `confirm_words` are shown before what loosens is sent.
fn setting_entry(c: &Ctx, s: &Setting, v: &Value, project: Option<&str>) -> Value {
    let key = s.key;
    let value = &v["value"];
    let sendable = project.is_none_or(project_ok);
    let none = value.is_null() || value == "";
    let mut value_words = if !none {
        str_of(value).map_or_else(|| value.to_string(), String::from)
    } else if key == settings::ASKING_KEY || key == settings::CAPACITY_KEY {
        c.w.get("settings.unknown")
    } else {
        c.w.get("settings.unset")
    };
    let (mut hint, mut choices, mut confirm) = (Value::Null, Value::Null, Value::Null);
    let kind = match s.kind {
        Kind::Choice(values, prefix) => {
            let words = |one: &str| c.w.get(&format!("{prefix}{one}"));
            if !none && let Some(v) = str_of(value) {
                value_words = words(v);
            }
            let list: Vec<Value> = values()
                .into_iter()
                .enumerate()
                .map(|(i, one)| {
                    let loosens = matches!(s.loosens, Loosens::Values(l) if l.contains(&one));
                    let first = format!("setting.{key}.{one}.confirm");
                    json!({"number": i + 1, "value": one, "words": words(one),
                           "now": value == one, "loosens": loosens,
                           "confirm_words": loosens.then(|| c.w.get(&first)),
                           "line": sendable.then(|| config_line(key, one, project))})
                })
                .collect();
            choices = json!(list);
            "choice"
        }
        Kind::List(row) | Kind::Path(row) => {
            hint = json!(c.w.get(row));
            if sendable {
                confirm = json!({"act": "setting", "key": key, "project": project});
            }
            if matches!(s.kind, Kind::List(_)) {
                "list"
            } else {
                "path"
            }
        }
        Kind::Number(row) => {
            hint = json!(c.w.get(row));
            if sendable {
                confirm = json!({"act": "setting", "key": key, "project": project});
            }
            "number"
        }
        Kind::Hidden => "hidden",
    };
    let loosens = matches!(s.loosens, Loosens::Any);
    json!({"key": key, "name": c.w.get(&format!("setting.{key}")),
           "does": c.w.get(&format!("setting.{key}.does")), "kind": kind,
           "value": value, "set": v["set"], "value_words": value_words, "hint_words": hint,
           "loosens": loosens,
           "confirm_words": loosens.then(|| c.w.get(&format!("setting.{key}.confirm"))),
           "choices": choices, "confirm": confirm})
}

/// A project name `config` takes, which is one shell word and never a flag (wider than [`slug_ok`]:
/// `_shop`).
fn project_ok(slug: &str) -> bool {
    crate::daemon::door::plain_name("project", slug).is_ok()
}

/// The command that sets `key`; `word` is its value as one shell word.
pub(crate) fn config_line(key: &str, word: &str, project: Option<&str>) -> String {
    let of = project.map_or_else(String::new, |p| format!(" --project {p}"));
    format!("makiba config set {key} {word}{of}")
}

/// The line that sets a setting the person types (Issue 1729) to `typed`, as one shell word; the
/// door checks the value. Null for any other setting, for a project where it has none or the other
/// way round (a setting with the organization's as its default has both), and for a value that
/// would not arrive as it was typed.
fn typed_setting(k: &Value, typed: &str) -> Value {
    let Some(s) = str_of(&k["key"]).and_then(settings::find) else {
        return Value::Null;
    };
    let project = str_of(&k["project"]);
    // Issue 2419: a setting with the organization's as its default takes both.
    let scope = match project {
        Some(p) => s.per_project && project_ok(p),
        None => (!s.per_project || s.org_default) && k["project"].is_null(),
    };
    let plain = !typed.starts_with('-') && !typed.chars().any(char::is_control);
    let typable = match s.kind {
        Kind::List(_) | Kind::Path(_) => true,
        Kind::Number(_) => crate::daemon::dispatch::capacity_value(typed).is_some(),
        Kind::Choice(..) | Kind::Hidden => false,
    };
    if !scope || !plain || !typable {
        return Value::Null;
    }
    json!(config_line(s.key, &quote(typed), project))
}

/// Issue 1629: the project name of a kept setup proposal that waits for the person's approval:
/// one with a name that nothing blocks.
fn setup_to_approve(s: &Value) -> Option<&str> {
    str_of(&s["slug"]).filter(|_| s["blocked"].is_null())
}

/// Issue 1580: the kept setup proposals (`setups`, `daemon::door::setups`), each with its
/// reasons and notes in the words' language, and its approval while it can be applied.
fn setups(c: &Ctx) -> Vec<Value> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    arr(&c.st["setups"])
        .iter()
        .map(|s| {
            let (repo, slug, read) = (text(&s["repo"]), str_of(&s["slug"]), &s["read"]);
            let of_repo = [("repo", repo.clone()), ("x", text(&s["slug"]))];
            let owner = (s["add_owner"] == true).then(|| {
                let name = repo.split('/').next().unwrap_or("").to_ascii_lowercase();
                let reason = c.w.fill("setup.owner", &[("x", name.clone())]);
                json!({"name": name, "reason": reason})
            });
            let hosts: Vec<Value> = arr(&s["hosts"])
                .iter()
                .map(|h| {
                    let reasons: Vec<String> = arr(&h["sources"])
                        .iter()
                        .map(|from| {
                            let key = format!("setup.host.{}", text(&from["kind"]));
                            let count = from["n"].as_u64().unwrap_or_default();
                            c.w.fill(&key, &[("path", text(&from["path"])), n(count)])
                        })
                        .collect();
                    json!({"host": h["host"], "reason": reasons.join("; ")})
                })
                .collect();
            let mut notes = Vec::new();
            // Issue 1584: no shell showed a read the secretary asked for: the card says who
            // asked and how a change is checked there.
            if s["asked_by"] == "secretary" {
                notes.push(c.w.get("setup.note.secretary").to_string());
                if let Some(word) = str_of(&s["ci_words"]) {
                    notes.push(c.w.get(&format!("setup.{word}")).to_string());
                }
            }
            if s["register"] == true {
                notes.push(c.w.fill("setup.note.register", &of_repo));
            } else if slug.is_some() {
                notes.push(c.w.fill("setup.note.registered", &of_repo));
            }
            let had = text(&s["hosts_read"]);
            if !had.is_empty() {
                let list = had.split(',').collect::<Vec<_>>().join(", ");
                notes.push(c.w.fill("setup.note.kept", &[("x", list)]));
            }
            // Issue 1996: each tool group whose folders under home the approval lets the
            // project's workers read, with the files that show it.
            for r in arr(&s["reads"]) {
                let group = text(&r["group"]);
                let list: Vec<String> = crate::agents::read_scope::paths_of(&group)
                    .unwrap_or_default()
                    .iter()
                    .map(|e| crate::agents::read_scope::spelled(e))
                    .collect();
                let from: Vec<String> = arr(&r["sources"]).iter().map(text).collect();
                let vals = [
                    ("x", group),
                    ("path", from.join(", ")),
                    ("list", list.join(", ")),
                ];
                notes.push(c.w.fill("setup.note.reads", &vals));
            }
            for note in arr(&s["notes"]) {
                let key = format!("setup.note.{}", text(&note["kind"]));
                let vals = [
                    ("repo", repo.clone()),
                    ("x", text(&note["x"])),
                    ("path", text(&note["path"])),
                ];
                notes.push(c.w.fill(&key, &vals));
            }
            // Issue 2328: each requirement of the repository, from the one source `makiba setup`
            // and the secretary's notice use.
            notes.extend(crate::daemon::setup_requirements::lines(
                &s["requirements"],
                c.w,
            ));
            let blocked = str_of(&s["blocked"]);
            if let Some(why) = blocked {
                notes.push(c.w.fill(&format!("setup.note.{why}"), &of_repo));
            }
            // Issue 1865: what the approval also does after the items above, after every other
            // note, so a frame of today draws it.
            let checks = text(&s["checks"]["value"]);
            if !checks.is_empty() {
                let list = checks.split(',').collect::<Vec<_>>().join(", ");
                let vals = [("repo", repo.clone()), ("x", list)];
                notes.push(c.w.fill("setup.note.checks", &vals));
            }
            if s["ruleset"] == true {
                notes.push(c.w.fill("setup.note.ruleset", &[("repo", repo.clone())]));
            }
            let pull = &s["pull"];
            if pull.is_object() {
                let line = text(&pull["line"]);
                let mut files = Vec::new();
                if pull["trust_list"].is_array() {
                    // Issue 2396: where the pull request puts it (`.makiba/` under `limits`).
                    files.push(if pull["trust_file"] == ".makiba/trust-paths" {
                        ".makiba/trust-paths"
                    } else {
                        ".github/trust-paths"
                    });
                }
                if line != "present" {
                    files.push(".github/acceptance-approvers");
                }
                if !files.is_empty() {
                    let vals = [("repo", repo.clone()), ("x", files.join(", "))];
                    notes.push(c.w.fill("setup.note.pull", &vals));
                }
                if line == "unknown" {
                    notes.push(c.w.get("setup.note.pull_line").to_string());
                }
            }
            let to_approve = setup_to_approve(s);
            let approve = to_approve.map(|slug| {
                let mut ctl = control(c, "setup.approve", Value::Null);
                ctl["confirm"] = json!({"act": "setup", "id": slug, "read_id": read});
                ctl
            });
            // Issue 1629: the card's tag, only while it waits for the person.
            let row = row(
                json!(repo),
                json!(slug),
                to_approve.map(|_| "needs_you"),
                json!(c.w.get("place.needs_you")),
                Value::Null,
            );
            json!({"row": row, "repo": repo, "slug": slug, "read": read, "owner": owner,
                   "hosts": hosts, "notes": notes, "approve": approve})
        })
        .collect()
}

/// Issue 1580: the line of a `setup` control, which waits for no typed text: `makiba setup <repo>
/// --slug <slug> --read <read>` (without `--yes`, which the frame adds as for a range's approval).
/// Given only when `kept` (`daemon::door::setups`) holds that read of that slug and it can be
/// applied; the syntax of what it is built from is checked again. Otherwise null.
pub fn setup_line(control: &Value, kept: &[Value]) -> Value {
    let k = &control["confirm"];
    let (Some("setup"), Some(slug), Some(read)) =
        (str_of(&k["act"]), str_of(&k["id"]), k["read_id"].as_i64())
    else {
        return Value::Null;
    };
    let current = kept
        .iter()
        .find(|s| s["read"] == json!(read) && s["slug"] == json!(slug) && s["blocked"].is_null());
    // The names `setup` takes (`_shop`, `acme/.github`), wider than [`slug_ok`] and [`repo_ok`]:
    // one shell word each, never read as a flag.
    let word = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match current.and_then(|s| str_of(&s["repo"])) {
        Some(repo)
            if repo
                .split_once('/')
                .is_some_and(|(o, r)| word(o) && word(r))
                && word(slug) =>
        {
            json!(format!("makiba setup {repo} --slug {slug} --read {read}"))
        }
        _ => Value::Null,
    }
}

/// The line of a control behind a typed confirmation (Issue 570), given only when `typed` equals
/// the id the control shows, exactly: `makiba range approve <id> --read <read> --mode <mode>`
/// (without `--yes`: the command prints the draft and asks), `makiba merge approve <id>` (Issue
/// 1414, without `--yes` too: it prints the entry's text and asks), `makiba range resume <id>`
/// (Issue 1665, without `--yes` too) or `makiba close <task> --abandon`. The act `setting` (Issue
/// 1729) shows no id: what is typed is the value ([`typed_setting`]).
/// It checks the syntax of what it builds from and nothing more: it cannot know that the control
/// came from the model, so the caller passes the control it showed. Otherwise null.
pub fn confirmed(control: &Value, typed: &str) -> Value {
    let k = &control["confirm"];
    if k["act"] == "setting" {
        return typed_setting(k, typed);
    }
    let Some(id) = k["id"].as_str() else {
        return Value::Null;
    };
    if typed != id {
        return Value::Null;
    }
    match str_of(&k["act"]) {
        Some("approve") => {
            let digits = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
            let range = if digits { id.parse::<i64>().ok() } else { None };
            match (range, k["read_id"].as_i64(), str_of(&k["mode"])) {
                (Some(id), Some(read), Some(m @ ("human" | "acceptance"))) => {
                    json!(format!(
                        "makiba range approve {id} --read {read} --mode {m}"
                    ))
                }
                _ => Value::Null,
            }
        }
        Some("merge_approve") => {
            let digits = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
            match id.parse::<i64>() {
                Ok(n) if digits => json!(format!("makiba merge approve {n}")),
                _ => Value::Null,
            }
        }
        // Issue 1665: without `--yes` too: it prints what resuming replaces and asks.
        Some("resume") => match id.parse::<i64>() {
            Ok(n) if id.bytes().all(|b| b.is_ascii_digit()) => {
                json!(format!("makiba range resume {n}"))
            }
            _ => Value::Null,
        },
        Some("abandon") if task_ok(id) => json!(format!("makiba close {id} --abandon")),
        // Issue 1583.
        Some("update") if id == "latest" => json!("makiba upgrade"),
        Some("update") if crate::upgrade::is_version(id) => {
            json!(format!("makiba upgrade --version {id}"))
        }
        _ => Value::Null,
    }
}

/// The rows gone wrong, as (the band of the whole organization, the task failures): a row with
/// no project goes in the band (screen.md section 2, round 5), never filtered, at most two shown;
/// the others are "Failures", at most three shown. Each list keeps the order below.
fn failures(c: &Ctx) -> (Value, Value) {
    let st = c.st;
    let secretary_down = arr(&st["anomalies"])
        .iter()
        .any(|a| a["rule"] == "secretary_gone" || a["rule"] == "secretary_still");
    // (kind, task, since, notice, reason, words)
    let mut raw: Vec<(String, Option<String>, Value, Value, Value, String)> = Vec::new();
    if st["makibad"]["running"] != true {
        let mins = c
            .age_s(&st["makibad"]["heartbeat_at"])
            .as_i64()
            .unwrap_or(0)
            / 60;
        raw.push((
            "makibad_silent".into(),
            None,
            st["makibad"]["heartbeat_at"].clone(),
            Value::Null,
            Value::Null,
            c.w.fill("top.stopped", &[n(mins)]),
        ));
    }
    for a in arr(&st["anomalies"]) {
        let rule = str_of(&a["rule"]).unwrap_or("").to_string();
        raw.push((
            rule.clone(),
            str_of(&a["task_id"]).map(String::from),
            a["since"].clone(),
            a["notice"].clone(),
            // Issue 1774: an unasked question shows its first line; other rules have none.
            a["question"].clone(),
            c.anomaly_words(&rule),
        ));
    }
    for r in arr(&st["runs"]) {
        if r["status"] == "failed" && r["stage"] == "failed" {
            let since = if r["notice"]["written_at"].is_string() {
                r["notice"]["written_at"].clone()
            } else {
                r["since"].clone()
            };
            raw.push((
                "launch_failed".into(),
                str_of(&r["task_id"]).map(String::from),
                since,
                r["notice"].clone(),
                r["failed_reason"].clone(),
                c.w.get("fail.did_not_start"),
            ));
        }
    }
    if st["next_work"]["status"] == "error" {
        raw.push((
            "scan_failed".into(),
            None,
            st["next_work"]["scanned_at"].clone(),
            Value::Null,
            st["next_work"]["error"].clone(),
            c.w.get("ready.check_failed"),
        ));
    }
    let mut rows: Vec<(i64, i64, Value)> = raw
        .into_iter()
        .map(|(kind, task, since, notice, reason, words)| {
            let project = task.as_deref().and_then(|t| c.project_of_task(t));
            let since_ms = c.ms(&since).unwrap_or(0);
            let pending = task.as_deref().and_then(|t| c.escalated(t));
            let acted = task
                .as_deref()
                .and_then(|t| c.run(t))
                .and_then(|r| c.ms(&r["secretary_acted_at"]));
            let (who, who_words): (&str, Vec<String>) = if pending.is_some() {
                ("you", vec![c.w.get("who.you")])
            } else if kind == "makibad_silent" || secretary_down {
                ("nobody", vec![c.w.get("who.nobody")])
            } else if acted.is_some_and(|a| a > since_ms) {
                (
                    "looking",
                    vec![c.w.get("who.secretary"), c.w.get("who.looking")],
                )
            } else if notice["state"] == "delivered" {
                let mins = c.age_s(&notice["delivered_at"]).as_i64().unwrap_or(0) / 60;
                (
                    "told",
                    vec![c.w.get("who.secretary"), c.w.fill("who.told", &[n(mins)])],
                )
            } else {
                ("no_sign", vec![c.w.get("who.no_sign")])
            };
            let unattended = who == "nobody" || who == "no_sign";
            let mut controls = Vec::new();
            if kind == "makibad_silent" {
                let mut up = control(c, "act.in_shell", json!("makiba up"));
                up["key"] = json!("act.up");
                controls.push(up);
            } else {
                // Issue 1681: only a question with a card can be shown.
                let card = task.as_deref().and_then(|t| {
                    arr(&c.st["pending"])
                        .iter()
                        .find(|p| p["task_id"] == t && p["status"] == "escalated" && c.drawn(p))
                });
                if let Some(p) = card {
                    let mut show = control(c, "act.show_question", Value::Null);
                    show["pending_id"] = p["id"].clone();
                    controls.push(show);
                }
                let fixed =
                    kind == "launch_failed" || kind == "scan_failed" || rule_key(&kind).is_some();
                let look = if !fixed {
                    Value::Null
                } else {
                    match task.as_deref().filter(|t| task_ok(t)) {
                        Some(t) => json!(send_line(&format!("Please look at {kind} on task {t}."))),
                        None => json!(send_line(&format!("Please look at {kind}."))),
                    }
                };
                controls.push(control(c, "act.ask_look", look));
                if task.is_some() {
                    controls.push(control(c, "act.history", Value::Null));
                }
                if kind == "launch_failed" {
                    let ab = match task.as_deref().filter(|t| task_ok(t)) {
                        Some(t) => typed_control(
                            c,
                            "act.abandon",
                            json!({"act": "abandon", "id": t,
                                   "words": c.w.get("act.abandon_confirm")}),
                        ),
                        None => control(c, "act.abandon", Value::Null),
                    };
                    controls.push(ab);
                }
            }
            let (original, reference) = match task.as_deref() {
                Some(t) => (
                    c.title_of_task(t),
                    c.reference(&project, &c.issue_of_task(t)),
                ),
                None => (Value::Null, Value::Null),
            };
            let own = task.as_deref().and_then(|t| c.words_of_task(t));
            let title = own_title(own, &original);
            let group = if project.is_none() {
                if kind == "makibad_silent" { 0 } else { 1 }
            } else if unattended {
                2
            } else {
                3
            };
            // Issue 1262: the row: the failure's words are its state's words.
            let mut detail_parts = vec![reference.clone()];
            detail_parts.extend(who_words.iter().map(|w| json!(w)));
            let words_v = json!(words);
            let three = row(
                title_of(&[&title, &words_v]),
                joined(&detail_parts),
                Some(if unattended { "unattended" } else { "failed" }),
                words_v.clone(),
                Value::Null,
            );
            let mut row = json!({
                "kind": kind, "project": project, "ref": reference, "task_id": task,
                "title": title, "words": words, "reason": reason, "who": who,
                "who_words": who_words, "unattended": unattended, "since": since,
                "age_s": c.age_s(&since), "controls": controls, "row": three,
            });
            add_words(&mut row, own, &original);
            // Issue 1774: an unasked question's row names the secretary's turn beside its
            // question (the reason).
            if kind == "unasked_question"
                && let Some(a) = arr(&st["anomalies"]).iter().find(|a| {
                    a["rule"] == kind.as_str() && a["since"] == since && a["question"] == reason
                })
            {
                row["turn"] = a["turn"].clone();
            }
            (group, -since_ms, row)
        })
        .collect();
    rows.sort_by_key(|(g, s, _)| (*g, *s));
    let (band, tasks): (Vec<Value>, Vec<Value>) = rows
        .into_iter()
        .map(|(_, _, r)| r)
        .partition(|r| r["project"].is_null());
    let list = |rows: Vec<Value>, cap: usize| {
        let shown: Vec<Value> = rows.iter().take(cap).cloned().collect();
        let rest = &rows[shown.len()..];
        json!({
            "rows": rows,
            "shown": shown,
            "more": rest.len(),
            "more_unattended": rest.iter().filter(|r| r["unattended"] == true).count(),
        })
    };
    let mut band = list(band, 2);
    band["heading_words"] = json!(c.w.get("band.whole"));
    let mut tasks = list(tasks, 3);
    // Issue 1192: the heading and the fold line's words. The stuck rows past the cap are named by
    // their projects, each once, in the rows' order.
    let more = tasks["more"].as_u64().unwrap_or(0);
    let stuck = tasks["more_unattended"].as_u64().unwrap_or(0);
    let mut where_: Vec<String> = Vec::new();
    for r in arr(&tasks["rows"]).iter().skip(arr(&tasks["shown"]).len()) {
        if r["unattended"] == true
            && let Some(p) = str_of(&r["project"])
            && !where_.iter().any(|w| w == p)
        {
            where_.push(p.to_string());
        }
    }
    tasks["words"] = json!({
        "heading": c.w.get("fail.title"),
        "more": if more > 0 { json!(c.w.fill("list.more", &[n(more)])) } else { Value::Null },
        "more_stuck": if stuck > 0 {
            json!(c.w.fill("fail.fold_stuck", &[n(stuck), ("x", where_.join(", "))]))
        } else {
            Value::Null
        },
    });
    (band, tasks)
}

fn place_words(c: &Ctx, place: &str) -> String {
    let key = match place {
        "landed" => "place.merged",
        "closed" => "place.closed",
        "waiting_person" => "place.needs_you",
        "review" => "place.in_review",
        "in_work" => "place.working.long",
        "not_in" => "place.not_started",
        "skipped" => "place.skipped",
        other => return other.to_string(),
    };
    c.w.get(key)
}

/// The words of a stage or a `why` the screen knows; else the record's text as written.
/// `repo` is the repository of the item's project, when recorded.
fn detail(c: &Ctx, item: &Value, repo: Option<&str>) -> Value {
    let mut parts = vec![own_detail(c, item, repo)];
    parts.extend(held_questions(item));
    joined(&parts)
}

/// Issue 1754: each question for the person that holds a pull request the item or candidate
/// waits for (`held`), as `#<issue>: <its first line>`, in the order it waits for them. The
/// question is the secretary's own text.
fn held_questions(item: &Value) -> Vec<Value> {
    arr(&item["held"])
        .iter()
        .map(|h| {
            let first = str_of(&h["question"])
                .and_then(|q| q.lines().next())
                .unwrap_or_default();
            json!(format!("#{}: {first}", h["issue"]))
        })
        .collect()
}

/// Issue 2884: that a candidate's work came from a request, once for each program that handed one
/// over, or that where it came from is not known. Issue 2907: also of a pending entry, which has
/// no `origin_unread`.
fn from_requests(c: &Ctx, k: &Value) -> Vec<Value> {
    let sources: std::collections::BTreeSet<&str> = arr(&k["from_requests"])
        .iter()
        .map(|r| str_of(&r["source"]).unwrap_or("-"))
        .collect();
    let mut out: Vec<Value> = sources
        .into_iter()
        .map(|s| json!(c.w.fill("range.from_request", &[("source", s.to_string())])))
        .collect();
    if !arr(&k["origin_unread"]).is_empty() {
        out.push(json!(c.w.get("range.origin_unread")));
    }
    out
}

fn own_detail(c: &Ctx, item: &Value, repo: Option<&str>) -> Value {
    let task = str_of(&item["task_id"]);
    // The item's pull request: the row of its current pull request (`current_repo`,
    // `current_pr`, Issue 569: also a second run on a shared open pull request, which
    // pull_requests[] lists once, with another task), else the row of its task, else the row of
    // its own landed number in its project's repository.
    let prs = arr(&c.st["pull_requests"]);
    let by_current = match (str_of(&item["current_repo"]), item["current_pr"].as_i64()) {
        (Some(r), Some(nr)) => prs
            .iter()
            .find(|p| p["pr"] == nr && str_of(&p["repo"]).is_some_and(|pr| eq_repo(pr, r))),
        _ => None,
    };
    let by_task = by_current.or_else(|| task.and_then(|t| prs.iter().find(|p| p["task_id"] == t)));
    let by_number = || {
        let (Some(r), Some(nr)) = (repo, item["pr"].as_i64()) else {
            return None;
        };
        prs.iter()
            .find(|p| p["pr"] == nr && str_of(&p["repo"]).is_some_and(|pr| eq_repo(pr, r)))
    };
    let pr_ci = by_task.or_else(by_number).map(|p| p["ci"].clone());
    // `<prefix> #12 #34`: every number, written "12, #34" into the key's `#{n}`.
    let waits = |s: &str, prefix: &str, key: &str| -> Option<String> {
        let rest = s.strip_prefix(prefix)?;
        let nums: Option<Vec<i64>> = rest
            .split_whitespace()
            .map(|t| t.strip_prefix('#').and_then(|d| d.parse::<i64>().ok()))
            .collect();
        let nums = nums.filter(|v| !v.is_empty())?;
        let joined = nums
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", #");
        Some(c.w.fill(key, &[n(joined)]))
    };
    if let Some(stage) = str_of(&item["stage"]) {
        let words = match stage {
            "ci" => match pr_ci.as_ref().and_then(|v| v.as_str()) {
                Some("running") => Some(c.w.get("stage.checks_running")),
                Some("failed") => Some(c.w.get("stage.checks_failed")),
                _ => None,
            },
            "to_land" => Some(c.w.get("stage.ready_to_merge")),
            "no_pr" => Some(c.w.get("stage.no_pr")),
            "launching" => Some(c.w.get("stage.starting")),
            "design_only" => Some(c.w.get("stage.design_only")),
            // Issue 2932: started by a lane with its design, before the person's yes to it.
            "at_work" if item["design_first"] == true => Some(c.w.get("stage.design_only")),
            s => waits(s, "waits_landing", "stage.waits_landing"),
        };
        if let Some(w) = words {
            return json!(w);
        }
        // A stage the screen has no words for, with no `why`, is shown by its record name.
        if item["why"].is_null() && !matches!(stage, "ci" | "at_work" | "launch_failed" | "parked")
        {
            return json!(stage);
        }
    }
    let why = match str_of(&item["why"]) {
        // Each count a free slot needs below its limit (Issue 613) waits for a free place.
        Some("no_slot" | "at_once" | "max_concurrent_workers") => {
            json!(c.w.get("stage.free_place"))
        }
        Some("budget") => json!(c.w.get("stage.budget")),
        Some(w) => waits(w, "waits_for", "stage.waits_for")
            .or_else(|| waits(w, "waits_landing", "stage.waits_landing"))
            // Issue 2932: the lane's limit of designs without the person's yes.
            .or_else(|| {
                let open = w.strip_prefix("designs_open ")?.parse::<i64>().ok()?;
                Some(c.w.fill("stage.designs_open", &[n(open)]))
            })
            .map_or_else(|| json!(w), |s| json!(s)),
        None => Value::Null,
    };
    // Issue 2932: not started yet, and a lane starts it with its design.
    if task.is_none() && item["design_first"] == true {
        return joined(&[why, json!(c.w.get("stage.design_first"))]);
    }
    why
}

fn ranges(c: &Ctx) -> (Value, Value, Value) {
    let mut out = Vec::new();
    let mut flagged = Vec::new();
    for r in arr(&c.st["ranges"]) {
        let project = str_of(&r["project"]).map(String::from);
        let mut items = Vec::new();
        let mut dns = 0;
        // Issue 1262: the items the range's line counts as failed, and as waiting for the person.
        let mut troubled = 0;
        let mut waiting = 0;
        // A stop of the whole range (a budget spent) waits for the person with no task.
        let mut flag = arr(&c.st["pending"])
            .iter()
            .any(|p| p["status"] == "escalated" && p["range_id"] == r["id"]);
        for i in arr(&r["items"]) {
            let place = str_of(&i["place"]).unwrap_or("");
            let task = str_of(&i["task_id"]);
            let did_not_start = place == "in_work" && task.is_some_and(|t| c.launch_failed(t));
            let anomaly = task.and_then(|t| c.anomaly(t));
            if did_not_start {
                dns += 1;
            }
            if did_not_start
                || place == "waiting_person"
                || (anomaly.is_some() && place != "landed")
            {
                flag = true;
            }
            // Issue 1831: an ending the records tell says it in place of the place and its `why`.
            let ended = str_of(&i["ended"]).filter(|e| ENDINGS.contains(e));
            let words = if let Some(e) = ended {
                c.w.get(&format!("place.closed.{e}"))
            } else if did_not_start {
                c.w.get("fail.did_not_start")
            } else if let (Some(a), "in_work" | "review") = (anomaly, place) {
                c.anomaly_words(str_of(&a["rule"]).unwrap_or(""))
            } else {
                place_words(c, place)
            };
            let rank = if did_not_start {
                Some(0)
            } else if anomaly.is_some() && matches!(place, "in_work" | "review" | "waiting_person")
            {
                Some(1)
            } else {
                match place {
                    "waiting_person" => Some(2),
                    "in_work" => Some(3),
                    "review" => Some(4),
                    _ => None,
                }
            };
            // The age of the state shown (screen.md 2.5, Rows): an anomaly's own time when the
            // row shows the anomaly, else the item's.
            let at = match anomaly {
                Some(a) if rank == Some(1) => &a["since"],
                _ => &i["since"],
            };
            // Issue 1262: the item's row; an anomaly its words show is a failure. The line counts
            // every anomaly of an item not landed as failed, as the failures and the range's
            // flag above do, so it agrees with its project's line.
            let shows_anomaly = anomaly.is_some() && matches!(place, "in_work" | "review");
            if did_not_start || (anomaly.is_some() && place != "landed") {
                troubled += 1;
            } else if place == "waiting_person" {
                waiting += 1;
            }
            let reference = c.reference(&project, &i["issue"]);
            let item_detail = match ended {
                Some(_) => Value::Null,
                None => detail(c, i, project.as_deref().and_then(|p| c.repo_of(p))),
            };
            let number = i["issue"]
                .as_i64()
                .map_or(Value::Null, |nr| json!(format!("#{nr}")));
            let repo = project.as_deref().and_then(|p| c.repo_of(p));
            let own = c.words(repo, &i["issue"], &i["title"]);
            let title = own_title(own, &i["title"]);
            let turn = match (rank, task) {
                (Some(_), Some(t)) => turn_words(c, t),
                _ => Value::Null,
            };
            let mut three = row(
                title_of(&[&title, &reference, &number]),
                joined(&[reference.clone(), turn, item_detail.clone()]),
                if shows_anomaly {
                    Some("failed")
                } else {
                    place_state(place, did_not_start)
                },
                json!(words),
                Value::Null,
            );
            task_bar(c, &mut three, task);
            let mut entry = json!({
                "issue": i["issue"], "ref": reference,
                "title": title, "place": place, "words": words,
                "detail": item_detail, "age_s": c.age_s(at), "task_id": i["task_id"],
                "did_not_start": did_not_start, "pr": i["pr"], "pr_title": i["pr_title"],
                "ended": ended, "row": three,
            });
            add_words(&mut entry, own, &i["title"]);
            items.push((rank, c.ms(at).unwrap_or(0), entry));
        }
        let mut active: Vec<(i64, i64, Value)> = items
            .iter()
            .filter_map(|(rank, since, v)| rank.map(|k| (k, *since, v.clone())))
            .collect();
        active.sort_by_key(|(k, s, _)| (*k, *s));
        let active: Vec<Value> = active.into_iter().map(|(_, _, v)| v).collect();
        let items: Vec<Value> = items.into_iter().map(|(_, _, v)| v).collect();
        let band = if items.len() <= 12 {
            let cells: Vec<Value> = items
                .iter()
                .map(|i| {
                    if i["did_not_start"] == true {
                        json!("did_not_start")
                    } else {
                        i["place"].clone()
                    }
                })
                .collect();
            json!({"cells": cells})
        } else {
            let mut pieces = Vec::new();
            for p in PLACE_ORDER {
                let count = items.iter().filter(|i| i["place"] == p).count();
                if p == "in_work" && dns > 0 {
                    pieces.push(json!({"place": "in_work", "count": count - dns}));
                    pieces.push(json!({"place": "did_not_start", "count": dns}));
                } else {
                    pieces.push(json!({"place": p, "count": count}));
                }
            }
            json!({"pieces": pieces})
        };
        let group = |key: &str, pick: &dyn Fn(&Value) -> bool| -> Value {
            let of: Vec<Value> = items
                .iter()
                .filter(|i| pick(i))
                .map(|i| i["issue"].clone())
                .collect();
            json!({"key": key, "words": c.w.get(key), "count": of.len(), "issues": of})
        };
        let folded = |key: &str| group(key, &|i| in_folded(key, i) == Some(true));
        let mut groups = json!({
            "open": [
                group("place.needs_you", &|i| i["place"] == "waiting_person"),
                group("fail.did_not_start", &|i| i["did_not_start"] == true),
                group("place.in_review", &|i| i["place"] == "review"),
                group("place.working.long", &|i| i["place"] == "in_work" && i["did_not_start"] != true),
            ],
            "folded": [
                folded("place.merged"),
                folded("place.closed"),
                folded("place.not_started"),
                folded("place.skipped"),
            ],
        });
        // Issue 1831: one group per ending that holds an item, after "closed".
        if let Some(list) = groups["folded"].as_array_mut() {
            let endings = ENDINGS
                .iter()
                .map(|e| folded(&format!("place.closed.{e}")))
                .filter(|g| g["count"] != 0);
            list.splice(2..2, endings);
        }
        let status = str_of(&r["status"]).unwrap_or("");
        let status_words = match status {
            "active" => c.w.get("range.in_progress"),
            "proposed" => c.w.get("range.proposed"),
            "paused" => c.w.get("range.paused"),
            "ended" => c.w.get("range.ended"),
            other => other.to_string(),
        };
        // The runs that count toward the budget (Issue 941), not every run of the range.
        let budget_words = match (r["used"]["counted"].as_i64(), r["budget"]["tasks"].as_i64()) {
            (Some(u), Some(b)) => json!(c.w.fill("range.budget", &[n(u), ("m", b.to_string())])),
            _ => Value::Null,
        };
        // Issue 1216: every task of the range, follow-ups included, beside the budget line.
        let total_words = match r["used"]["tasks"].as_i64() {
            Some(t) if t > 0 => json!(c.w.fill("range.total", &[n(t)])),
            _ => Value::Null,
        };
        let id = r["id"].as_i64();
        let line = |ok: bool, verb: &str| -> Value {
            match (ok, id) {
                (true, Some(id)) => json!(format!("makiba range {verb} {id}")),
                _ => Value::Null,
            }
        };
        // Issue 570: behind the typed range id, and only with the read and the mode shown.
        let approve = match (
            status,
            id,
            r["read_id"].as_i64(),
            str_of(&r["approves_under"]),
        ) {
            ("proposed", Some(id), Some(read), Some(m @ ("human" | "acceptance"))) => {
                typed_control(
                    c,
                    "range.approve",
                    json!({"act": "approve", "id": id.to_string(), "read_id": read,
                           "mode": m, "words": null}),
                )
            }
            _ => Value::Null,
        };
        // "Ask to change it" (screen.md 3.4) is on every range that has not ended (Issue 1180). A
        // press sends a fixed line to the secretary ("About approved work #{n}:",
        // `range.change_input`) through `makiba send secretary`; the screen builds it from
        // `ranges[].id`, so the control has no line.
        let change = if status != "ended" {
            control(c, "range.change", Value::Null)
        } else {
            Value::Null
        };
        let proposal = if status == "proposed" {
            let (yes, no): (Vec<&Value>, Vec<&Value>) = arr(&r["candidates"])
                .iter()
                .partition(|k| k["admitted"] == true);
            // Issue 1464: how many would start; not known before the first complete read.
            let repo = project.as_deref().and_then(|p| c.repo_of(p));
            let would_start_words = if r["read_id"].is_null() {
                Value::Null
            } else {
                json!(c.w.fill("range.would_start_count", &[n(yes.len())]))
            };
            json!({
                "would_start_words": would_start_words,
                "would_start": yes.iter().map(|k| {
                    // Admitted for its design only, until the Issues it waits for land.
                    let waits: Vec<String> = arr(&k["design_only_waits"])
                        .iter()
                        .filter_map(|i| i.as_i64().map(|i| i.to_string()))
                        .collect();
                    let waits = if waits.is_empty() {
                        Value::Null
                    } else {
                        json!(c.w.fill("stage.waits_landing", &[n(waits.join(", #"))]))
                    };
                    // Issue 1532: the title on GitHub stands beside the person's own here, where
                    // they approve.
                    let own = c.words(repo, &k["issue"], &k["title"]);
                    let mut parts = match own {
                        Some(_) => vec![k["title"].clone(), waits],
                        None => vec![waits],
                    };
                    // Issue 2932: a lane starts it with its design.
                    if k["design_first"] == true {
                        parts.push(json!(c.w.get("stage.design_first")));
                    }
                    parts.extend(held_questions(k));
                    parts.extend(from_requests(c, k));
                    let detail = joined(&parts);
                    let mut entry = json!({"issue": k["issue"], "title": own_title(own, &k["title"]),
                           "ref": c.reference(&project, &k["issue"]),
                           "design_only_waits": k["design_only_waits"], "detail": detail});
                    add_words(&mut entry, own, &k["title"]);
                    entry
                }).collect::<Vec<_>>(),
                "not_now": no.iter().map(|k| {
                    let own = c.words(repo, &k["issue"], &k["title"]);
                    // A listed Issue that waits for something is approved with the others too.
                    let mut why = vec![k["left_out_why"].clone()];
                    why.extend(from_requests(c, k));
                    let mut entry = json!({"issue": k["issue"], "title": own_title(own, &k["title"]),
                        "ref": c.reference(&project, &k["issue"]), "why": joined(&why)});
                    add_words(&mut entry, own, &k["title"]);
                    entry
                }).collect::<Vec<_>>(),
                "read_id": r["read_id"], "read_at": r["read_at"],
                "read_complete": r["read_complete"], "approves_under": r["approves_under"],
                "replaces": r["replaces"],
            })
        } else {
            Value::Null
        };
        let terms = json!({
            "issues": r["issues"], "takes": r["takes"], "brief_head": r["brief_head"],
            "at_once": r["at_once"], "approval_mode": r["approval_mode"],
            "follow_ups": r["follow_ups"], "design_ahead": r["design_ahead"],
            "approved_by": r["approved_by"], "approved_at": r["approved_at"],
            "ended_reason": r["ended_reason"], "budget": r["budget"], "used": r["used"],
        });
        // Issue 1192: the tasks of this range not closed (`runs[]` holds only those).
        let open_runs = arr(&c.st["runs"])
            .iter()
            .filter(|run| !r["id"].is_null() && run["range_id"] == r["id"])
            .count();
        flagged.push(flag);
        // Issue 1262: the range's row (its Issues' places as the bar) and its left-column line;
        // a stop of the whole range waits for the person with no item.
        let heading = c.w.fill("range.title", &[n(id.unwrap_or(0))]);
        let bar: Vec<Value> = items
            .iter()
            .map(|i| {
                json!(place_state(
                    str_of(&i["place"]).unwrap_or(""),
                    i["did_not_start"] == true
                ))
            })
            .collect();
        let three = row(
            json!(heading),
            joined(&[json!(project), budget_words.clone(), total_words.clone()]),
            range_state(status),
            json!(status_words),
            json!(bar),
        );
        let waiting = waiting
            + arr(&c.st["pending"])
                .iter()
                .filter(|p| {
                    p["status"] == "escalated" && p["task_id"].is_null() && p["range_id"] == r["id"]
                })
                .count();
        let left = if troubled > 0 {
            column_line(
                &heading,
                troubled,
                Some("failed"),
                json!(c.w.fill("tab.mark_failed", &[n(troubled)])),
            )
        } else if waiting > 0 {
            column_line(
                &heading,
                waiting,
                Some("needs_you"),
                json!(c.w.fill("tab.mark_needs_you", &[n(waiting)])),
            )
        } else {
            column_line(
                &heading,
                open_runs,
                range_state(status),
                json!(status_words),
            )
        };
        out.push(json!({
            "row": three, "line": left,
            "id": r["id"], "project": project, "status": status,
            "selected": false,
            "heading": c.w.fill("range.title", &[n(id.unwrap_or(0))]),
            "status_words": status_words, "budget_words": budget_words,
            "total_words": total_words,
            "places": r["places"], "place_order": PLACE_ORDER, "did_not_start": dns,
            "band": band, "items": items, "groups": groups, "active": active,
            "terms": terms, "proposal": proposal,
            // Issue 1970: what a proposed range will change and what a stopped one changed, as
            // the status read has them.
            "statement": r["statement"], "report": r["report"],
            "lines": {
                "hold": line(status == "active", "pause"),
                "resume": line(status == "paused", "resume"),
                "end": line(status == "active" || status == "paused", "end"),
            },
            "approve": approve,
            "change": change,
            "open_runs": open_runs,
            "open_runs_words": if open_runs > 0 {
                json!(c.w.fill("range.open_tasks", &[n(open_runs)]))
            } else {
                Value::Null
            },
        }));
    }
    let sel = (0..out.len())
        .find(|&i| out[i]["status"] == "active" && flagged[i])
        .or_else(|| {
            (0..out.len())
                .filter(|&i| out[i]["status"] == "active")
                .max_by_key(|&i| {
                    c.range(&out[i]["id"])
                        .and_then(|r| c.ms(&r["approved_at"]))
                        .unwrap_or(0)
                })
        })
        .or(if out.is_empty() { None } else { Some(0) });
    let mut others: Vec<usize> = (0..out.len()).filter(|&i| Some(i) != sel).collect();
    others.sort_by_key(|&i| !flagged[i]);
    let more = others.len().saturating_sub(3);
    let others: Vec<Value> = others
        .iter()
        .take(3)
        .map(|&i| out[i]["id"].clone())
        .collect();
    if let Some(i) = sel {
        out[i]["selected"] = json!(true);
    }
    (json!(out), json!(others), json!(more))
}

fn notready_words(c: &Ctx, kind: &str) -> String {
    let key = match kind {
        "blocked" => "notready.waits",
        "put_aside" => "notready.set_aside",
        "no_goal_ledger" => "notready.no_goals",
        "goal_ledger_error" => "notready.goals_error",
        "no_repository" => "notready.no_repo",
        "dependency_unreadable" => "notready.unreadable",
        "goal_clause_unreadable" => "notready.goal_unreadable",
        "built_by_merged_pr" => "notready.built",
        other => return other.to_string(),
    };
    c.w.get(key)
}

/// Left-out entries merged: equal in repository (case aside), number, kind and reason when they
/// have a repository; an entry with no repository is never merged (screen.md, "After Issue 415").
/// What merges two left-out entries: repository (lower case), number, kind and reason.
type MergeKey = Option<(String, Value, Value, Value)>;

fn merged_left_out(c: &Ctx, entries: &[&Value]) -> Vec<Value> {
    let mut rows: Vec<(MergeKey, Vec<String>, &Value)> = Vec::new();
    for e in entries {
        let key = str_of(&e["repo"]).map(|r| {
            (
                r.to_ascii_lowercase(),
                e["issue"].clone(),
                e["kind"].clone(),
                e["reason"].clone(),
            )
        });
        let project = str_of(&e["project"]).map(String::from);
        match rows.iter_mut().find(|(k, _, _)| key.is_some() && *k == key) {
            Some((_, ps, _)) => ps.extend(project),
            None => rows.push((key, project.into_iter().collect(), e)),
        }
    }
    rows.into_iter()
        .map(|(_, mut ps, e)| {
            if let Some(r) = str_of(&e["repo"]) {
                ps.extend(c.projects_of_repo(r));
            }
            ps.sort();
            ps.dedup();
            let kind = str_of(&e["kind"]).unwrap_or("");
            let reference = match (ps.first(), e["issue"].as_i64(), str_of(&e["repo"])) {
                (Some(p), Some(i), _) => json!(format!("{p}#{i}")),
                (None, Some(i), Some(r)) => json!(format!("{r}#{i}")),
                _ => Value::Null,
            };
            let own = c.words(str_of(&e["repo"]), &e["issue"], &e["title"]);
            let mut entry = json!({
                "ref": reference, "repo": e["repo"], "issue": e["issue"],
                "title": own_title(own, &e["title"]),
                "kind": kind, "words": notready_words(c, kind), "reason": e["reason"],
                "projects": ps,
                // Issue 2386: as the scan recorded them, null where it did not read them.
                "blocked_by": blockers_of(e),
            });
            add_words(&mut entry, own, &e["title"]);
            entry
        })
        .collect()
}

/// The blockers of a scan entry (Issue 2386), each `{repo, issue, open, alone}` as the scan
/// recorded them (`alone`: the one open blocker nothing else the scan reads holds the Issue
/// beside, `triage::blocked_by`);
/// null when the scan did not read them, also for a scan recorded before Issue 2386.
fn blockers_of(e: &Value) -> Value {
    let Some(list) = e["blocked_by"].as_array() else {
        return Value::Null;
    };
    list.iter()
        .map(|b| {
            json!({"repo": b["repo"], "issue": b["issue"],
                        "open": b["open"] == true, "alone": b["alone"] == true})
        })
        .collect()
}

/// The reason beside a ready Issue, said from the facts the scan recorded (Issue 1540). `None`
/// when a fact is absent or cannot be said: the row then shows the recorded sentence whole.
/// `parallel` is recorded and not said: it is the same for every ready Issue.
fn why_words(c: &Ctx, facts: &Value, size_words: &Value) -> Option<Value> {
    let priority = match str_of(&facts["priority"])? {
        "high" => "ready.why.priority_high",
        "medium" => "ready.why.priority_medium",
        "low" => "ready.why.priority_low",
        _ => return None,
    };
    let mut parts = vec![json!(c.w.get(priority))];
    if facts["recent_merge"].as_bool()? {
        parts.push(json!(c.w.get("ready.why.recent_merge")));
    }
    str_of(size_words)?;
    parts.push(size_words.clone());
    for line in facts["lines_not_read"].as_array()? {
        let x = str_of(line)?.to_string();
        parts.push(json!(c.w.fill("ready.why.line_not_read", &[("x", x)])));
    }
    Some(joined(&parts))
}

fn ready(c: &Ctx) -> Value {
    let nw = &c.st["next_work"];
    let count = nw["candidate_count"].as_i64().unwrap_or(0);
    let not_listed = nw["candidates_not_recorded"].as_i64().unwrap_or(0);
    let lo_not_listed = nw["left_out_not_recorded"].as_i64().unwrap_or(0);
    let listed_words = |k: i64| -> Value {
        if k > 0 {
            json!(c.w.fill("list.not_recorded", &[n(k)]))
        } else {
            Value::Null
        }
    };
    // Held: an Issue an item of a range not ended names, matched by repository and number.
    let mut held = Vec::new();
    let mut rows = Vec::new();
    for k in arr(&nw["candidates"]) {
        let (Some(repo), Some(issue)) = (str_of(&k["repo"]), k["issue"].as_i64()) else {
            continue;
        };
        let own = c.words(Some(repo), &k["issue"], &k["title"]);
        let title = own_title(own, &k["title"]);
        let holder = arr(&c.st["ranges"]).iter().find(|r| {
            r["status"] != "ended"
                && str_of(&r["project"])
                    .and_then(|p| c.repo_of(p))
                    .is_some_and(|rr| eq_repo(rr, repo))
                && arr(&r["items"]).iter().any(|i| i["issue"] == issue)
        });
        if let Some(r) = holder {
            let p = str_of(&r["project"]).unwrap_or("");
            let mut entry = json!({"ref": format!("{p}#{issue}"), "range_id": r["id"],
                                   "project": p, "issue": issue, "title": title,
                                   "blocked_by": blockers_of(k)});
            add_words(&mut entry, own, &k["title"]);
            held.push(entry);
            continue;
        }
        let ps = c.projects_of_repo(repo);
        let reference = match ps.first() {
            Some(p) => format!("{p}#{issue}"),
            None => format!("{repo}#{issue}"),
        };
        let also = if ps.len() > 1 {
            json!(c.w.fill("shared.also", &[("x", ps[1..].join(", "))]))
        } else {
            Value::Null
        };
        let lines: Vec<Value> = if ps.len() > 1 {
            ps.iter()
                .map(|p| {
                    json!({"project": p, "words": c.w.fill("shared.ask_for", &[("x", p.clone())]),
                                "line": ask_to_start(repo, issue, Some(p))})
                })
                .collect()
        } else {
            let p = ps.first();
            let line = match p {
                Some(s) if !slug_ok(s) => Value::Null,
                _ => ask_to_start(repo, issue, None),
            };
            vec![json!({"project": p, "words": c.w.get("ready.ask"), "line": line})]
        };
        let size_key = if k["size_estimated"] == true {
            "ready.size_estimated"
        } else {
            "ready.size"
        };
        let size_words = str_of(&k["size"]).map_or(Value::Null, |s| {
            json!(c.w.fill(size_key, &[("x", s.to_string())]))
        });
        let why = why_words(c, &k["why_facts"], &size_words).unwrap_or_else(|| k["why"].clone());
        // Issue 1262: the row: an Issue not yet started.
        let reference = json!(reference);
        let three = row(
            title_of(&[&title, &reference]),
            joined(&[reference.clone(), size_words.clone()]),
            Some("not_started"),
            json!(c.w.get("place.not_started")),
            Value::Null,
        );
        let mut entry = json!({
            "row": three,
            "ref": reference, "repo": repo, "issue": issue, "title": title,
            "projects": ps, "also_words": also, "suggested": k["recommended"] == true,
            "no_goal": k["clause_id"].is_null(), "clause_id": k["clause_id"],
            "size_words": size_words, "why": why, "lines": lines,
        });
        add_words(&mut entry, own, &k["title"]);
        rows.push(entry);
    }
    // Issue 2397: the Issues no lane or range takes while their `Needs the person` line stands,
    // counted apart from the not ready ones, with what each needs. It is read from the newest
    // scan's record, so it stays across a renewal of the secretary.
    // One Issue of a repository shared by several projects is one Issue: its projects are listed.
    let mut person_issues: Vec<(String, &Value, Vec<String>)> = Vec::new();
    for e in arr(&nw["left_out"])
        .iter()
        .filter(|e| e["kind"] == "needs_person" && e["issue"].is_i64())
    {
        let key = format!(
            "{}#{}",
            str_of(&e["repo"]).unwrap_or("").to_ascii_lowercase(),
            e["issue"]
        );
        let project = str_of(&e["project"]).map(String::from);
        match person_issues.iter_mut().find(|(k, _, _)| *k == key) {
            Some((_, _, ps)) => ps.extend(project),
            None => person_issues.push((key, e, project.into_iter().collect())),
        }
    }
    let needs_person: Vec<Value> = person_issues
        .into_iter()
        .map(|(_, e, mut ps)| {
            ps.sort();
            ps.dedup();
            let own = c.words(str_of(&e["repo"]), &e["issue"], &e["title"]);
            let reference = match (ps.first(), str_of(&e["repo"])) {
                (Some(p), _) => format!("{p}#{}", e["issue"]),
                (None, Some(r)) => format!("{r}#{}", e["issue"]),
                _ => String::new(),
            };
            let mut entry = json!({
                "ref": reference, "project": ps.first(), "projects": ps, "repo": e["repo"],
                "issue": e["issue"], "title": own_title(own, &e["title"]), "what": e["what"],
            });
            entry["words"] = json!(c.w.fill(
                "ready.needs_person.line",
                &[
                    ("ref", reference.clone()),
                    ("what", str_of(&e["what"]).unwrap_or("").to_string()),
                ],
            ));
            add_words(&mut entry, own, &e["title"]);
            entry
        })
        .collect();
    let with_issue: Vec<&Value> = arr(&nw["left_out"])
        .iter()
        .filter(|e| !e["issue"].is_null() && e["kind"] != "needs_person")
        .collect();
    let without: Vec<&Value> = arr(&nw["left_out"])
        .iter()
        .filter(|e| e["issue"].is_null())
        .collect();
    let state = if nw.is_null() {
        "no_check"
    } else if nw["status"] == "error" {
        "check_failed"
    } else if nw["candidates"].is_null() && count > 0 {
        "not_recorded"
    } else if count == 0 {
        "none"
    } else if rows.is_empty() && !held.is_empty() && not_listed == 0 {
        "all_held"
    } else {
        "listed"
    };
    let words = match state {
        "no_check" => c.w.get("ready.no_check"),
        "check_failed" => c.w.get("ready.check_failed"),
        "not_recorded" => c.w.fill("ready.not_recorded", &[n(count)]),
        "none" => c.w.get("ready.none"),
        "all_held" => c.w.get("ready.all_held"),
        _ => c.w.fill("ready.not_approved", &[n(rows.len())]),
    };
    let truncated: Vec<&str> = str_of(&nw["input_truncated"])
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    json!({
        "state": state, "words": words, "rows": rows, "held": held,
        "not_listed": not_listed, "not_listed_words": listed_words(not_listed),
        "needs_person_count": needs_person.len(), "needs_person": needs_person,
        "heading_words": c.w.fill("ready.needs_person.heading", &[n(needs_person.len())]),
        "not_ready": merged_left_out(c, &with_issue),
        "left_out_not_listed": lo_not_listed, "left_out_not_listed_words": listed_words(lo_not_listed),
        "unranked": merged_left_out(c, &without),
        "truncated": truncated,
        "scanned_at": nw["scanned_at"],
    })
}

fn one_off(c: &Ctx) -> Value {
    let mut rows: Vec<(i64, i64, Value)> = arr(&c.st["runs"])
        .iter()
        .filter(|r| r["range_id"].is_null())
        .filter_map(|r| {
            let task = str_of(&r["task_id"])?;
            let term = arr(&c.st["terminals"])
                .iter()
                .find(|t| t["name"] == format!("w-{task}"));
            let anomaly = c.anomaly(task);
            let pending = c.escalated(task);
            let term_state = term.and_then(|t| str_of(&t["state"]));
            let (rank, words, at) = if r["status"] == "failed" && r["stage"] == "failed" {
                (
                    0,
                    c.w.get("fail.did_not_start"),
                    r["notice"]["written_at"].clone(),
                )
            } else if let Some(a) = anomaly {
                (
                    1,
                    c.anomaly_words(str_of(&a["rule"]).unwrap_or("")),
                    a["since"].clone(),
                )
            } else if let Some(p) = pending {
                (2, c.w.get("place.needs_you"), p["created_at"].clone())
            } else if let Some(pr) = r["waiting"]["pr"].as_i64() {
                // Issue 1845: it waits for another task's pull request, not for the person.
                (3, c.w.fill("stage.waits_landing", &[n(pr)]), Value::Null)
            } else if !r["waiting"].is_null() {
                (2, c.w.get("place.needs_you"), Value::Null)
            } else if r["status"] == "suspended" {
                // Issue 1973: woken by the person's answer, it waits only for its relaunch.
                let key = if r["unparked"]["resuming"] == true {
                    "term.resuming"
                } else {
                    "term.suspended"
                };
                (3, c.w.get(key), Value::Null)
            } else if let Some(s @ ("blocked" | "idle")) = term_state {
                (
                    3,
                    c.w.get(&format!("term.{s}")),
                    term.map_or(Value::Null, |t| t["since"].clone()),
                )
            } else {
                let words = term_state.map_or_else(
                    || c.w.get("place.working.short"),
                    |s| c.w.get(&format!("term.{s}")),
                );
                (4, words, term.map_or(Value::Null, |t| t["since"].clone()))
            };
            // Issue 1192: the row's state by name, its kind in words, and "Show its history".
            let state = match rank {
                0 => "launch_failed",
                1 => "anomaly",
                2 => "needs_you",
                _ => "other",
            };
            let kind_words = match str_of(&r["kind"]) {
                Some(k @ ("code" | "document")) => json!(c.w.get(&format!("task.kind.{k}"))),
                _ => Value::Null,
            };
            // Issue 1262: the row; a task held until makiba starts again is paused.
            let reference = c.reference(&str_of(&r["project"]).map(String::from), &r["issue"]);
            let row_state = match rank {
                0 | 1 => "failed",
                2 => "needs_you",
                _ if r["status"] == "suspended" => "paused",
                _ => "in_progress",
            };
            let task_v = json!(task);
            let own = c.words_of_task(task);
            let title = own_title(own, &r["title"]);
            let mut three = row(
                title_of(&[&title, &task_v]),
                joined(&[
                    title_of(&[&reference, &task_v]),
                    turn_words(c, task),
                    kind_words.clone(),
                ]),
                Some(row_state),
                json!(words),
                Value::Null,
            );
            task_bar(c, &mut three, Some(task));
            let mut row = json!({
                "task_id": task, "project": r["project"], "title": title,
                "ref": reference,
                "words": words, "age_s": c.age_s(&at), "status": r["status"],
                "state": state, "kind": r["kind"], "kind_words": kind_words,
                "history": control(c, "act.history", Value::Null), "row": three,
            });
            add_words(&mut row, own, &r["title"]);
            // Within a rank, by the age shown: the time of the state's own record.
            let order = c.ms(&at).or_else(|| c.ms(&r["since"])).unwrap_or(0);
            Some((rank, order, row))
        })
        .collect();
    rows.sort_by_key(|(k, s, _)| (*k, *s));
    json!(rows.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>())
}

/// The words of one entry of `pull_requests[].waiting.for` (Issue 1587), in the language of `w`.
pub(crate) fn waiting_words(w: &Words, item: &Value) -> Option<String> {
    let state = item["state"].as_str().unwrap_or_default();
    let key = match item["what"].as_str()? {
        what @ ("pr" | "issue") => {
            let number = item["number"].as_i64()?;
            return Some(w.fill(&format!("pr.order.{what}"), &[n(number)]));
        }
        "hold" => "range.paused".to_string(),
        "review" => format!("merge.review.{}", state.replace('-', "_")),
        "merge_state" => format!("pr.merge.{state}"),
        "web" => "hand.title".to_string(),
        _ => return None,
    };
    Some(w.get(&key).to_string())
}

/// The most characters of a hold's reason a row shows (Issue 2135).
const HOLD_REASON_CHARS: usize = 120;

/// Issue 1985: the words of `pull_requests[].hold`, what ends the hold, in the language of `w`;
/// none for null or a kind this screen does not know. Issue 2135: a hold that only a lift ends
/// also says its reason, as written, in one line and cut.
fn hold_words(w: &Words, hold: &Value) -> Option<String> {
    let ends = &hold["ends"];
    match ends["kind"].as_str()? {
        "lift" => {
            let line = str_of(&hold["reason"])
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if line.is_empty() {
                return Some(w.get("pr.hold.lift").to_string());
            }
            let cut = match line.char_indices().nth(HOLD_REASON_CHARS) {
                Some((end, _)) => format!("{}\u{2026}", &line[..end]),
                None => line,
            };
            Some(w.fill("pr.hold.lift_reason", &[("x", cut)]))
        }
        kind @ ("pr" | "issue" | "answer" | "answered_no") => {
            let number = ends["number"].as_i64()?;
            Some(w.fill(&format!("pr.hold.{kind}"), &[n(number)]))
        }
        _ => None,
    }
}

fn pull_requests(c: &Ctx) -> Value {
    let mut rows: Vec<(i64, usize, Value)> = arr(&c.st["pull_requests"])
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let repo = str_of(&p["repo"]).unwrap_or("");
            let task = str_of(&p["task_id"]);
            let projects: Vec<String> = match task.and_then(|t| c.project_of_task(t)) {
                Some(pr) => vec![pr],
                None => c.projects_of_repo(repo),
            };
            let reference = match (projects.first(), p["pr"].as_i64()) {
                (Some(pr), Some(nr)) => json!(format!("{pr}#{nr}")),
                (None, Some(nr)) => json!(format!("{repo}#{nr}")),
                _ => Value::Null,
            };
            let ci = str_of(&p["ci"]);
            let (rank, key) = match (str_of(&p["state"]), ci) {
                (Some("merged"), _) => (
                    4,
                    if p["merged_via"] == "gate" {
                        "pr.merged_gate"
                    } else if p["merged_via"] == "hand" {
                        "pr.merged_hand"
                    } else {
                        "place.merged"
                    },
                ),
                (Some("closed"), _) => (3, "pr.closed_outside"),
                (_, Some("failed")) => (0, "stage.checks_failed"),
                (_, Some("running")) => (1, "stage.checks_running"),
                (_, Some("passed")) => (2, "pr.checks_passed"),
                _ => (2, "pr.open"),
            };
            // Issue 1192: the merge state's words (a class makibad does not name, `other:<status>`,
            // is shown as GitHub wrote it), each merge order's words, and "also under".
            let merge_state_words = match str_of(&p["merge_state"]) {
                Some(k @ ("ready" | "behind" | "conflict" | "blocked" | "unknown" | "draft")) => {
                    json!(c.w.get(&format!("pr.merge.{k}")))
                }
                Some(s) => json!(s.strip_prefix("other:").unwrap_or(s)),
                None => Value::Null,
            };
            let merge_order: Vec<Value> = arr(&p["merge_order"])
                .iter()
                .map(|o| {
                    let mut o = o.clone();
                    let key = if o["after"] == "issue" {
                        "pr.order.issue"
                    } else {
                        "pr.order.pr"
                    };
                    o["words"] = match o["number"].as_i64() {
                        Some(nr) => json!(c.w.fill(key, &[n(nr)])),
                        None => Value::Null,
                    };
                    o["landed_words"] = if o["landed"] == true {
                        json!(c.w.get("place.merged"))
                    } else {
                        Value::Null
                    };
                    o
                })
                .collect();
            let merge_order = if p["merge_order"].is_array() {
                json!(merge_order)
            } else {
                p["merge_order"].clone()
            };
            let also = if projects.len() > 1 {
                json!(c.w.fill("shared.also", &[("x", projects[1..].join(", "))]))
            } else {
                Value::Null
            };
            // Issue 1532: a pull request shows the person's words for the Issue of its task.
            let own = task.and_then(|t| c.words_of_task(t));
            let title = own_title(own, &p["title"]);
            // Issue 1262: the row; an open one's bar is one cell, its checks.
            let pr_state = match (str_of(&p["state"]), ci) {
                (Some("merged"), _) => "merged",
                (Some("closed"), _) => "ended",
                (_, Some("failed")) => "checks_failed",
                (_, Some("running")) => "in_progress",
                (_, Some("passed")) => "checks_passed",
                _ => "in_review",
            };
            // Issue 1407: from a status that carries `pull_request_history`, the bar is its
            // changes; a status without it (written before) keeps the one cell of checks.
            let (bar, left_out) = if c.st.get("pull_request_history").is_some() {
                pr_bar(c, repo, &p["pr"], pr_state)
            } else if rank < 3 {
                let cell = match ci {
                    Some("failed") => Some("checks_failed"),
                    Some("running") => Some("in_progress"),
                    Some("passed") => Some("checks_passed"),
                    _ => None,
                };
                (json!([cell]), 0)
            } else {
                (Value::Null, 0)
            };
            // Issue 1587: one that nothing moves says so, and what it waits for, in this screen's
            // own language. Its merge state is in the detail already.
            let mut detail = vec![reference.clone(), merge_state_words.clone()];
            // Issue 1985: the hold that stands, with what ends it; then a stalled head's "on hold"
            // is not said again.
            let hold_words = hold_words(c.w, &p["hold"]);
            let held = hold_words.is_some();
            detail.extend(hold_words.map(Value::from));
            let key = if p["waiting"].is_object() {
                detail.extend(
                    arr(&p["waiting"]["for"])
                        .iter()
                        .filter(|f| f["what"] != "merge_state")
                        .filter(|f| !(held && f["what"] == "hold"))
                        .filter_map(|f| waiting_words(c.w, f).map(Value::from)),
                );
                "pr.waiting"
            } else {
                key
            };
            let mut three = row(
                title_of(&[&title, &reference]),
                joined(&detail),
                Some(pr_state),
                json!(c.w.get(key)),
                bar,
            );
            three["bar_more_words"] = if left_out > 0 {
                json!(c.w.fill("list.more", &[n(left_out)]))
            } else {
                Value::Null
            };
            let mut row = json!({
                "row": three,
                "ref": reference, "repo": repo, "pr": p["pr"], "title": title,
                "task_id": p["task_id"], "projects": projects, "words": c.w.get(key),
                "ci": p["ci"], "state": p["state"], "merged_by": p["merged_by"],
                "merge_state": p["merge_state"], "merge_state_words": merge_state_words,
                "merge_order": merge_order, "also_words": also,
            });
            add_words(&mut row, own, &p["title"]);
            (rank, idx, row)
        })
        .collect();
    rows.sort_by_key(|(k, i, _)| (*k, *i));
    json!(rows.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>())
}

/// Issue 1407: the most cells a pull request's bar shows, the newest kept.
const PR_BAR_CELLS: usize = 16;

/// Issue 1407: a pull request's bar from its `pull_request_history` changes, oldest first: one
/// state key per change (a change to the key it already shows is none), its last cell `state`
/// (the row's own, appended when the newest change is not it), at most `PR_BAR_CELLS` of them;
/// with the count of the older cells left out. Null when no change is recorded.
fn pr_bar(c: &Ctx, repo: &str, pr: &Value, state: &str) -> (Value, usize) {
    let changes = arr(&c.st["pull_request_history"])
        .iter()
        .find(|h| str_of(&h["repo"]).is_some_and(|r| eq_repo(r, repo)) && h["pr"] == *pr)
        .map_or(&[][..], |h| arr(&h["changes"]));
    let mut cells: Vec<&str> = Vec::new();
    for change in changes {
        let key = match str_of(change) {
            Some("running") => "in_progress",
            Some("passed") => "checks_passed",
            Some("failed") => "checks_failed",
            Some("merged") => "merged",
            Some("closed") => "ended",
            Some("open") => "in_review",
            _ => continue,
        };
        if cells.last() != Some(&key) {
            cells.push(key);
        }
    }
    if cells.is_empty() {
        return (Value::Null, 0);
    }
    if cells.last() != Some(&state) {
        cells.push(state);
    }
    let left_out = cells.len().saturating_sub(PR_BAR_CELLS);
    (json!(cells[left_out..]), left_out)
}

/// A view's mark: `failed` in the words of `failed_key`, else the rows waiting for the person.
fn mark(c: &Ctx, failed: usize, failed_key: &str, waiting: usize) -> (Value, Value) {
    if failed > 0 {
        (json!("failed"), json!(c.w.fill(failed_key, &[n(failed)])))
    } else if waiting > 0 {
        (
            json!("needs_you"),
            json!(c.w.fill("tab.mark_needs_you", &[n(waiting)])),
        )
    } else {
        (Value::Null, Value::Null)
    }
}

fn views(c: &Ctx, failures: &[Value], ready: &Value, one_off: &Value, prs: &Value) -> Value {
    let view = |count: usize, failed: usize, waiting: usize| {
        let (m, w) = mark(c, failed, "tab.mark_failed", waiting);
        json!({"count": count, "mark": m, "mark_words": w})
    };
    let f = failures.len();
    let needs = c.w.get("place.needs_you");
    let did = c.w.get("fail.did_not_start");
    let oo = arr(one_off);
    let oo_failed = oo
        .iter()
        .filter(|r| {
            let t = str_of(&r["task_id"]).unwrap_or("");
            r["words"] == did.as_str() || c.anomaly(t).is_some()
        })
        .count();
    let oo_wait = oo.iter().filter(|r| r["words"] == needs.as_str()).count();
    let p = arr(prs);
    // Issue 1206: counted from the status rows (one screen row each), which say whether the head
    // is its branch's test commit; CI failing there is the expected step before the fix.
    // Issue 2369: nor one the person is already asked about as a pending entry (a merge to
    // approve is counted under "needs you"), nor one under a hold: they need nothing more.
    let asked: HashSet<(String, i64)> = arr(&c.st["pending"])
        .iter()
        .filter(|p| p["status"] == "escalated" || is_merge(p))
        .filter_map(|p| landing(p).map(|(pr, _)| pr))
        .collect();
    let p_failed_names: Vec<String> = arr(&c.st["pull_requests"])
        .iter()
        .filter(|r| r["ci"] == "failed" && r["state"] == "open" && r["at_test_commit"] != true)
        .filter(|r| r["hold"].is_null())
        .filter(|r| {
            let at = (
                str_of(&r["repo"]).unwrap_or("").to_ascii_lowercase(),
                r["pr"].as_i64().unwrap_or(0),
            );
            !asked.contains(&at)
        })
        .map(|r| format!("{}#{}", str_of(&r["repo"]).unwrap_or(""), r["pr"]))
        .collect();
    let p_failed = p_failed_names.len();
    // Issue 1192: each view's name.
    let named = |mut v: Value, key: &str| {
        v["words"] = json!(c.w.get(key));
        v
    };
    let counted = |count: usize, key: &str| {
        if count > 0 {
            json!(c.w.fill(key, &[n(count)]))
        } else {
            Value::Null
        }
    };
    let mut out = BTreeMap::new();
    out.insert("failures", named(view(f, f, 0), "tab.failures"));
    // The Issues view: the ready count, with the Issues not ready and the projects not
    // checked counted apart (screen.md 3.1, "14 · not ready 5 · 1 project unchecked").
    let mut issues = named(view(arr(&ready["rows"]).len(), 0, 0), "tab.issues");
    let not_ready = arr(&ready["not_ready"]).len();
    let unchecked = arr(&ready["unranked"]).len();
    issues["not_ready"] = json!(not_ready);
    issues["unchecked"] = json!(unchecked);
    issues["not_ready_words"] = counted(not_ready, "issues.not_ready");
    issues["unchecked_words"] = counted(unchecked, "issues.unchecked");
    out.insert("issues", issues);
    out.insert(
        "one_off",
        named(view(oo.len(), oo_failed, oo_wait), "tab.one_off"),
    );
    // Issue 1206: the pull requests' mark in words of its own, apart from the top line's Failed.
    let (m, w) = mark(c, p_failed, "tab.mark_checks_failed", 0);
    out.insert(
        "pull_requests",
        named(
            json!({"count": p.len(), "mark": m, "mark_words": w, "mark_names": p_failed_names}),
            "tab.prs",
        ),
    );
    json!(out)
}

/// The history of one task: `events` is every event of the task, as `makiba events --json
/// --after <id> --task <task>` prints them, gathered by the caller from `--after 0` page by page;
/// returned oldest first, each named in the person's words by its kind and payload, a kind with
/// no words by its own name.
pub fn history(events: &[Value], words: &Words) -> Value {
    let mut evs: Vec<&Value> = events.iter().collect();
    evs.sort_by_key(|e| e["id"].as_i64().unwrap_or(0));
    let rows: Vec<Value> = evs
        .iter()
        .map(|e| {
            let kind = str_of(&e["kind"]).unwrap_or("");
            let p = &e["payload"];
            let key = match kind {
                "belt_dispatched" => Some("hist.started.makiba"),
                // makibad writes one beside its belt_dispatched: started by makiba, not twice
                // by two hands.
                "delegate_sent" if e["actor"] == "makibad" => Some("hist.started.makiba"),
                "delegate_sent" => Some("hist.started.secretary"),
                "worker_spawn_verified" => Some("hist.began"),
                "worker_reported" => match str_of(&p["state"]) {
                    Some("start") => Some("hist.plan"),
                    Some("done") => Some("hist.done"),
                    Some("blocked") => Some("hist.blocked"),
                    _ => None,
                },
                "belt_stopped" => Some("hist.asked"),
                "pr_opened" => Some("hist.pr.opened"),
                "fix_pushed" => Some("hist.pr.updated"),
                "ci_completed" => match str_of(&p["status"]) {
                    Some("passed") => Some("hist.checks.passed"),
                    Some("failed") => Some("hist.checks.failed"),
                    _ => None,
                },
                "pr_merged" => Some("hist.merged"),
                "run_closed" => match str_of(&p["status"]) {
                    Some("completed") => Some("hist.closed.completed"),
                    Some("abandoned") => Some("hist.closed.abandoned"),
                    _ => None,
                },
                _ => None,
            };
            let text = key.map_or_else(|| kind.to_string(), |k| words.get(k));
            let detail = if kind == "worker_reported" && p["state"] == "done" {
                let r = &p["review"];
                let found: i64 = ["blocker", "major", "minor"]
                    .iter()
                    .filter_map(|k| r["findings"][k].as_i64())
                    .sum();
                if r["state"] == "passed" {
                    json!(words.get("hist.review.passed"))
                } else if found > 0 {
                    json!(words.fill("hist.review.found", &[n(found)]))
                } else {
                    Value::Null
                }
            } else {
                Value::Null
            };
            json!({"id": e["id"], "occurred_at": e["occurred_at"], "kind": kind,
                   "words": text, "detail": detail})
        })
        .collect();
    json!(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_514_400_000; // 2026-11-24T10:00:00Z

    fn base() -> Value {
        json!({"makibad": {"running": true, "heartbeat_at": "2026-11-24T09:59:57.000Z"},
               "projects": [{"slug": "loom", "repo": "example-org/loom"}],
               "runs": [], "terminals": [], "anomalies": [], "pending": [],
               "pull_requests": [], "ranges": [], "next_work": null})
    }

    fn range(id: i64, items: Value) -> Value {
        json!({"id": id, "project": "loom", "status": "active", "items": items,
               "approved_at": "2026-11-20T08:00:00.000Z", "places": {}})
    }

    #[test]
    fn several_landings_are_each_named() {
        let mut s = base();
        s["ranges"] = json!([range(
            1,
            json!([
            {"issue": 5, "place": "review", "stage": "waits_landing #12 #34", "why": null,
             "task_id": "t5", "since": "2026-11-24T09:00:00.000Z"},
            {"issue": 6, "place": "not_in", "stage": null, "why": "waits_for #7 #8",
             "task_id": null, "since": null}])
        )]);
        let m = model(&s, NOW, &Words::new("en"));
        let w = Words::new("en");
        assert_eq!(
            m["ranges"][0]["items"][0]["detail"],
            w.fill("stage.waits_landing", &[n("12, #34")])
        );
        assert_eq!(
            m["ranges"][0]["items"][1]["detail"],
            w.fill("stage.waits_for", &[n("7, #8")])
        );
    }

    #[test]
    fn a_stop_of_a_whole_range_selects_it() {
        let mut s = base();
        s["ranges"] = json!([range(1, json!([])), range(2, json!([]))]);
        s["ranges"][0]["approved_at"] = json!("2026-11-23T08:00:00.000Z");
        s["pending"] = json!([{"id": 9, "task_id": null, "status": "escalated", "range_id": 2,
                               "kind": "question", "question": "Budget spent; go on?",
                               "created_at": "2026-11-24T09:00:00.000Z", "context": {}}]);
        let m = model(&s, NOW, &Words::new("en"));
        assert_eq!(m["ranges"][1]["selected"], true);
        assert_eq!(m["ranges"][0]["selected"], false);
        assert_eq!(m["top"]["needs_you_in"], json!(["loom"]));
    }

    #[test]
    fn an_item_keeps_its_pull_request() {
        let mut s = base();
        s["ranges"] = json!([range(
            1,
            json!([
            {"issue": 5, "place": "landed", "task_id": "t5", "pr": 41, "pr_title": "Fix it",
             "since": "2026-11-23T09:00:00.000Z"}])
        )]);
        let m = model(&s, NOW, &Words::new("en"));
        assert_eq!(m["ranges"][0]["items"][0]["pr"], 41);
        assert_eq!(m["ranges"][0]["items"][0]["pr_title"], "Fix it");
    }

    #[test]
    fn one_off_tasks_of_one_rank_go_by_the_age_shown() {
        let mut s = base();
        let run = |t: &str, since: &str| {
            json!({"task_id": t, "project": "loom", "status": "in_use", "stage": "verified",
                   "range_id": null, "since": since, "waiting": null})
        };
        // a was dispatched first, but its error is newer than b's.
        s["runs"] = json!([
            run("a", "2026-11-24T06:00:00.000Z"),
            run("b", "2026-11-24T07:00:00.000Z")
        ]);
        s["anomalies"] = json!([
            {"task_id": "a", "rule": "error", "since": "2026-11-24T09:50:00.000Z"},
            {"task_id": "b", "rule": "error", "since": "2026-11-24T09:00:00.000Z"}]);
        let m = model(&s, NOW, &Words::new("en"));
        let order: Vec<&str> = arr(&m["one_off"])
            .iter()
            .map(|r| r["task_id"].as_str().unwrap())
            .collect();
        assert_eq!(order, vec!["b", "a"]);
    }
}

#[cfg(test)]
mod anomaly_age {
    use super::*;

    #[test]
    fn an_item_showing_an_anomaly_takes_its_age_and_order() {
        let item = |issue: i64, task: &str, since: &str| {
            json!({"issue": issue, "place": "in_work", "stage": "at_work", "why": null,
                   "task_id": task, "since": since})
        };
        let run = |t: &str| {
            json!({"task_id": t, "project": "loom", "status": "in_use", "stage": "verified",
                   "range_id": 1})
        };
        let s = json!({
            "makibad": {"running": true, "heartbeat_at": "2026-11-24T09:59:57.000Z"},
            "projects": [{"slug": "loom", "repo": "example-org/loom"}],
            "runs": [run("a"), run("b")], "terminals": [], "pending": [],
            "pull_requests": [], "next_work": null,
            // a was dispatched first, but its error is the newer one.
            "anomalies": [{"task_id": "a", "rule": "error", "since": "2026-11-24T09:50:00.000Z"},
                          {"task_id": "b", "rule": "error", "since": "2026-11-24T09:00:00.000Z"}],
            "ranges": [{"id": 1, "project": "loom", "status": "active", "places": {},
                        "items": [item(1, "a", "2026-11-24T06:00:00.000Z"),
                                  item(2, "b", "2026-11-24T07:00:00.000Z")]}],
        });
        let m = model(&s, 1_795_514_400_000, &Words::new("en"));
        let r = &m["ranges"][0];
        assert_eq!(r["items"][0]["age_s"], 600);
        let order: Vec<i64> = arr(&r["active"])
            .iter()
            .map(|i| i["issue"].as_i64().unwrap())
            .collect();
        assert_eq!(order, vec![2, 1]);
    }
}

#[cfg(test)]
mod round3 {
    use super::*;

    fn base() -> Value {
        json!({"makibad": {"running": true, "heartbeat_at": "2026-11-24T09:59:57.000Z"},
               "projects": [{"slug": "loom", "repo": "example-org/loom"}],
               "runs": [], "terminals": [], "anomalies": [], "pending": [],
               "pull_requests": [], "next_work": null, "ranges": []})
    }

    #[test]
    fn a_range_carries_its_statement_and_report_as_status_has_them() {
        let mut s = base();
        let statement =
            json!({"language": "ja", "lines": [{"issue": 1, "text": "t", "from": "title"}]});
        let report = json!({"trigger": "ended", "landed": [], "unlanded": [], "waiting": []});
        s["ranges"] = json!([
            {"id": 4, "project": "loom", "status": "proposed", "items": [], "places": {},
             "statement": statement, "report": null},
            {"id": 5, "project": "loom", "status": "ended", "items": [], "places": {},
             "statement": null, "report": report},
            {"id": 6, "project": "loom", "status": "active", "items": [], "places": {}}
        ]);
        let m = model(&s, 1_795_514_400_000, &Words::new("en"));
        assert_eq!(m["ranges"][0]["statement"], statement);
        assert_eq!(m["ranges"][0]["report"], Value::Null);
        assert_eq!(m["ranges"][1]["report"], report);
        assert_eq!(m["ranges"][2]["statement"], Value::Null);
        assert_eq!(m["ranges"][2]["report"], Value::Null);
    }

    #[test]
    fn a_proposal_names_what_a_design_only_candidate_waits_for() {
        let mut s = base();
        s["ranges"] = json!([{"id": 4, "project": "loom", "status": "proposed", "items": [],
            "places": {}, "read_id": 7,
            "candidates": [{"issue": 9, "title": "T", "admitted": true, "left_out_why": null,
                            "design_only_waits": [3, 4]}]}]);
        let m = model(&s, 1_795_514_400_000, &Words::new("en"));
        let k = &m["ranges"][0]["proposal"]["would_start"][0];
        assert_eq!(k["design_only_waits"], json!([3, 4]));
        assert_eq!(
            k["detail"],
            Words::new("en").fill("stage.waits_landing", &[n("3, #4")])
        );
    }

    #[test]
    fn a_stop_of_a_whole_range_keeps_its_range_and_line() {
        let mut s = base();
        s["pending"] = json!([{"id": 9, "task_id": null, "status": "escalated", "range_id": 2,
                               "stop_line": "budget", "kind": "question", "question": "Go on?",
                               "created_at": "2026-11-24T09:00:00.000Z", "context": {}}]);
        let m = model(&s, 1_795_514_400_000, &Words::new("en"));
        let e = &m["answers"]["entries"][0];
        assert_eq!(e["range_id"], 2);
        assert_eq!(e["stop_line"], "budget");
    }

    #[test]
    fn a_belt_dispatch_is_started_by_makiba_once_in_words() {
        let ev = |id: i64, kind: &str, actor: &str| json!({"id": id, "kind": kind, "actor": actor, "payload": {}});
        let h = history(
            &[
                ev(1, "delegate_sent", "makibad"),
                ev(2, "belt_dispatched", "makibad"),
                ev(3, "delegate_sent", "secretary"),
            ],
            &Words::new("en"),
        );
        let w = Words::new("en");
        assert_eq!(h[0]["words"], w.get("hist.started.makiba"));
        assert_eq!(h[1]["words"], w.get("hist.started.makiba"));
        assert_eq!(h[2]["words"], w.get("hist.started.secretary"));
    }
}

#[cfg(test)]
mod round4 {
    use super::*;

    const NOW: i64 = 1_795_514_400_000;

    fn base() -> Value {
        json!({"makibad": {"running": true, "heartbeat_at": "2026-11-24T09:59:57.000Z"},
               "projects": [{"slug": "loom", "repo": "example-org/loom"}],
               "runs": [], "terminals": [], "anomalies": [], "pending": [],
               "pull_requests": [], "next_work": null, "ranges": []})
    }

    fn review_item(issue: i64, task: &str, pr: Value) -> Value {
        json!({"issue": issue, "place": "review", "stage": "ci", "why": null, "task_id": task,
               "pr": pr, "since": "2026-11-24T09:00:00.000Z"})
    }

    #[test]
    fn checks_are_found_by_task_else_by_the_items_own_number() {
        let mut s = base();
        // The one row of pull request 7 names task a; b's item names 7 itself; c's names none.
        s["pull_requests"] = json!([{"repo": "Example-Org/Loom", "pr": 7, "task_id": "a",
                                     "ci": "failed", "state": "open"}]);
        s["ranges"] = json!([{"id": 1, "project": "loom", "status": "active", "places": {},
            "items": [review_item(1, "a", Value::Null), review_item(2, "b", json!(7)),
                      review_item(3, "c", Value::Null)]}]);
        let m = model(&s, NOW, &Words::new("en"));
        let failed = Words::new("en").get("stage.checks_failed");
        let items = &m["ranges"][0]["items"];
        assert_eq!(items[0]["detail"], failed.as_str());
        assert_eq!(items[1]["detail"], failed.as_str());
        assert_eq!(items[2]["detail"], Value::Null);
    }

    #[test]
    fn a_review_item_with_an_open_anomaly_names_it() {
        let mut s = base();
        s["anomalies"] = json!([{"task_id": "a", "rule": "error",
                                 "since": "2026-11-24T09:50:00.000Z"}]);
        s["ranges"] = json!([{"id": 1, "project": "loom", "status": "active", "places": {},
            "items": [review_item(1, "a", Value::Null)]}]);
        let m = model(&s, NOW, &Words::new("en"));
        assert_eq!(
            m["ranges"][0]["items"][0]["words"],
            Words::new("en").get("fail.error")
        );
        assert_eq!(m["ranges"][0]["items"][0]["age_s"], 600);
    }

    #[test]
    fn the_issues_view_counts_not_ready_and_unchecked_apart() {
        let mut s = base();
        s["next_work"] = json!({"status": "no_candidates", "candidate_count": 0,
            "candidates": [], "input_truncated": "", "candidates_not_recorded": 0,
            "left_out_not_recorded": 0,
            "left_out": [
                {"project": "loom", "repo": "example-org/loom", "issue": 4, "kind": "blocked",
                 "reason": "r", "title": "t"},
                {"project": "loom", "repo": "example-org/loom", "issue": 5, "kind": "put_aside",
                 "reason": "r", "title": "t"},
                {"project": "atlas", "repo": null, "issue": null, "kind": "no_repository",
                 "reason": "r", "title": null}]});
        let m = model(&s, NOW, &Words::new("en"));
        let v = &m["views"]["issues"];
        assert_eq!(v["count"], 0);
        assert_eq!(v["not_ready"], 2);
        assert_eq!(v["unchecked"], 1);
    }
}

#[cfg(test)]
mod setup_confirmation {
    use super::*;

    #[test]
    fn every_name_setup_takes_has_its_line_and_a_flag_or_a_shell_word_has_none() {
        let line = |repo: &str, slug: &str| {
            let control = json!({"confirm": {"act": "setup", "id": slug, "read_id": 3}});
            let kept = json!({"repo": repo, "slug": slug, "read": 3, "blocked": null});
            setup_line(&control, &[kept])
        };
        for (repo, slug) in [("acme/shop", "_shop"), ("acme/.github", "github")] {
            let want = format!("makiba setup {repo} --slug {slug} --read 3");
            assert_eq!(line(repo, slug), json!(want));
        }
        for (repo, slug) in [
            ("acme/shop", "-x"),
            ("acme/shop", "a b"),
            ("-acme/shop", "shop"),
            ("acme/a;b", "shop"),
            ("acme", "shop"),
        ] {
            assert_eq!(line(repo, slug), Value::Null, "{repo} {slug}");
        }
    }
}
