//! Codex, as the program makibad runs as a review round's other reader (Issue 2481): only the
//! reader of what `codex exec --json` prints about its model calls. makibad launches no Codex
//! session; the review module runs the program and hands its output here.

use super::UsageCall;

/// The model calls of what `codex exec --json` printed, `out` (Issue 2481): one call per
/// `turn.completed` event, from its `usage`.
///
/// Measured on codex-cli 0.178.0 (two runs of one prompt, the person's host): a turn reports
/// `input_tokens` 14040 with `cached_input_tokens` 10240, the cached part inside the input, as the
/// OpenAI usage form has it. So input is `input_tokens - cached_input_tokens` (not below 0), cache
/// read is `cached_input_tokens`, output is `output_tokens`, and cache write is
/// `cache_write_input_tokens` where the line gives it, else unknown. A count the line does not give
/// is unknown; input is unknown when either of its two parts is.
///
/// The model is a `model` string on an event of the stream when one is there (the newest), else
/// `unknown`: makibad names none to the program. A call's id is `turn-<n>`, the n-th
/// `turn.completed` of the output, from 1. The stream gives no time: `at` is empty. A run cut
/// before its turn completed gives no call.
pub fn exec_usage(out: &str) -> Vec<UsageCall> {
    let mut model: Option<String> = None;
    let mut calls = Vec::new();
    for v in out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    {
        if let Some(m) = v["model"].as_str().filter(|m| !m.is_empty()) {
            model = Some(m.to_string());
        }
        if v["type"] != "turn.completed" {
            continue;
        }
        let usage = &v["usage"];
        let n = |k: &str| usage[k].as_i64();
        let cached = n("cached_input_tokens");
        calls.push(UsageCall {
            id: format!("turn-{}", calls.len() + 1),
            model: String::new(),
            input: n("input_tokens")
                .zip(cached)
                .map(|(input, cached)| (input - cached).max(0)),
            output: n("output_tokens"),
            cache_write: n("cache_write_input_tokens"),
            cache_read: cached,
            at: String::new(),
        });
    }
    let model = model.unwrap_or_else(|| "unknown".into());
    for c in &mut calls {
        c.model = model.clone();
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The measured line of codex-cli 0.178.0: the cached part is taken out of the input, and the
    /// cache write it gives is kept.
    #[test]
    fn a_completed_turn_is_one_call_with_the_cached_part_out_of_the_input() {
        let out = [
            r#"{"type":"thread.started","thread_id":"t"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":14040,"cached_input_tokens":10240,"cache_write_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":0}}"#,
        ]
        .join("\n");
        assert_eq!(
            exec_usage(&out),
            vec![UsageCall {
                id: "turn-1".into(),
                model: "unknown".into(),
                input: Some(3800),
                output: Some(5),
                cache_write: Some(0),
                cache_read: Some(10240),
                at: String::new(),
            }]
        );
    }

    /// A line with no cache write leaves it unknown; a model on the stream is the calls'; each
    /// turn is a call; a cut line and a run with no completed turn give none.
    #[test]
    fn what_a_line_does_not_give_is_unknown_and_a_cut_run_gives_none() {
        let out = [
            r#"{"type":"turn.started","model":"gpt-x"}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":2}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":3,"cached_input_tokens":9,"output_tokens":1}}"#,
            r#"{"type":"turn.completed","usage":{"output_tokens":1}}"#,
            r#"{"type":"turn.comp"#,
        ]
        .join("\n");
        let calls = exec_usage(&out);
        assert_eq!(calls.len(), 3);
        assert_eq!(
            (calls[0].id.as_str(), calls[0].model.as_str()),
            ("turn-1", "gpt-x")
        );
        assert_eq!(
            (calls[0].input, calls[0].cache_read, calls[0].cache_write),
            (Some(6), Some(4), None)
        );
        assert_eq!(calls[1].input, Some(0), "never below 0");
        assert_eq!((calls[2].input, calls[2].output), (None, Some(1)));
        assert!(exec_usage(r#"{"type":"turn.started"}"#).is_empty());
        assert!(exec_usage("").is_empty());
    }
}
