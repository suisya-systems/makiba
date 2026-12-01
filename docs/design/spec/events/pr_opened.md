| Kind | Written when | Payload |
| --- | --- | --- |
| `pr_opened` / `fix_pushed` | `makiba pr` | `repo`, `pr`, `head_oid`; `fix_pushed` also `base_merge` `true` when the head is a merge commit of the base onto the head recorded before (Issues 358, 1194) |
