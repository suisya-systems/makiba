| Status field | Source |
| --- | --- |
| `pending[].stop_line` | `stop_line` of `pending.context_json`: the line of a stop of the belt (Issue 248, `docs/design/belt.md` section 5), null when not set; also for an entry with `prompt_text`, since `makibad` writes it |
