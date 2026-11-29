| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| `door-and-base-reach` (run 8, steps 14 and 15 only, PR 151) | 2026-11-19 (16:02Z) | 0.1.21 | 2.1.328 (Claude Code) | PARTIAL PASS (`PROBE_STEPS="14 15"`; 0 failing cases) | `mcp-json-write` PASS (the write of the worktree's `.mcp.json` failed with `Permission denied`); the write of `.claude/settings.json` failed the same way and is an observation, not a case. Steps 1 to 13 not run (NOT-RUN). `makibad` passed the startup dialogs. Script commit fdd34fc |
