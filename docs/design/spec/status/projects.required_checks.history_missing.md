| Status field | Source |
| --- | --- |
| `projects[].required_checks.history_missing` | the history rules of a ruleset (`deletion`, `non_fast_forward`) the default branch lacks, from the newest `required_checks_read` of that repository and branch whose rules read succeeded; null with no repository or before such a read (Issue 242) |
