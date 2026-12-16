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
  tool). The Inspector calls only a tool the server listed: for this one it answers
  `tool_not_found` itself and exits 5, and the call never reaches the door. So the same call is
  also sent straight to the door, which must answer `isError` and record one more `denied` row for
  that caller and verb.

The channel (`makiba channel`, MCP on standard input and output) is started by the Inspector: it
lists no tools, so the Inspector refuses a call by itself (`tool_not_found`, exit 5); the same call
sent straight to the channel is answered with the JSON-RPC error -32601.

### The Conformance suite

`conformance server` runs against the door at the protocol versions 2025-06-18 and 2025-03-26 with
the scenarios `server-initialize`, `ping` and `tools-list`. In 0.1.16 these scenarios are tagged
for 2025-06-18 and 2025-11-25; asked for 2025-03-26 they still run their checks against the door.
A scenario that does not apply to the asked version is skipped with exit 0, so the test counts a
pass only from the suite's own line `Passed: n/n, 0 failed` with n above 0. The suite sends no
`Authorization` header and the door refuses `initialize` without a key, so the test puts a
forwarder in front of the door that adds the secretary's key; the door itself is unchanged.

## What is left out, and why

- Protocol version 2024-11-05: the door answers it, but the Conformance suite has no such version.
  The Inspector is not pinned to a version either; it negotiates as a client does.
- Conformance at 2025-11-25, 2026-07-28 and draft: the door does not claim them.
- The other server scenarios of `conformance list --server` (0.1.16): the `tools-call-*` scenarios
  call the reference server's own test tools; `resources-*` and `prompts-*` need capabilities the
  door does not claim, as do `logging-set-level` and `completion-complete`; `json-schema-2020-12`,
  the `elicitation-*`, `server-sse-*` and `dns-rebinding-protection` scenarios are of 2025-11-25
  only, which the door does not claim.
- The channel under the Conformance suite: the suite's server mode takes a URL, and the channel
  speaks only on standard input and output.

## Versions and time

Both tools are pinned; a new version comes in by a change of `package.json` and the lockfile.
`node_modules/` of tests/mcp-official is ignored by git.

A local run needs Node `>= 24.22.1` (or `>= 22.23.4` on 22): the `engines` field of
`@modelcontextprotocol/inspector` 2.19.0 asks for `^22.23.4 || ^24.22.1 || >=26.12.1`, and npm
warns `EBADENGINE` on an older Node. CI's `setup-node` with `"24"` takes the newest 24.x. From the
repository's root: `(cd tests/mcp-official && npm ci)`, then
`MAKIBA_MCP_TOOLS=$PWD/tests/mcp-official cargo nextest run --run-ignored all --test mcp_official_2295`.

The
job runs beside the other jobs; its own time (a Node install, `npm ci` and one test build) is
stated in the pull request that added it.
