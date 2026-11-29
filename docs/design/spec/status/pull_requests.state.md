| Status field | Source |
| --- | --- |
| `pull_requests[].state` | `merged` with a `pr_merged` of that pull request (repository in any case, and number), of any run; else `closed` when the newest of its `pr_closed`, `pr_reopened`, `pr_opened` and `fix_pushed` (repository in any case, and number), of any run, is a `pr_closed` (Issue 491); else `open` |
