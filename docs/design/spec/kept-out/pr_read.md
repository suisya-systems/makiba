Part of [spec.md](../../spec.md) section 10: event kinds kept out of the folder [spec/events/](../events/) (Issue 822). A section named here is a section of spec.md.

The PR watch writes one more kind of its own, by `makibad`, kept out of the folder spec/events/ as `pr_closed` is: `pr_read` (`repo`, `pr`, `task_id`, `head_oid`, `title`, `merge_state`: the class of section 5.6, `merge_state_status`: `mergeStateStatus` as read, `is_draft`), what an open read of a followed pull request saw (Issue 405, section 5.6). `makiba status` reads it (`pull_requests[]`); nothing of `makibad` reads it back.
