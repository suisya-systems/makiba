//! The door's two entrances: the person's Unix socket and the agents' MCP server on the port.

use super::*;

// ---- the entrances ----------------------------------------------------------------------------

/// Where the door listens (spec section 2).
pub struct Config {
    /// `None` with `MAKIBA_DOOR=none`: no socket is opened.
    pub socket: Option<PathBuf>,
    pub port: u16,
    pub person_key: PathBuf,
    /// `MAKIBA_LAUNCH_AGENT`: the agent module of the launches `dispatch` makes.
    pub agent: String,
}

/// The test seam of `dispatch` (spec section 2): `claude_code` unless the variable names `fake`.
pub const LAUNCH_AGENT_ENV: &str = "MAKIBA_LAUNCH_AGENT";

impl Config {
    pub fn from_env() -> Result<Config, String> {
        Ok(Config {
            socket: if crate::cli::door_off() {
                None
            } else {
                Some(crate::cli::door_path().ok_or(
                    "neither MAKIBA_DOOR nor XDG_RUNTIME_DIR is set: no place for the door",
                )?)
            },
            port: crate::cli::port()?,
            person_key: crate::cli::person_key_path(),
            agent: match std::env::var(LAUNCH_AGENT_ENV)
                .ok()
                .filter(|v| !v.is_empty())
            {
                None => "claude_code".into(),
                Some(a) if ["claude_code", "fake"].contains(&a.as_str()) => a,
                Some(a) => {
                    return Err(format!(
                        "{LAUNCH_AGENT_ENV} is claude_code or fake, not {a:?}"
                    ));
                }
            },
        })
    }
}

/// A door that listens. Dropping it removes the socket file; the listening threads end with the
/// process.
pub struct Running {
    pub socket: Option<PathBuf>,
    pub addr: SocketAddr,
    /// The endpoint file published at the socket's path with the test transport on (Issue 944).
    pub endpoint: Option<Published>,
    /// The started door's entries to reopen (Issue 629), for the tick.
    pub reopens: Reopens,
    /// The rounds the started door runs (Issue 2829), for makibad's own door.
    pub rounds: super::Rounds,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
        if let Some(endpoint) = &self.endpoint {
            endpoint.remove();
        }
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Bind the socket. A file already there is removed only when it is a socket of this user that
/// nothing answers on; anything else stops the start.
fn bind_socket(path: &Path) -> Result<UnixListener, String> {
    let shown = path.display();
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.file_type().is_socket() || m.uid() != euid() {
                return Err(format!("{shown} exists and is not this user's socket"));
            }
            match UnixStream::connect(path) {
                Ok(_) => return Err(format!("something already answers on {shown}")),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)
                        .map_err(|e| format!("cannot remove the stale {shown}: {e}"))?;
                }
                Err(e) => return Err(format!("cannot tell whether {shown} is in use: {e}")),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot look at {shown}: {e}")),
    }
    let l = UnixListener::bind(path).map_err(|e| format!("cannot bind {shown}: {e}"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod {shown}: {e}"))?;
    Ok(l)
}

/// Start both entrances, after the person key exists (spec section 2).
pub fn start(cfg: &Config, db: &Path, base: Arc<dyn Base>, hub: Hub) -> Result<Running, String> {
    let w = StateWriter::open(db).map_err(|e| format!("cannot open {}: {e}", db.display()))?;
    super::person_key::ensure(&w, &cfg.person_key)?;
    let tcp = TcpListener::bind(("127.0.0.1", cfg.port))
        .map_err(|e| format!("cannot listen on 127.0.0.1:{}: {e}", cfg.port))?;
    let addr = tcp.local_addr().map_err(|e| e.to_string())?;
    // With `MAKIBA_PORT=0` the system chose the port: say which, so a test reads it from here
    // instead of choosing one that another process may take first (Issue 1174).
    eprintln!("makibad: the agents' door listens on {addr}");
    let (mut unix, mut test) = (None, None);
    match &cfg.socket {
        Some(path) if transport::test_endpoints_on() => test = Some(transport::listen(path)?),
        Some(path) => unix = Some(bind_socket(path)?),
        None => eprintln!("makibad: MAKIBA_DOOR=none: the door's socket is off"),
    }
    let door = Arc::new(Door::new(w, base, cfg.agent.clone()));
    let running = Running {
        socket: cfg.socket.clone().filter(|_| test.is_none()),
        addr,
        endpoint: test.as_ref().map(transport::Listener::published),
        reopens: door.reopens(),
        rounds: door.rounds(),
    };
    let d = Arc::clone(&door);
    if let Some(unix) = unix {
        std::thread::spawn(move || {
            for s in unix.incoming().flatten() {
                let d = Arc::clone(&d);
                std::thread::spawn(move || serve_socket(&d, s.into()));
            }
        });
    }
    if let Some(test) = test {
        let d = Arc::clone(&door);
        std::thread::spawn(move || test.serve(move |s| serve_socket(&d, s)));
    }
    std::thread::spawn(move || {
        for s in tcp.incoming().flatten() {
            let (d, hub) = (Arc::clone(&door), hub.clone());
            std::thread::spawn(move || serve_http(&d, &hub, s));
        }
    });
    Ok(running)
}

/// The person's socket: refuse another user id before reading, then one line in, one out. A test
/// endpoint's connection (Issue 944) has no user id to check: it reaches here only after its
/// client proved the endpoint file's token (Issue 968, `transport::Listener::serve`), which only
/// a reader of that 0600 file can; the key check of `handle` remains.
fn serve_socket(door: &Door, mut s: Stream) {
    if matches!(s, Stream::Unix(_)) && s.peer_uid() != Some(euid()) {
        return;
    }
    let _ = s.set_read_timeout(Some(IO_LIMIT));
    let _ = s.set_write_timeout(Some(IO_LIMIT));
    let mut buf = Vec::new();
    let read = BufReader::new(&s)
        .take(LINE_MAX as u64 + 1)
        .read_until(b'\n', &mut buf);
    let r = match read {
        Err(e) => Err(usage(format!("cannot read the request: {e}"))),
        Ok(_) if buf.len() > LINE_MAX => Err(usage("the request is longer than 1 MiB")),
        Ok(_) => match serde_json::from_slice::<Value>(&buf) {
            Err(e) => Err(usage(format!("the request is not JSON: {e}"))),
            Ok(req) if req["v"] != json!(1) => Err(usage("the request's v is not 1")),
            Ok(req) => door.handle(
                req["key"].as_str(),
                req["verb"].as_str().unwrap_or_default(),
                req.get("args").cloned().unwrap_or_else(|| json!({})),
                req["idem"].as_str(),
                false,
            ),
        },
    };
    // Issue 340: the build makibad runs, so that a client of another build can say so.
    let mut answer = line(&r);
    if let Some(build) = super::exe::running_digest() {
        answer["build"] = build.into();
    }
    let _ = writeln!(s, "{answer}");
}

/// Does the connection ask for the channel path? Looks at its first bytes without taking them.
fn asks_channel(s: &TcpStream) -> bool {
    let want = format!("GET {} ", crate::channel::PATH);
    let want = want.as_bytes();
    let mut b = [0u8; 64];
    let until = Instant::now() + IO_LIMIT;
    loop {
        let n = match s.peek(&mut b) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        if n >= want.len() || !want.starts_with(&b[..n]) {
            return b[..n].starts_with(want);
        }
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn respond(s: &mut TcpStream, status: &str, body: &str) {
    let kind = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\n{kind}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The agents' entrance: one HTTP request per connection, `POST /mcp` with one JSON-RPC message.
fn serve_http(door: &Door, hub: &Hub, mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(IO_LIMIT));
    let _ = s.set_write_timeout(Some(IO_LIMIT));
    if asks_channel(&s) {
        hub.serve(s);
        return;
    }
    let Ok((mut buf, n)) = crate::channel::read_head(&mut s) else {
        return;
    };
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    if !matches!(req.parse(&buf[..n]), Ok(httparse::Status::Complete(_))) {
        return respond(&mut s, "400 Bad Request", "");
    }
    if req.path != Some(MCP_PATH) {
        return respond(&mut s, "404 Not Found", "");
    }
    if req.method != Some("POST") {
        return respond(&mut s, "405 Method Not Allowed", "");
    }
    let header = |name: &str| {
        req.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| std::str::from_utf8(h.value).ok())
    };
    let Some(len) = header("content-length").and_then(|v| v.trim().parse::<usize>().ok()) else {
        return respond(&mut s, "411 Length Required", "");
    };
    if len > LINE_MAX {
        return respond(&mut s, "413 Content Too Large", "");
    }
    let token = header("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    let mut body = buf.split_off(n);
    while body.len() < len {
        let mut chunk = [0u8; 8192];
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(k) => body.extend_from_slice(&chunk[..k]),
        }
    }
    body.truncate(len);
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        let e = rpc_error(&Value::Null, -32700, "parse error");
        return respond(&mut s, "200 OK", &e.to_string());
    };
    let Some(id) = msg.get("id").cloned() else {
        // A notification or a response: nothing to answer.
        return respond(&mut s, "202 Accepted", "");
    };
    let answer = mcp(door, token.as_deref(), &id, &msg);
    respond(&mut s, "200 OK", &answer.to_string());
}

fn mcp(door: &Door, token: Option<&str>, id: &Value, msg: &Value) -> Value {
    let method = msg["method"].as_str().unwrap_or_default();
    let params = &msg["params"];
    let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    if method == "tools/call" {
        let name = params["name"].as_str().unwrap_or_default();
        let mut args = params["arguments"].as_object().cloned().unwrap_or_default();
        let idem = args
            .remove("idem")
            .and_then(|v| v.as_str().map(str::to_string));
        let r = door.handle(token, name, Value::Object(args), idem.as_deref(), true);
        let (text, is_error) = match &r {
            Ok(v) => (v.to_string(), false),
            Err(e) => (error_json(e).to_string(), true),
        };
        return ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}));
    }
    let Some((_, role)) = door.caller(token) else {
        return rpc_error(id, -32001, "denied: no valid token");
    };
    match method {
        "initialize" => {
            let want = params["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOLS
                .iter()
                .find(|p| **p == want)
                .unwrap_or(&PROTOCOLS[0]);
            ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "makiba", "version": env!("CARGO_PKG_VERSION")},
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => {
            let tools: Vec<Value> = tools_of(role).into_iter().map(tool).collect();
            ok(json!({"tools": tools}))
        }
        _ => rpc_error(id, -32601, "method not found"),
    }
}
