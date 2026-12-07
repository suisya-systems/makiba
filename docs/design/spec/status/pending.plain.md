| Status field | Source |
| --- | --- |
| `pending[].plain` | Issue 1529: `plain` of `pending.context_json`, the question in plain words in the person's language: null when not set and for an entry with `prompt_text`; else an object: `question`, `if_yes`, `if_no`, `recommend`, `why`, and `tests`, the entry's `edits_tests` (an empty list when it has none) |
