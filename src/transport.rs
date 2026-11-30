//! The transport of the base's and the door's sockets (Issue 944, docs/design/test-transports.md,
//! B1). Every connection to a socket path goes through `connect`, and the door's socket through
//! `listen` when the test transport is on.
//!
//! The test transport is off unless the process turns it on: `MAKIBA_TEST_TRANSPORT=tcp`, read
//! once, or `allow_test_endpoints()`. Off, `connect` is `UnixStream::connect`, as before. On, the
//! place of a socket may hold an endpoint file instead, one line
//! `makiba-test-endpoint tcp 127.0.0.1:<port> <token>`, and `connect` reaches that loopback port.
//!
//! `listen` publishes such a file under `<path>.lock` with the rules the door's socket has: a live
//! endpoint refuses the start, a stale one is replaced, anything else at the path refuses. Whether
//! an endpoint is live is asked of its port (the token probe): one deadline of `DEADLINE` for the
//! whole exchange, at most `ANSWER_MAX` bytes read; the file is replaced only when the port refuses
//! or answers with another endpoint's token, and every unclear answer refuses the start.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The variable that turns the test transport on in a process that is started.
pub const ENV: &str = "MAKIBA_TEST_TRANSPORT";
/// The whole token probe (connect, write, read), and the screen of a connection for it.
pub const DEADLINE: Duration = Duration::from_secs(2);
/// The longest answer to the probe that is read.
pub const ANSWER_MAX: usize = 64;
/// The probe's request line, without its `\n`.
pub const PROBE: &str = "makiba-test-endpoint-probe";
/// The first word of an endpoint file and of the probe's answer.
const MAGIC: &str = "makiba-test-endpoint";
/// The longest endpoint file that is read.
const FILE_MAX: u64 = 128;

static ALLOWED: AtomicBool = AtomicBool::new(false);
static FROM_ENV: OnceLock<bool> = OnceLock::new();

/// Turn the test transport on in this process (a test that calls the library in-process).
pub fn allow_test_endpoints() {
    ALLOWED.store(true, Ordering::SeqCst);
}

/// Whether this process reads and writes endpoint files.
pub fn test_endpoints_on() -> bool {
    ALLOWED.load(Ordering::SeqCst)
        || *FROM_ENV.get_or_init(|| std::env::var(ENV).as_deref() == Ok("tcp"))
}

/// A connection of either transport.
#[derive(Debug)]
pub enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    pub fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_read_timeout(d),
            Stream::Tcp(s) => s.set_read_timeout(d),
        }
    }

    pub fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_write_timeout(d),
            Stream::Tcp(s) => s.set_write_timeout(d),
        }
    }

    /// The peer's user id: a Unix socket's credentials; a TCP connection has none.
    pub fn peer_uid(&self) -> Option<u32> {
        match self {
            Stream::Unix(s) => unix_peer_uid(s),
            Stream::Tcp(_) => None,
        }
    }
}

impl From<UnixStream> for Stream {
    fn from(s: UnixStream) -> Stream {
        Stream::Unix(s)
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match *self {
            Stream::Unix(s) => (&*s).read(buf),
            Stream::Tcp(s) => (&*s).read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

impl Write for &Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match *self {
            Stream::Unix(s) => (&*s).write(buf),
            Stream::Tcp(s) => (&*s).write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match *self {
            Stream::Unix(s) => (&*s).flush(),
            Stream::Tcp(s) => (&*s).flush(),
        }
    }
}

#[cfg(target_os = "linux")]
fn unix_peer_uid(s: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the buffer is a ucred of the length given, owned by this frame.
    let rc = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0).then_some(cred.uid)
}

#[cfg(not(target_os = "linux"))]
fn unix_peer_uid(s: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: both out-parameters are owned by this frame.
    let rc = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) };
    (rc == 0).then_some(uid)
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// What an endpoint file names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub addr: SocketAddr,
    pub token: String,
}

fn is_token(t: &str) -> bool {
    t.len() == 32 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_endpoint(text: &str) -> Option<Endpoint> {
    let line = text.strip_suffix('\n').unwrap_or(text);
    let mut words = line.split(' ');
    let (magic, kind, addr, token) = (words.next()?, words.next()?, words.next()?, words.next()?);
    if words.next().is_some() || magic != MAGIC || kind != "tcp" || !is_token(token) {
        return None;
    }
    let addr: SocketAddr = addr.parse().ok()?;
    let loopback = matches!(addr.ip(), IpAddr::V4(ip) if ip == Ipv4Addr::LOCALHOST)
        || matches!(addr.ip(), IpAddr::V6(ip) if ip == Ipv6Addr::LOCALHOST);
    (loopback && addr.port() != 0).then(|| Endpoint {
        addr,
        token: token.into(),
    })
}

/// The endpoint at `path`: a regular file of this user, mode 0600, not reached through a symbolic
/// link, of one endpoint line naming a loopback address. Anything else is none.
pub fn read_endpoint(path: &Path) -> Option<Endpoint> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    if !m.file_type().is_file() || m.uid() != euid() || m.mode() & 0o7777 != 0o600 {
        return None;
    }
    let mut text = String::new();
    f.take(FILE_MAX + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > FILE_MAX {
        return None;
    }
    parse_endpoint(&text)
}

/// Connect to the socket at `path`: with the test transport on and an endpoint there, to its
/// loopback port; otherwise to the Unix socket, as before. With the test transport on, nothing at
/// `path` is NotFound before any Unix socket is made (Issue 945): a sandbox that refuses
/// `socket(AF_UNIX)` would otherwise answer EPERM, and a stopped stand-in would not look stopped.
pub fn connect(path: &Path) -> io::Result<Stream> {
    if test_endpoints_on() {
        if let Some(e) = read_endpoint(path) {
            return TcpStream::connect_timeout(&e.addr, DEADLINE).map(Stream::Tcp);
        }
        if let Err(e) = std::fs::symlink_metadata(path)
            && e.kind() == io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    UnixStream::connect(path).map(Stream::Unix)
}

/// 16 random bytes, as 32 hex digits.
fn random_hex() -> io::Result<String> {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// `<path>.lock`, held exclusively while it lives.
struct PathLock(File);

impl PathLock {
    fn take(path: &Path) -> Result<PathLock, String> {
        let lock = side(path, ".lock");
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&lock)
            .map_err(|e| format!("cannot open {}: {e}", lock.display()))?;
        loop {
            // SAFETY: flock on a descriptor this frame owns.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(PathLock(f));
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(format!("cannot lock {}: {e}", lock.display()));
            }
        }
    }
}

impl Drop for PathLock {
    fn drop(&mut self) {
        // SAFETY: flock on a descriptor this value owns.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// `path` with `suffix` appended to its file name.
fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// What the token probe found at an endpoint's port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// The endpoint's own listener answers.
    Live,
    /// Nothing listens, or another endpoint's listener does.
    Stale,
    /// Anything else; the reason.
    Unclear(String),
}

/// Ask the port of `e` for its token, within `DEADLINE` in all.
pub fn probe(e: &Endpoint) -> Probe {
    let until = Instant::now() + DEADLINE;
    let left = || until.saturating_duration_since(Instant::now());
    let s = match TcpStream::connect_timeout(&e.addr, DEADLINE) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => return Probe::Stale,
        Err(err) => return Probe::Unclear(format!("connect: {err}")),
    };
    let timeout = |s: &TcpStream| {
        let d = left().max(Duration::from_millis(1));
        s.set_read_timeout(Some(d))
            .and_then(|_| s.set_write_timeout(Some(d)))
    };
    if let Err(err) = timeout(&s).and_then(|_| (&s).write_all(format!("{PROBE}\n").as_bytes())) {
        return Probe::Unclear(format!("write: {err}"));
    }
    let mut buf = Vec::new();
    let mut reader = BufReader::new((&s).take(ANSWER_MAX as u64 + 1));
    loop {
        if left().is_zero() {
            return Probe::Unclear(format!("no answer within {} s", DEADLINE.as_secs()));
        }
        if let Err(err) = timeout(&s) {
            return Probe::Unclear(format!("read: {err}"));
        }
        let chunk = match reader.fill_buf() {
            Ok([]) => return Probe::Unclear("closed without an answer".into()),
            Ok(c) => c,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Probe::Unclear(format!("no answer within {} s", DEADLINE.as_secs()));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {
                return Probe::Unclear("closed without an answer".into());
            }
            Err(err) => return Probe::Unclear(format!("read: {err}")),
        };
        let end = chunk
            .iter()
            .position(|&b| b == b'\n')
            .map_or(chunk.len(), |i| i + 1);
        buf.extend_from_slice(&chunk[..end]);
        reader.consume(end);
        if buf.len() > ANSWER_MAX || (buf.len() == ANSWER_MAX && !buf.ends_with(b"\n")) {
            return Probe::Unclear("malformed answer".into());
        }
        if buf.ends_with(b"\n") {
            break;
        }
    }
    let line = String::from_utf8_lossy(&buf[..buf.len() - 1]).into_owned();
    match line.split_once(' ') {
        Some((MAGIC, token)) if is_token(token) => {
            if token == e.token {
                Probe::Live
            } else {
                Probe::Stale
            }
        }
        _ => Probe::Unclear("malformed answer".into()),
    }
}

/// An endpoint file this process published.
#[derive(Debug, Clone)]
pub struct Published {
    pub path: PathBuf,
    pub addr: SocketAddr,
    pub token: String,
}

impl Published {
    /// Remove the file, under its lock, only while it still names this endpoint.
    pub fn remove(&self) {
        let Ok(_lock) = PathLock::take(&self.path) else {
            return;
        };
        if read_endpoint(&self.path).is_some_and(|e| e.addr == self.addr && e.token == self.token) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A loopback listener behind an endpoint file.
#[derive(Debug)]
pub struct Listener {
    tcp: TcpListener,
    published: Published,
}

impl Listener {
    pub fn published(&self) -> Published {
        self.published.clone()
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.published.addr
    }

    /// Accept connections in this thread, each in a thread of its own: a token probe is answered
    /// there, and every other connection goes to `handler`.
    pub fn serve(self, handler: impl Fn(Stream) + Send + Sync + 'static) {
        let handler = std::sync::Arc::new(handler);
        let token = std::sync::Arc::new(self.published.token.clone());
        for s in self.tcp.incoming().flatten() {
            let (handler, token) = (handler.clone(), token.clone());
            std::thread::spawn(move || {
                if let Some(s) = screen(s, &token) {
                    handler(Stream::Tcp(s));
                }
            });
        }
    }
}

/// Answer the token probe on `s`, or give `s` back unread. A probe's connection ends within
/// `DEADLINE` of the screen's start: the time left is set before each read and each write.
fn screen(s: TcpStream, token: &str) -> Option<TcpStream> {
    let until = Instant::now() + DEADLINE;
    let left = || Some(until.saturating_duration_since(Instant::now())).filter(|d| !d.is_zero());
    s.set_read_timeout(Some(DEADLINE)).ok()?;
    let mut first = [0u8; 1];
    let peeked = s.peek(&mut first);
    let _ = s.set_read_timeout(None);
    if !matches!(peeked, Ok(1)) || first[0] != b'm' {
        return Some(s);
    }
    let mut buf = [0u8; ANSWER_MAX];
    let mut n = 0;
    let line = loop {
        if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
            break &buf[..=i];
        }
        if n == ANSWER_MAX {
            return None;
        }
        s.set_read_timeout(Some(left()?)).ok()?;
        match (&s).read(&mut buf[n..]) {
            Ok(0) => return None,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    };
    if line == format!("{PROBE}\n").as_bytes() {
        let answer = format!("{MAGIC} {token}\n");
        let mut out = answer.as_bytes();
        while !out.is_empty() {
            s.set_write_timeout(Some(left()?)).ok()?;
            match (&s).write(out) {
                Ok(0) => return None,
                Ok(k) => out = &out[k..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
    None
}

/// Listen on loopback and publish the endpoint at `path`, with the rules of the door's socket:
/// nothing there, or a stale endpoint of this user, is published over; a live endpoint, one whose
/// port gives an unclear answer, and anything else at the path refuse, leaving the path as it was.
pub fn listen(path: &Path) -> Result<Listener, String> {
    use std::os::unix::fs::DirBuilderExt;
    let shown = path.display();
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let _lock = PathLock::take(path)?;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot look at {shown}: {e}")),
        Ok(m) => {
            let endpoint = m
                .file_type()
                .is_file()
                .then(|| read_endpoint(path))
                .flatten();
            let Some(endpoint) = endpoint else {
                return Err(format!("{shown} exists and is not this user's endpoint"));
            };
            match probe(&endpoint) {
                Probe::Live => return Err(format!("something already answers on {shown}")),
                Probe::Unclear(why) => {
                    return Err(format!("cannot tell whether {shown} is in use: {why}"));
                }
                Probe::Stale => {}
            }
        }
    }
    let tcp = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("cannot listen on 127.0.0.1 for {shown}: {e}"))?;
    let addr = tcp.local_addr().map_err(|e| e.to_string())?;
    let token = random_hex().map_err(|e| format!("cannot make a token: {e}"))?;
    let tmp_tail = random_hex().map_err(|e| format!("cannot make a name: {e}"))?;
    let tmp = side(path, &format!(".{}.{tmp_tail}.tmp", std::process::id()));
    let written = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        writeln!(f, "{MAGIC} tcp {addr} {token}")?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot publish {shown}: {e}"));
    }
    Ok(Listener {
        tcp,
        published: Published {
            path: path.to_path_buf(),
            addr,
            token,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_line_is_read_only_in_its_one_shape() {
        let t = "0123456789abcdef0123456789abcdef";
        assert!(parse_endpoint(&format!("{MAGIC} tcp 127.0.0.1:5 {t}\n")).is_some());
        assert!(parse_endpoint(&format!("{MAGIC} tcp [::1]:5 {t}")).is_some());
        for bad in [
            format!("{MAGIC} tcp 10.0.0.1:5 {t}"),
            format!("{MAGIC} tcp 127.0.0.1:0 {t}"),
            format!("{MAGIC} tcp 127.0.0.1:5 {}", t.to_uppercase()),
            format!("{MAGIC} tcp 127.0.0.1:5 {t} x"),
            format!("{MAGIC} udp 127.0.0.1:5 {t}"),
            format!("{MAGIC} tcp 127.0.0.1:5 {t}\n\n"),
        ] {
            assert!(parse_endpoint(&bad).is_none(), "{bad}");
        }
    }
}
