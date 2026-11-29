| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| P8 (0.1.22 pin move) | 2026-11-23 | 0.1.22 | not used | skipped: the 0.1.22 changelog adds only the `--doc` filter of `hc events`; unfiltered subscriptions and terminal filters keep their behaviour (release notes, #273) | makiba's one subscription (`src/base/herdr/events.rs`) sends `events.subscribe` with empty params and drops `doc` notices |
