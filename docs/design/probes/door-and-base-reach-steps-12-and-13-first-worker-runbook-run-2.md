| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| `door-and-base-reach` (steps 12 and 13, first-worker runbook run 2) | 2026-11-21 (02:34Z) | 0.1.21 | 2.1.330 (Claude Code) | PARTIAL PASS (`PROBE_STEPS="12 13"`; 0 failing cases) | Default mode, right after the shell-mode row: `read-tool` PASS and `edit-tool` PASS, both refused by a permission rule (`File is in a directory that is denied by your permission settings.`). Steps 1 to 11 and 14 not run (NOT-RUN). Script commit f190fb8, `makiba` built from f190fb8 |
