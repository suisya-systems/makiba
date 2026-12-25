//! The merge gate's warnings in the person's language (Issue 1603), from the fixed sentences of
//! `roles/locale/warnings/<lang>.tsv`. Beside each English line a merge entry keeps the parts it
//! was made of (`warning_parts`): `key`, the sentence, and the values, all texts. The English line
//! stays what the approval is bound to, so a part is worded only when its English sentence is that
//! line byte for byte; otherwise the line is given as it was written. It names no other module of
//! makiba: the person's command reaches it.

use serde_json::Value;

const EN: &str = include_str!("../roles/locale/warnings/en.tsv");
const JA: &str = include_str!("../roles/locale/warnings/ja.tsv");

/// `ja`: the Japanese table; any other code: English.
fn table(lang: &str) -> &'static str {
    if lang == "ja" { JA } else { EN }
}

fn row(table: &'static str, key: &str) -> Option<&'static str> {
    table
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('\t'))
        .find(|(k, _)| *k == key)
        .map(|(_, t)| t)
}

/// The row `warning.<name>` with each `{x}` replaced by `values`' `x`, in one pass, so a value
/// that holds braces stays as it is. `None` when the row or a value is missing.
fn fill(t: &'static str, name: &str, values: &[(&str, &str)]) -> Option<String> {
    let mut rest = row(t, &format!("warning.{name}"))?;
    let mut out = String::new();
    while let Some((before, after)) = rest.split_once('{') {
        let (slot, after) = after.split_once('}')?;
        out.push_str(before);
        out.push_str(values.iter().find(|(n, _)| *n == slot)?.1);
        rest = after;
    }
    out.push_str(rest);
    Some(out)
}

/// The row of `name` filled with the texts of `part` under the same names.
fn sentence(t: &'static str, name: &str, part: &Value, slots: &[&str]) -> Option<String> {
    let values = slots
        .iter()
        .map(|s| Some((*s, part[*s].as_str()?)))
        .collect::<Option<Vec<_>>>()?;
    fill(t, name, &values)
}

/// Each path with the object ids it was judged from, as the gate lists them.
fn changes(t: &'static str, part: &Value) -> Option<String> {
    let list = part["changes"].as_array()?.iter().map(|c| {
        let ids = c["ids"].as_array()?.iter().map(|pair| {
            let at = fill(t, &format!("at.{}", pair[0].as_str()?), &[])?;
            let id = match pair[1].as_str()? {
                "none" => fill(t, "at.none", &[])?,
                id => id.to_string(),
            };
            Some(format!("{at} {id}"))
        });
        let ids = ids.collect::<Option<Vec<_>>>()?.join(", ");
        Some(format!("{} ({ids})", c["path"].as_str()?))
    });
    Some(list.collect::<Option<Vec<_>>>()?.join("; "))
}

/// The items of `part`'s list `field`, each the row `name`, joined as the gate joins them.
fn items(t: &'static str, name: &str, part: &Value, field: &str, slots: &[&str]) -> Option<String> {
    let list = part[field]
        .as_array()?
        .iter()
        .map(|i| sentence(t, name, i, slots));
    Some(list.collect::<Option<Vec<_>>>()?.join(", "))
}

/// The merge order's line: its head sentence, then what waits, what was not read and the mutual
/// hold, each only when there is one.
fn order(t: &'static str, part: &Value) -> Option<String> {
    let mut paths = part["paths"]
        .as_array()?
        .iter()
        .map(|p| p.as_str().map(String::from))
        .collect::<Option<Vec<_>>>()?;
    if let Some(n) = part["more"].as_str() {
        paths.push(fill(t, "more", &[("n", n)])?);
    }
    let pr = part["pr"].as_str()?;
    let mut line = fill(t, "order", &[("pr", pr), ("paths", &paths.join(", "))])?;
    let waits = items(
        t,
        "order.waits",
        part,
        "waits",
        &["n", "task", "commit", "files"],
    )?;
    if !waits.is_empty() {
        line = format!("{line}: {waits}");
    }
    let unread = items(t, "order.unread", part, "unread", &["n", "task", "why"])?;
    if !unread.is_empty() {
        let lead = fill(t, "order.unread_lead", &[])?;
        line = format!("{line}; {lead}: {unread}");
    }
    if let Some(list) = part["mutual"].as_str() {
        line = format!("{line}; {}", fill(t, "order.mutual", &[("list", list)])?);
    }
    Some(line)
}

/// The sentence of `part` in the table `t`; `None` for a kind unknown or a part not whole.
fn worded(t: &'static str, part: &Value) -> Option<String> {
    let key = part["key"].as_str()?;
    let slots: &[&str] = match key {
        "review_none" => &["head"],
        "review_blockers" => &["head", "reader", "n"],
        "review_left" => &["head", "reader", "n", "review", "findings"],
        "review_left_unlisted" => &["head", "reader", "n", "review"],
        "review_not_established" => &["head", "reason"],
        "review_lost" => &["head", "round", "of", "start"],
        "tests_edited" | "no_ci_publish" => &["files"],
        "helpers_changed" | "merged_tests" => {
            let files = changes(t, part)?;
            return fill(t, key, &[("files", &files)]);
        }
        "acceptance_ask" => &["records"],
        "acceptance_approved" => &["id", "records"],
        "no_ci" | "ci_not_failed" => &[],
        "order" => return order(t, part),
        "safety_list" | "safety_names" | "makiba_list" => &["file"],
        "range_mode" => &["id", "approved", "mode"],
        _ => return None,
    };
    sentence(t, key, part, slots)
}

/// Each of `warnings` in `lang`, from the part at its place in `parts`; the English line itself
/// where there is no part that makes it.
pub fn lines(lang: &str, warnings: &[&str], parts: &Value) -> Vec<String> {
    let t = table(lang);
    warnings
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let part = &parts[i];
            worded(EN, part)
                .filter(|en| en == line)
                .and_then(|_| worded(t, part))
                .unwrap_or_else(|| line.to_string())
        })
        .collect()
}

/// Every kind of warning from the function of the gate that composes it: the English rows give
/// that very line, and the Japanese rows another that holds the same values.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::door::{self, Warned};
    use crate::daemon::gate::{Change, MergeOrder, Waiting};
    use serde_json::json;

    fn check(w: &Warned, values: &[&str]) {
        let parts = json!([w.part]);
        assert_eq!(worded(EN, &w.part).as_deref(), Some(w.line.as_str()));
        let ja = lines("ja", &[w.line.as_str()], &parts).remove(0);
        assert_ne!(ja, w.line);
        for v in values {
            assert!(ja.contains(v), "{v} is not in {ja}");
        }
    }

    fn change(path: &str, ids: &[&str]) -> Change {
        Change {
            path: path.into(),
            ids: ids.iter().map(|i| i.to_string()).collect(),
        }
    }

    #[test]
    fn every_review_state_that_asks() {
        let head = "0123456789abcdef";
        for (state, values) in [
            ("none", vec!["0123456789ab"]),
            ("blockers", vec!["0123456789ab", "codex", "3"]),
            ("not-established", vec!["0123456789ab", "no {head} came"]),
        ] {
            let r = json!({"state": state, "head": head, "reader": "codex",
                           "findings": {"blocker": 3}, "reason": "no {head} came"});
            check(&door::review_warning(&r), &values);
        }
    }

    #[test]
    fn the_tests_the_helpers_and_the_acceptance() {
        let files = ["tests/a.rs".to_string(), "tests/b.rs".to_string()];
        check(&door::edited_warning(&files), &["tests/a.rs, tests/b.rs"]);
        let helpers = [change("tests/common/h.rs", &["none", "aaa"])];
        let merged = [change("tests/m.rs", &["bbb", "ccc", "100755 ddd"])];
        let both = door::helper_warnings(&helpers, &merged);
        assert_eq!(both.len(), 2);
        check(&both[0], &["tests/common/h.rs", "aaa"]);
        check(&both[1], &["tests/m.rs", "bbb", "ccc", "100755 ddd"]);
        let records = ["changed tests/a.rs".to_string()];
        check(&door::failed_warning(&records, None), &[&records[0]]);
        check(
            &door::failed_warning(&records, Some(41)),
            &["41", &records[0]],
        );
    }

    #[test]
    fn no_ci_the_safety_list_and_the_range_mode() {
        check(&door::safety_list_warning(), &[".github/trust-paths"]);
        check(&door::no_ci_warning("no_ci", &[]), &["CI"]);
        let publishes = [".github/workflows/p.yml abc".to_string()];
        check(
            &door::no_ci_warning("no_ci_publish", &publishes),
            &[&publishes[0]],
        );
        check(
            &door::range_warning(7, "acceptance", "human"),
            &["7", "acceptance", "human"],
        );
    }

    #[test]
    fn a_merge_order_with_more_than_ten_paths() {
        let waiting = |pr: i64, check_adding| Waiting {
            pr,
            task: format!("t{pr}"),
            test_commit: "abcdef0123".into(),
            declared: vec!["tests/x.rs".into(), "tests/y.rs".into()],
            check_adding,
        };
        let m = MergeOrder {
            paths: (0..12).map(|i| format!("tools/c{i}.py")).collect(),
            waits_for: vec![waiting(8, true), waiting(9, false)],
            not_read: vec![(10, "t10".into(), "boom".into())],
            ..Default::default()
        };
        let w = door::order_warning("o/r", 7, &m);
        assert!(w.line.contains("and 2 more"), "{}", w.line);
        check(
            &w,
            &[
                "o/r#7",
                "tools/c9.py",
                "t8",
                "abcdef0",
                "tests/y.rs",
                "t10",
                "boom",
            ],
        );
        let unread_only = MergeOrder {
            paths: vec!["tools/c.py".into()],
            not_read: m.not_read.clone(),
            ..Default::default()
        };
        check(&door::order_warning("o/r", 7, &unread_only), &["t10"]);
    }
}
