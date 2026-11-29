| Verb | Arguments | Does | Tool for agents |
| --- | --- | --- | --- |
| `renew` | `--handover-file <f>` | The secretary asks to be replaced. The handover (not empty, at most 32 KiB, else `usage`) is stored in the command's row, which is `accepted`; `conflict` while another renewal is under way. `makibad` then waits for the secretary to be `idle` or `done`, ends it, revokes its key and launches a fresh secretary that resumes from it (section 5.3). | `renew`, the handover as the argument `handover` |
