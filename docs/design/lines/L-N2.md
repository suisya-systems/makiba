| Line | In paddock | Held in makiba by |
| --- | --- | --- |
| L-N2 A worker cannot reach the base's API at all. | No base command, the sandbox denies its socket and folders, no base variable in the environment. | `hook deny-base`, `roles/worker/settings.json: Bash(hc:*)`, `roles/worker/settings.json: hook deny-base`, `tests/base_denied.rs::the_hook_refuses_the_command_bare_by_path_and_behind_env_and_passes_a_mention`, `tests/launch.rs::a_launched_worker_has_its_tags_no_key_in_its_environment_and_its_token_in_its_arguments` |
