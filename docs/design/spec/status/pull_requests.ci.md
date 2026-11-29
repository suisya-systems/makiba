| Status field | Source |
| --- | --- |
| `pull_requests[].ci` | `running` while a `pr_watches` row of that repository, number and head is `watching`; else `status` (`passed` or `failed`) of the newest `ci_completed` of them written after the newest `pr_closed` of the pull request, or of any time when that head was recorded again (`pr_opened`, `fix_pushed`) after that close; else null |
