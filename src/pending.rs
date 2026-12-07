//! A pending entry's `context_json`, read through one type (Issue 962, docs/design/record-names.md
//! section 4 step 3).
//!
//! Rust that reads the `context_json` column takes a [`PendingContext`] and its getters, not a
//! `serde_json::Value` indexed by a string, so each field it reads is named once here and listed
//! in `crate::spec::PENDING_CONTEXT_FIELDS`. Writers (the `json!` objects, `json_set`,
//! `json_patch`) are not changed.

use rusqlite::types::{FromSql, FromSqlResult, ValueRef};
use serde_json::Value;

/// The texts of an entry's plain words (Issue 1529): the question as the person reads it.
pub const PLAIN_PARTS: [&str; 5] = ["question", "if_yes", "if_no", "recommend", "why"];

/// The parsed `context_json` of a pending entry. What it holds is what `serde_json` read; an
/// unreadable text read with [`PendingContext::lossy`] holds `null`, and every getter of a field
/// it does not hold, or holds with another type, gives `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PendingContext(Value);

impl PendingContext {
    /// The fields the getters read.
    pub const FIELDS: &'static [&'static str] = &[
        "approval",
        "background",
        "cause",
        "edits_tests",
        "hand",
        "head",
        "helpers",
        "if_no",
        "if_yes",
        "method",
        "pass",
        "plain",
        "pr",
        "range_id",
        "reason",
        "recommend",
        "recommend_answer",
        "repo",
        "requested_by",
        "stop_line",
        "tests",
        "text",
        "text_sum",
        "to",
        "warnings",
        "why",
    ];

    /// `text` parsed, or the error of an unreadable text.
    pub fn parse(text: &str) -> Result<PendingContext, serde_json::Error> {
        serde_json::from_str(text).map(PendingContext)
    }

    /// `text` parsed; `null` when it is unreadable.
    pub fn lossy(text: &str) -> PendingContext {
        PendingContext::parse(text).unwrap_or_default()
    }

    /// A context already read as JSON.
    pub fn of(value: Value) -> PendingContext {
        PendingContext(value)
    }

    /// The whole context, for a reader that compares or keeps it as it is.
    pub fn value(&self) -> &Value {
        &self.0
    }

    fn str(&self, field: &str) -> Option<&str> {
        self.0[field].as_str()
    }

    fn list(&self, field: &str) -> Option<Vec<String>> {
        self.0[field]
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(String::from))
            .collect()
    }

    /// One of the five parts of a question's context (`door::CONTEXT_PARTS`): `background`,
    /// `if_yes`, `if_no`, `recommend`, `why`. `None` for another name.
    pub fn part(&self, part: &str) -> Option<&str> {
        match part {
            "background" | "if_yes" | "if_no" | "recommend" | "why" => self.str(part),
            _ => None,
        }
    }

    /// The plain words (Issue 1529), each of `PLAIN_PARTS`, and `tests`, the existing tests a yes
    /// lets the design edit (`edits_tests`): a view that shows the plain words in place of the
    /// question still names them (Issue 843). `None` unless every part is a text.
    pub fn plain(&self) -> Option<Value> {
        let stored = &self.0["plain"];
        let mut out = serde_json::Map::new();
        for part in PLAIN_PARTS {
            out.insert(part.into(), stored[part].as_str()?.into());
        }
        let tests = self.list("edits_tests").unwrap_or_default();
        out.insert("tests".into(), tests.into());
        Some(Value::Object(out))
    }

    /// The recommendation as an answer, as `pending add` stored it (Issue 257 for a range's stop,
    /// Issue 1416 for every entry): `yes`, `no` or `none`; `None` when not set or another value.
    pub fn recommend_answer(&self) -> Option<&str> {
        self.str("recommend_answer")
            .filter(|a| ["yes", "no", "none"].contains(a))
    }

    /// Whether a merge entry asks the person to merge the pull request by hand (Issue 1447).
    pub fn hand(&self) -> bool {
        self.0["hand"] == true
    }

    /// Why the person must merge it: the cause of a hand-merge request.
    pub fn cause(&self) -> Option<&str> {
        self.str("cause")
    }

    /// The refusal of an answer to, or an approval of, the hand-merge request `id`.
    pub fn hand_refusal(&self, id: i64) -> String {
        format!(
            "pending entry {id} asks you to merge {}#{} yourself on GitHub; it has no answer",
            self.repo().unwrap_or_default(),
            self.pr_text()
        )
    }

    /// A merge entry's repository (`owner/name`).
    pub fn repo(&self) -> Option<&str> {
        self.str("repo")
    }

    /// The pull request's number of a merge entry.
    pub fn pr(&self) -> Option<i64> {
        self.0["pr"].as_i64()
    }

    /// The pull request's number as a notice writes it: the JSON it holds as it is (`null` when
    /// the entry holds none).
    pub fn pr_text(&self) -> String {
        self.0["pr"].to_string()
    }

    /// The head a merge entry or a `tests` stop names.
    pub fn head(&self) -> Option<&str> {
        self.str("head")
    }

    /// A merge entry's merge method.
    pub fn method(&self) -> Option<&str> {
        self.str("method")
    }

    /// Who asked for a merge entry.
    pub fn requested_by(&self) -> Option<&str> {
        self.str("requested_by")
    }

    /// The text of a merge entry that `makiba merge approve` prints.
    pub fn text(&self) -> Option<&str> {
        self.str("text")
    }

    /// The SHA-256 of a merge entry's `text`.
    pub fn text_sum(&self) -> Option<&str> {
        self.str("text_sum")
    }

    /// The gate's reason a merge entry shows (its text's `Gate:` line).
    pub fn reason(&self) -> Option<&str> {
        self.str("reason")
    }

    /// The acceptance approval text a merge entry asks the person to sign.
    pub fn approval(&self) -> Option<&str> {
        self.str("approval")
    }

    /// The approval field as the entry holds it, of whatever type (`null` when absent), for a
    /// reader that compares it with a new reading.
    pub fn approval_raw(&self) -> &Value {
        &self.0["approval"]
    }

    /// The gate's warnings a merge entry showed; a warning that is not a string is left out.
    pub fn warnings(&self) -> Vec<String> {
        self.0["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect()
    }

    /// The test files a `tests` stop names; `None` unless every one is a string.
    pub fn tests(&self) -> Option<Vec<String>> {
        self.list("tests")
    }

    /// The helper files a `tests` stop names; `None` unless every one is a string.
    pub fn helpers(&self) -> Option<Vec<String>> {
        self.list("helpers")
    }

    /// The case a stop lets `makiba pass` past (Issue 948, `crate::stop_pass`); `None` when the
    /// entry holds no object there.
    pub fn pass(&self) -> Option<&Value> {
        self.0.get("pass").filter(|v| v.is_object())
    }

    /// `stop_line`, `range_id` or `to` as `makiba status` prints them: a string or a number, else
    /// `None`. `None` for another name.
    pub fn shown(&self, field: &str) -> Option<&Value> {
        match field {
            "stop_line" | "range_id" | "to" => match &self.0[field] {
                v @ (Value::String(_) | Value::Number(_)) => Some(v),
                _ => None,
            },
            _ => None,
        }
    }
}

/// A `context_json` column read as [`PendingContext::lossy`] reads it; a NULL reads as `null`.
impl FromSql for PendingContext {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Null => Ok(PendingContext::default()),
            other => Ok(PendingContext::lossy(other.as_str()?)),
        }
    }
}
