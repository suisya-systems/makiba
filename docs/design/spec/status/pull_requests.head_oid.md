| Status field | Source |
| --- | --- |
| `pull_requests[].head_oid` | `head_oid` of its `pr_merged` when merged and set; else of the newest `pr_opened` or `fix_pushed` of that pull request (repository in any case, and number) of any run (Issue 569: a run that replaced another on it gives its head to the one row), else of the run's newest watch of it; null when none |
