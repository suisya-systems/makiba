| Kind | Written when | Payload |
| --- | --- | --- |
| `pr_opened` / `fix_pushed` | `makiba pr` | `repo`, `pr`, `head_oid`; `fix_pushed` also `base_merge` `true` when the head is a clean merge of the base onto the head recorded before (Issue 358) |
