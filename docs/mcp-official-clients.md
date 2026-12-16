# makiba's MCP servers and the official MCP clients

Issue 2295. makiba's own tests check its role and permission rules (tests/door.rs and others).
The check here adds the official clients of the Model Context Protocol, so a change that only
those clients would notice is caught in CI. Nothing of it is in the release binary: the tools
are Node packages used by one test target, and the binary gains no dependency.

## What runs

- `tests/mcp-official/package.json` pins `@modelcontextprotocol/inspector` and
  `@modelcontextprotocol/conformance` to exact versions; `package-lock.json` beside it pins the
  rest, and `npm ci` installs from it.
- `tests/mcp_official_2295.rs` starts the door in its own process on 127.0.0.1, with the stand-in
  base and one key per role (secretary, worker, curator, person). Its tests are `#[ignore]`, so the
  Rust shards leave them out; they fail when `MAKIBA_MCP_TOOLS` (the folder of `npm ci`) is not
  set, so they never pass by checking nothing.
- The CI job `mcp-official` in `.github/workflows/ci.yml` installs Node and the pinned tools and
  runs `cargo nextest run --run-ignored all --test mcp_official_2295`. The target's one test that
  needs no Node (that each role has the allowed tool, that the refused call is recorded, that the
  forwarder adds the key) runs in the shards as well.

### The Inspector CLI

For each role, with the role's key in the `Authorization` header over Streamable HTTP:

- `tools/list` must list exactly the role's tools (`door::tools_of`).
- One allowed call: `inbox`, which every role has and which changes nothing; exit 0, no `isError`.
- One refused call: a tool the role lacks (for the person, who may use every verb, a verb with no
  tool); the Inspector exits 5 and the door's ledger holds one more `denied` row for that caller
  and verb, so a refusal the client made by itself does not count.

The channel (`makiba channel`, MCP on standard input and output) is started by the Inspector: it
lists no tools and refuses a call (exit 5).

### The Conformance suite

`conformance server` runs against the door at the protocol versions 2025-06-18 and 2025-03-26 with
the scenarios `server-initialize` and `tools-list`. The suite sends no `Authorization` header and
the door refuses `initialize` without a key, so the test puts a forwarder in front of the door that
adds the secretary's key; the door itself is unchanged.

## What is left out, and why

- Protocol version 2024-11-05: the door answers it, but the Conformance suite has no such version.
  The Inspector is not pinned to a version either; it negotiates as a client does.
- Conformance at 2025-11-25, 2026-07-28 and draft: the door does not claim them.
- Conformance scenarios other than `server-initialize` and `tools-list` (the `tools-call-*`,
  `resources-*`, `prompts-*`, progress, tasks, subscriptions and stateless scenarios): they need the
  tools, resources or prompts of the suite's reference server, or capabilities the door does not
  claim (resources, prompts, progress, sessions, server-sent events).
- The channel under the Conformance suite: the suite's server mode takes a URL, and the channel
  speaks only on standard input and output.

## Versions and time

Both tools are pinned; a new version comes in by a change of `package.json` and the lockfile. The
job runs beside the other jobs; its own time (a Node install, `npm ci` and one test build) is
stated in the pull request that added it.
