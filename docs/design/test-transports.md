# How a worker runs the tests that use a stand-in core or door (Issue 623)

Decision note for Issue 623. Goal clause G9: it runs its own development.

Status: decided. The owner chose option (d1) on 2026-11-29: in tests, the stand-in core and the door listen on loopback TCP; the tests of the Unix-socket path itself run in CI only. The worker's sandbox, its settings and docs/design/lines.md are not touched. Build Issues follow (section 6).

Design review: one round (reader codex, 2026-11-30): 1 blocker, 3 majors, 0 minors. Each is answered in this note: the door check of B1 uses a verb that goes through the door (section 6), tests/up_older_server_started.rs is on the Unix list (section 4), the CI-only selection has a mechanism (section 4.1), and the endpoint file's publication has rules (section 3.1.1).

Diff review (2026-11-30): round 1 (codex) found 1 major and 2 minors, answered by the lock of section 3.1.1, the cleanup at stop and the B1 and B3 cases; round 2 (a fresh session) found 6 minors, answered by the endpoint's token, the temporary file's name, removal under the lock, the separate state folder of B1's second start and B3's bounds.

## 1. The question

In Claude Code's Linux sandbox, `socket(AF_UNIX, ...)` fails with EPERM before any path is used (seccomp; Issue 623's body). About 83 tests open a Unix socket for a stand-in core or the door, so a worker cannot run them in its worktree; it compares failing sets with the base, and a declared test that needs a stand-in core cannot be seen green before its test commit (#573, #579).

Measured again in a worker's sandbox on origin/main 181ff4b (2026-11-30), in one command: `socket(AF_UNIX)` gives `[Errno 1] Operation not permitted`; `socketpair(AF_UNIX)` round-trips a byte; a loopback TCP listener on `127.0.0.1:0` accepts a connection from the same command and round-trips data. Each sandboxed command has a network namespace of its own, so a listener and its client must live in one command; a `cargo nextest run` and every process it starts are one command.

## 2. The decision

**(d1): a second transport for tests only, loopback TCP, behind an endpoint file at the socket's path.** The socket paths, the folders and every rule about them stay as they are; what changes is only how a connection to such a path is made when the test transport is on.

Loopback TCP is chosen over a socketpair: most of these tests start the real `makiba` binary, which finds the core and the door by path, and a socketpair would need a descriptor passed down to every child. A socketpair stays an option for an in-process test that holds both ends; it needs no seam.

## 3. The seam

### 3.1 The endpoint file

When the test transport is on, the place of a socket may hold a regular file instead, the endpoint file, of one line:

```
makiba-test-endpoint tcp 127.0.0.1:<port> <token>
```

`<token>` is 32 random hex digits the listener chose. It never crosses a connection: every connection opens with a mutual challenge over it (section 3.1.2), and a listener judging staleness (section 3.1.1) asks the port to prove it, so a port reused by another listener is not taken for the endpoint's own.

Only `127.0.0.1` and `[::1]` are read; any other address, or any other content, makes the file not an endpoint, and the connection is attempted as today (and fails, since the file is not a socket). A reader opens the path without following a symbolic link and takes it as an endpoint only when it is a regular file of the process's own user id with mode 0600.

### 3.1.1 Writing it: the same rules as the door's socket

The side that listens (`transport::listen`, used by the door and by the test stand-ins) binds `127.0.0.1:0` first, then publishes the file. What is already at the path decides, as `bind_socket` decides for a socket today:

- nothing there: publish;
- an endpoint file of this user whose port answers: refuse ("something already answers on <path>"), as for a live socket;
- an endpoint file of this user whose port refuses, or answers with another token: it is stale; replace it;
- an endpoint file whose port gives any other connect error (a timeout, for one): refuse ("cannot tell whether <path> is in use"), as `bind_socket` does;
- anything else (a symbolic link, a file of another user, a file that is not an endpoint, a socket, a folder): refuse ("<path> exists and is not this user's endpoint").

A Unix bind refuses a second binder by itself; a file does not, so the check and the publication are serialized: the listener takes an exclusive `flock` on a lock file beside the path (`<path>.lock`, created 0600 without following links) and holds it from the check above until the publication is done. Of two listeners started at once, the second sees the first's live endpoint and is refused. Under the lock, publication is atomic: the line is written to a new file beside the path, named `<path>.<pid>.<random>.tmp` (created exclusively, 0600, not following links; it does not end in `.sock`, so `sessions_in` does not list it, and it is removed when the publication fails) and renamed over the path, so a reader sees either no file or a whole one, and a rename replaces a stale file instead of writing through it.

Cleanup follows the socket's: `Running::drop` (src/daemon/door.rs) removes the socket at an orderly stop, and removes the endpoint file the same way, under the same `<path>.lock`, only when the file still names its own port and token. `Running` gains a field for that endpoint (its `addr` is the HTTP entrance's address). A door that is killed leaves the file; the next start finds it stale and replaces it. Each of these cases is a case of B1's declared test (section 6).

### 3.1.2 The challenge (Issue 968)

Every connection to an endpoint, by `transport::connect` and by `Listener::serve`'s screen, opens with three lines of fixed length before any byte of its own protocol, all within one deadline of 2 s on each side (the time left is set before every partial read and write):

1. the client: `makiba-test-endpoint-probe <nonce>`, 32 random hex digits;
2. the listener: `makiba-test-endpoint <proof>`, the first 16 bytes, in hex, of SHA-256 of `makiba-test-endpoint server <token> <nonce>`;
3. the client, only when that proof holds for the token of the file it read: `makiba-test-endpoint-proof <proof>`, the same with `client` for `server`.

A client whose listener's proof does not hold fails with "the endpoint at <path> did not prove its token" and has sent nothing but line 1, so no key reaches a port another user took after a door was killed. The listener hands a connection on only when line 3 holds, so only a process that read the 0600 endpoint file is served: this stands in for the socket's user id check (section 3.4). The staleness probe is lines 1 and 2: live when the proof holds, stale when the port refuses or proves another token, unclear otherwise.

The listener sends no nonce of its own, so a recorded line 3 would be accepted again for the same nonce; recording one means reading another process's loopback traffic, which needs root, and root reads the file anyway.

### 3.2 When it is on

Only when the process says so: the variable `MAKIBA_TEST_TRANSPORT=tcp` for a process that is started (the `makiba` binary, makibad, the fake agent), and `makiba::transport::allow_test_endpoints()` for a test that calls the library in its own process. Without either, the code reads no endpoint file and behaves exactly as today: a socket path is connected as a Unix socket and nothing else. The variable is read once at the first connection.

A test harness that starts the binary sets the variable on the command; it is not set by `.cargo/config.toml`, so `cargo run` and an installed binary do not carry it.

### 3.3 The places that change

The connections that today go through `UnixStream::connect` or `UnixListener::bind`, read on origin/main 181ff4b:

1. `src/base/herdr.rs`, `Herdr::call`: one request per connection to the core.
2. `src/base/herdr/events.rs`, `subscribe`: the event stream of the core.
3. `src/base/upgrade.rs`, `nothing_listens`: an absent file stays NotFound, a refused port is ConnectionRefused, as for a socket.
4. `src/up.rs`, the session probe of `base_agents_that_may_read`.
5. `src/cli.rs`, the door call of the person's command.
6. `src/daemon/door.rs`, `bind_socket` and the socket's accept loop: with the transport on, the door binds `127.0.0.1:0`, writes the endpoint file at its socket path, and serves the same line protocol on it.
7. `src/base/herdr.rs`, `server_process` (`SO_PEERCRED`): a TCP endpoint has no peer credentials, so it answers `None`, as on a system other than Linux.

One module, `src/transport.rs`, holds the endpoint file's reading and writing, a `connect(path)` that returns a stream of either kind with the same read and write timeouts, and a `listen(path)` for the door. Each place above calls it instead of `UnixStream` directly; the protocol code over the stream does not change.

### 3.4 The door's person entrance on TCP

The door's socket refuses another user id before it reads (`peer_uid`, by `SO_PEERCRED`); on TCP there is no such check. In its place, a connection reaches the door only after its client proved the endpoint file's token (section 3.1.2), which only a reader of that 0600 file can, and every request is still judged by its key (`Door::handle`: no valid key is refused). Without the transport, nothing changes.

## 4. Which tests stay on Unix sockets (CI only)

The tests whose subject is the Unix transport itself keep it, and run in CI only:

- the door's bind rules (a stale socket removed, a foreign file or another user's socket refused) and its peer user id refusal, wherever they are tested;
- a stale socket file of the core (for one, tests/base_connect.rs's test of a socket bound once with nobody listening);
- the peer pid of the core's socket (`server_process`), on which `makiba up`'s vouching for a socket that did not answer hello rests (src/up.rs, `base::socket_server_pid`), wherever a test reaches it (tests/up_approval_key_sessions.rs and tests/up_approval_key_not_sessions.rs are the first to read);
- the server's executable read through the peer pid (`server_process`'s `/proc/<pid>/exe`): tests/up_older_server_started.rs's refusals name it, and its stand-in start script waits for a socket with `[ -S ... ]`;
- the real base (tests/real_base_wire.rs and every `MAKIBA_TEST_REAL_BASE=1` run): the real core listens only on a Unix socket.

Every other stand-in core and stand-in door moves to the seam. The rule is: a test stays on Unix only when it would no longer test what it names on TCP. It is judged per test, not per file: B2 classifies each test of a file that opens a Unix socket, and splits a file whose tests fall on both sides.

### 4.1 How "CI only" is selected

Every test that stays on Unix lives in a module named `unix_socket` of its test file, so its nextest name begins `unix_socket::`. `.config/nextest.toml` gains a profile `worker` with `default-filter = "not test(/^unix_socket::/)"`; the default profile, which CI's tests job runs, is unchanged and still runs every test. A worker runs its targets with `--profile worker`; the brief's check command changes accordingly (the secretary's brief, not this repository). No file under `.github/` changes. B2 builds the profile and moves the tests into the modules; its declared test checks both sets (section 6).

A Unix-only test checks the length of the socket path it makes and fails with a message naming the path and its length when it is over `sun_path`'s 107 bytes, instead of an opaque bind error. The test harness root of such a test is kept short (`$TMPDIR/m/<n>`). On TCP the endpoint file has no length limit, so the limit of Issue 623's body (a launch TMPDIR of about 56 bytes, a socket path of about 112) does not reach the tests that move.

## 5. Residual reach

- The worker's sandbox is unchanged: no `allowAllUnixSockets`, no new read or write surface, no line of docs/design/lines.md touched. The tests at tests/task_settings_shape.rs and tests/secretary_surface.rs that pin closed sockets stand.
- Production code gains a second transport. It is off unless the process turns it on (section 3.2). An agent that sets the variable affects only the processes it starts itself, which reach only loopback endpoints named by files it can write; the person's makibad and the person's command are not started with it.
- An endpoint file left at a real socket's place by a test does not redirect a process without the transport on: such a process connects to it as a Unix socket and fails, as for any non-socket file. No endpoint file is written outside a test's own folder, because only a process with the transport on writes one, at the path it was given.
- With the transport on, the door's person entrance has no user id check; the challenge over the 0600 endpoint file stands in for it, and the key check remains (sections 3.1.2 and 3.4).
- The Unix-only tests of section 4 are seen only in CI. A worker changing those paths still compares with the base, as today.

## 6. Build Issues

Each with a declared test of its own, in a new test file.

- **B1. The transport seam** (`src/transport.rs` and the seven places of section 3.3). Declared test: a new `tests/test_transport.rs` that, in one process: (1) puts a stand-in core on loopback TCP behind an endpoint file at a session's socket path, sets `MAKIBA_TEST_TRANSPORT=tcp` on the `makiba` binary and sees a command reach it (the stand-in counts the `hello`); (2) starts makibad with the variable and runs, with the variable and the person key, a person verb that src/main.rs routes to `makiba::cli::main` and so through the door (for one, `makiba pending`'s listing; not `status`, `events`, `up`, `down`, `base`, `holder-cost`, `screen`, `approval-key` or `restart`, which src/main.rs:36-58 routes elsewhere), and sees the door answer it and record the call; (3) without the variable, the same endpoint file gets 0 connections and the command reports the base unreachable; (4) an endpoint file naming a non-loopback address, a symbolic link to an endpoint file, and an endpoint file of mode other than 0600 are not followed; (5) the publication cases of section 3.1.1: a second door start over a live endpoint is refused and the first endpoint's file is unchanged; two listeners started at once on one path, exactly one succeeds and the file names its port; a stale endpoint is replaced; a symbolic link or a foreign file at the path is refused and left as it was; an orderly stop of the door removes its endpoint file, a stop leaves a file that names another port or token, and a killed door's file is replaced at the next start. A second door start is a makibad of its own state folder with the same `MAKIBA_DOOR` path, since two on one state folder stop at `take_lock` (src/daemon/mod.rs) before the door starts. It fails before the seam (no endpoint is read or written) and passes after, in a worker's worktree as in CI.
- **B2. The stand-ins move to the seam, and the worker profile.** A helper in tests/common binds a stand-in through `transport::listen`, and the stand-in targets use it; the tests of section 4 move into `unix_socket` modules; `.config/nextest.toml` gains the `worker` profile (section 4.1). Declared test, a new target: (1) a static check that every call of `UnixListener::bind` or `UnixStream::connect` in tests/ is inside a `unix_socket` module; (2) `cargo nextest list --profile worker` lists no test named `unix_socket::`, and the default profile lists every one of them. It fails before the move and passes after. The worker shows, in its report, `cargo nextest run --profile worker --test door` passing in its worktree under today's settings (Issue 623's definition of done for (d1)).
- **B3. The length of a Unix-only socket path.** The helper of section 4 for the Unix-only tests, with the short root. Declared test: a socket path of 108 bytes given to the helper fails with the message that names the path and its length, and one of 107 bytes is accepted; under a TMPDIR of 56 bytes, the socket path the helper makes for a stand-in core's session (the short root, `herdr-core/`, the session's name, `.sock`) is at most 107 bytes for the longest session name and root number the helper accepts: the root is the runtime folder itself, the helper refuses a session name over 24 bytes and an `<n>` over 9999, so 56 + `/m/9999` (7) + `/herdr-core/` (12) + 24 + `.sock` (5) = 104 bytes. The test uses those largest values.
