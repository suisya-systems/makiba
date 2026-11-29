| Kind | Written when | Payload |
| --- | --- | --- |
| `dispatcher_started` / `dispatcher_stopped` | `makibad` starts, stops cleanly | `pid`, `base`, `base_version`, `merge_approval_mode` (`makibad`'s, Issue 383), `base_session` (the base session `makibad` connects to, Issue 411), `max_concurrent_workers` (the capacity its fill holds runs against, which `ranges[].slots` shows, Issue 613), `build_commit` (the commit the build is of, null when not known, Issue 735) |
