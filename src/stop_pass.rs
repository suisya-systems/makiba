//! The case a stop shows the person and a pass binds to (Issue 948, docs/design/stop-pass.md
//! sections 3 and 4): its fields, the whole texts their sums are taken over, the lines shown and
//! their sum. Shared by `makibad`, which writes the stop and compares the case when it claims a
//! pass, and by `makiba pass`, which checks the sums before it shows anything.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The merge gate's holder (stop-pass.md section 4).
pub const HOLDER_GATE: &str = "gate";

/// The fields of the gate's case, in the order they are shown.
const GATE_FIELDS: &[&str] = &["repo", "pr", "head", "verdict", "reason_sum"];
/// The texts of the gate's case, in the order they are shown.
const GATE_TEXTS: &[&str] = &["reason"];

/// `makiba up`'s approval key step's holder (stop-pass.md sections 4 and 5.2, Issue 949).
pub const HOLDER_UP: &str = "up";

/// The fields of `up`'s case, in the order they are shown.
const UP_FIELDS: &[&str] = &["subject", "key", "scan_sum"];
/// The texts of `up`'s case, in the order they are shown.
const UP_TEXTS: &[&str] = &["scan"];

/// The language check question's holder (Issue 1371): the person's yes to the question of
/// Issue 339 writes its pass from `answer`, and the merge attempt that lands by that yes claims it.
pub const HOLDER_LANGUAGE: &str = "language";

/// The fields of the language check's case, in the order they are shown.
const LANGUAGE_FIELDS: &[&str] = &["repo", "pr", "head", "question_sum"];
/// The texts of the language check's case, in the order they are shown.
const LANGUAGE_TEXTS: &[&str] = &["question"];

/// The holder of the person's `merge approve` of a pending merge entry (Issue 951, stop-pass.md
/// section 6). Its pass is written and claimed in the attempt's transaction; no entry carries it.
pub const HOLDER_MERGE: &str = "merge";

/// The fields of the merge holder's case, in the order they are shown.
const MERGE_FIELDS: &[&str] = &["repo", "pr", "head", "text_sum"];
/// The texts of the merge holder's case, in the order they are shown.
const MERGE_TEXTS: &[&str] = &["text"];

/// The holder of a known limit the person accepted for a close (Issue 1372, stop-pass.md section
/// 6). Its pass is written and claimed in the transaction of `run_closed`; no entry carries it.
pub const HOLDER_LIMIT: &str = "limit";

/// The fields of the limit holder's case, in the order they are shown.
const LIMIT_FIELDS: &[&str] = &["task", "limit_sum", "reason_sum", "pending_id"];
/// The texts of the limit holder's case, in the order they are shown.
const LIMIT_TEXTS: &[&str] = &["limit", "reason"];
/// The fields of the limit holder's case that may be null (shown as `null`): a close by the
/// person's own key names no pending entry.
const LIMIT_NULLABLE: &[&str] = &["pending_id"];

/// The holder of the person's signed acceptance approval of a pending merge entry (Issue 1373,
/// stop-pass.md section 6). Its pass is written with `acceptance_approved` and claimed by the
/// request that approval authorizes; no entry carries it.
pub const HOLDER_ACCEPTANCE: &str = "acceptance";

/// The fields of the acceptance holder's case, in the order they are shown.
const ACCEPTANCE_FIELDS: &[&str] = &["repo", "pr", "head", "method", "text_sum"];
/// The texts of the acceptance holder's case, in the order they are shown.
const ACCEPTANCE_TEXTS: &[&str] = &["text"];

/// The SHA-256 of `text`, in hex.
pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn order(holder: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match holder {
        HOLDER_GATE => Some((GATE_FIELDS, GATE_TEXTS)),
        HOLDER_UP => Some((UP_FIELDS, UP_TEXTS)),
        HOLDER_LANGUAGE => Some((LANGUAGE_FIELDS, LANGUAGE_TEXTS)),
        HOLDER_MERGE => Some((MERGE_FIELDS, MERGE_TEXTS)),
        HOLDER_LIMIT => Some((LIMIT_FIELDS, LIMIT_TEXTS)),
        HOLDER_ACCEPTANCE => Some((ACCEPTANCE_FIELDS, ACCEPTANCE_TEXTS)),
        _ => None,
    }
}

/// The fields of `holder`'s case that may be null.
fn nullable(holder: &str) -> &'static [&'static str] {
    match holder {
        HOLDER_LIMIT => LIMIT_NULLABLE,
        _ => &[],
    }
}

/// The `pass` object of `makiba up`'s approval key stop (Issue 949): the subject `approval_key`,
/// the key's resolved path `key`, and `scan`, the scan snapshot's lines, whose SHA-256 is
/// `scan_sum`.
pub fn up_case(key: &str, scan: &str) -> Value {
    let case = json!({"subject": "approval_key", "key": key, "scan_sum": sha256_hex(scan)});
    let texts = json!({"scan": scan});
    let text = case_text(HOLDER_UP, &case, &texts).unwrap_or_default();
    json!({"holder": HOLDER_UP, "case": case, "texts": texts, "case_sum": sha256_hex(&text),
           "case_text": text})
}

/// The lines shown for `case` and `texts` of `holder`: one `name: value` line per field in the
/// holder's order (a string as it is, a number as its digits), then each text as a line `name:`
/// followed by the text and a line end. `None` for another holder, or a field or text missing; a
/// null is shown as `null` only for a field the holder names as nullable.
pub fn case_text(holder: &str, case: &Value, texts: &Value) -> Option<String> {
    let (fields, names) = order(holder)?;
    let mut out = String::new();
    for f in fields {
        let v = match &case[*f] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Null if nullable(holder).contains(f) => "null".to_string(),
            _ => return None,
        };
        out.push_str(&format!("{f}: {v}\n"));
    }
    for t in names {
        out.push_str(&format!("{t}:\n{}\n", texts[*t].as_str()?));
    }
    Some(out)
}

/// The `pass` object of the merge gate's stop on `repo`#`pr` at `head`, refused with `verdict`
/// for `reason`.
pub fn gate_case(repo: &str, pr: i64, head: &str, verdict: &str, reason: &str) -> Value {
    let case = json!({
        "repo": repo.to_lowercase(), "pr": pr, "head": head, "verdict": verdict,
        "reason_sum": sha256_hex(reason),
    });
    let texts = json!({"reason": reason});
    let text = case_text(HOLDER_GATE, &case, &texts).unwrap_or_default();
    json!({"holder": HOLDER_GATE, "case": case, "texts": texts, "case_sum": sha256_hex(&text),
           "case_text": text})
}

/// The pass object of the person's yes to the language check `question` of `repo`#`pr`, whose
/// head recorded when they answered is `head` (Issue 1371).
pub fn language_case(repo: &str, pr: i64, head: &str, question: &str) -> Value {
    let case = json!({
        "repo": repo.to_lowercase(), "pr": pr, "head": head,
        "question_sum": sha256_hex(question),
    });
    let texts = json!({"question": question});
    let text = case_text(HOLDER_LANGUAGE, &case, &texts).unwrap_or_default();
    json!({"holder": HOLDER_LANGUAGE, "case": case, "texts": texts,
           "case_sum": sha256_hex(&text), "case_text": text})
}

/// The case of the person's approval of the pending merge entry for `repo`#`pr` at `head` whose
/// printed text is `text` (Issue 951): holder `merge`, its case, texts, case text and sum.
pub fn merge_case(repo: &str, pr: i64, head: &str, text: &str) -> Value {
    let case = json!({
        "repo": repo.to_lowercase(), "pr": pr, "head": head, "text_sum": sha256_hex(text),
    });
    let texts = json!({"text": text});
    let shown = case_text(HOLDER_MERGE, &case, &texts).unwrap_or_default();
    json!({"holder": HOLDER_MERGE, "case": case, "texts": texts, "case_sum": sha256_hex(&shown),
           "case_text": shown})
}

/// The case of a known limit `limit` of `task` the person accepted for `reason`, by the pending
/// entry `pending` or by the person's own key (Issue 1372): holder `limit`, its case, texts, case
/// text and sum.
pub fn limit_case(task: &str, limit: &str, reason: &str, pending: Option<i64>) -> Value {
    let case = json!({
        "task": task, "limit_sum": sha256_hex(limit), "reason_sum": sha256_hex(reason),
        "pending_id": pending,
    });
    let texts = json!({"limit": limit, "reason": reason});
    let shown = case_text(HOLDER_LIMIT, &case, &texts).unwrap_or_default();
    json!({"holder": HOLDER_LIMIT, "case": case, "texts": texts, "case_sum": sha256_hex(&shown),
           "case_text": shown})
}

/// The case of the person's signed acceptance approval of the pending merge entry for
/// `repo`#`pr` at `head` by `method`, whose signed approval text is `text` (Issue 1373): holder
/// `acceptance`, its case, texts, case text and sum.
pub fn acceptance_case(repo: &str, pr: i64, head: &str, method: &str, text: &str) -> Value {
    let case = json!({
        "repo": repo.to_lowercase(), "pr": pr, "head": head, "method": method,
        "text_sum": sha256_hex(text),
    });
    let texts = json!({"text": text});
    let shown = case_text(HOLDER_ACCEPTANCE, &case, &texts).unwrap_or_default();
    json!({"holder": HOLDER_ACCEPTANCE, "case": case, "texts": texts,
           "case_sum": sha256_hex(&shown), "case_text": shown})
}

/// Whether a `pass` object's texts give its sums (section 3.1): each `<x>_sum` of the case is the
/// SHA-256 of `texts.<x>`, each text has its sum, `case_text` is the one the case and texts give,
/// and `case_sum` is its SHA-256.
pub fn check(pass: &Value) -> Result<(), String> {
    let holder = pass["holder"].as_str().ok_or("it names no holder")?;
    let (fields, names) = order(holder).ok_or_else(|| format!("holder {holder} is not known"))?;
    let case = &pass["case"];
    let texts = &pass["texts"];
    for f in fields {
        if let Some(x) = f.strip_suffix("_sum") {
            let text = texts[x]
                .as_str()
                .ok_or_else(|| format!("{f} has no text {x}"))?;
            if case[*f].as_str() != Some(sha256_hex(text).as_str()) {
                return Err(format!("{f} is not the SHA-256 of its text {x}"));
            }
        }
    }
    for t in names {
        if !fields.contains(&format!("{t}_sum").as_str()) {
            return Err(format!("the text {t} has no sum"));
        }
    }
    let text = case_text(holder, case, texts).ok_or("its case lacks a field")?;
    if pass["case_text"].as_str() != Some(text.as_str()) {
        return Err("case_text is not the one its case and texts give".into());
    }
    if pass["case_sum"].as_str() != Some(sha256_hex(&text).as_str()) {
        return Err("case_sum is not the SHA-256 of case_text".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gate_case_checks_and_an_altered_text_does_not() {
        let mut p = gate_case("O/R", 5, "abc", "review_missing", "no review");
        assert_eq!(check(&p), Ok(()));
        assert_eq!(p["case"]["repo"], json!("o/r"));
        p["texts"]["reason"] = json!("other");
        assert!(check(&p).is_err());
    }

    #[test]
    fn an_up_case_checks_and_an_altered_scan_does_not() {
        let mut p = up_case("/k", "makibad: running\nkey: /k");
        assert_eq!(check(&p), Ok(()));
        assert_eq!(p["case"]["subject"], json!("approval_key"));
        p["texts"]["scan"] = json!("makibad: not running\nkey: /k");
        assert!(check(&p).is_err());
    }
}
