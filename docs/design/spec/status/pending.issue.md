| Status field | Source |
| --- | --- |
| `pending[].issue` | Issue 1437: the Issue of the entry's task; null when the entry has no task or its run names no Issue of its own project (as `runs[].issue` reads it); else an object: `repo` (`OWNER/NAME` of the project's `origin_url`, null when that is no GitHub URL), `number`, and `title`, the Issue's title as recorded at dispatch: `runs.title` for a range's task, else `$.issue_title` of the run's `delegate_sent`, null when the dispatch recorded none |
