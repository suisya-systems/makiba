| Status field | Source |
| --- | --- |
| `pull_request_history[].changes` | what the ledger recorded of the pull request's checks and state, oldest first by `occurred_at`, then id: of every event of its repository (any case) and number, `running` for a `ci_watch_started`, `passed` or `failed` for a `ci_completed` of that `status` (any other status is left out), `merged` for a `pr_merged`, `closed` for a `pr_closed` and `open` for a `pr_reopened`; null when none is recorded. The screen draws it as the pull request's history bar (`row.bar`) |
