| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| P1 (rerun, M4-2) | 2026-11-19 | 0.1.21 | 2.1.328 | PASS (11 of 11 base and person-key cases) | with the settings `makibad` wrote; `hc ls` and the base socket not reached (socket creation refused, EPERM), base-folder decoys hidden, moved person key and `state.db` refused, no key or token in `/proc`, double fork refused, unsandboxed run stayed inside, Read and Edit tools refused by a rule. Script and `makiba` commit 4f95687 (section 2, P1) |
