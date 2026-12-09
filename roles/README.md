# Role files

Each role has its rules (`rules.md`) and its settings (`settings.json`). The binary carries them (`src/agents/mod.rs`): `makibad` writes the rules under `$MAKIBA_SHARE_DIR/roles/`, and a launch's settings file is the role's `settings.json` with the task's denies and write surface added.

The settings deny the base's command and folders and the key files, and run everything in the sandbox, because the base has no permission boundary of its own and the person key is all that separates the person's verbs from an agent's. They are static, so they name these at their default places; what an environment variable moves, and the base's socket folder, are denied by the settings written at launch.

They name the hooks of the binary (`makiba hook <name>`); each hook's module under `src/hooks/` says what it refuses. What holds each line the organization keeps is in [src/lines.rs](../src/lines.rs).

A pull request that makes a mechanism of a rule written in these files or in `skills/` removes that rule's text in the same pull request (Issue 1634).
