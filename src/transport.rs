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
//! whole exchange; the file is replaced only when the port refuses or proves another token, and
//! every unclear answer refuses the start.
//!
//! Every connection on the test transport opens with a mutual challenge (Issue 968), before any
//! byte of its own protocol: the client sends `makiba-test-endpoint-probe <nonce>`, the listener
//! answers `makiba-test-endpoint <proof>` made from the endpoint's token, and only when that proof
//! holds does the client send its own, `makiba-test-endpoint-proof <proof>`. The listener hands a
//! connection on only after the client's proof holds. So only a process that read the 0600
//! endpoint file reaches a handler (the stand-in for the Unix socket's user id check), a client
//! sends nothing of its own to a port that cannot prove the token, and the token itself never
//! crosses a connection. The probe is the first two lines of the same exchange.

use sha2::{Digest, Sha256};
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
/// The whole challenge (connect, writes, reads) on each side, and so the whole token probe.
pub const DEADLINE: Duration = Duration::from_secs(2);
/// The first word of the challenge's first line (the client's nonce follows).
pub const PROBE: &str = "makiba-test-endpoint-probe";
/// The first word of the client's proof line.
const PROOF: &str = "makiba-test-endpoint-proof";
/// The first word of an endpoint file and of the listener's answer.
const MAGIC: &str = "makiba-test-endpoint";
/// The lengths of the challenge's three lines: a word, a space, 32 hex digits, a line end.
const HELLO_LEN: usize = PROBE.len() + 34;
const ANSWER_LEN: usize = MAGIC.len() + 34;
const PROOF_LEN: usize = PROOF.len() + 34;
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

/// A stream that is read by a deadline: this transport's, or a Unix stream of its own.
pub trait TimedRead: Read {
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()>;
    fn set_nonblocking(&self, on: bool) -> io::Result<()>;
}

impl TimedRead for UnixStream {
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        UnixStream::set_read_timeout(self, d)
    }
    fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        UnixStream::set_write_timeout(self, d)
    }
    fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        UnixStream::set_nonblocking(self, on)
    }
}

impl TimedRead for Stream {
    fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        Stream::set_read_timeout(self, d)
    }
    fn set_write_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        Stream::set_write_timeout(self, d)
    }
    fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.set_nonblocking(on),
            Stream::Tcp(s) => s.set_nonblocking(on),
        }
    }
}

/// The next line by `until`, its line end included, or `None` when the stream is over: closed,
/// failed, or no whole line in time. `buf` holds the part of a line read so far.
///
/// What the other end sent before it closed is read to the end. macOS refuses the read timeout once
/// the other end has closed (from reading; tests/closed_socket_timeout_2554.rs asks the system,
/// Issue 2554). A stream that refuses it is read without waiting: it gives what is there, and is
/// over when nothing is, so no read outlasts `until`.
pub fn read_line_by<S: TimedRead>(
    reader: &mut BufReader<S>,
    buf: &mut Vec<u8>,
    until: Instant,
) -> Option<Vec<u8>> {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let waits = reader.get_ref().set_read_timeout(Some(left)).is_ok();
        // One read at a time, so the deadline is checked between reads, not only between lines.
        let read = if waits {
            reader.fill_buf().map(<[u8]>::len)
        } else {
            reader.get_ref().set_nonblocking(true).ok()?;
            let read = reader.fill_buf().map(<[u8]>::len);
            reader.get_ref().set_nonblocking(false).ok()?;
            read
        };
        match read {
            Ok(0) => return None,
            Ok(_) => {
                let chunk = reader.buffer();
                let end = chunk
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(chunk.len(), |i| i + 1);
                buf.extend_from_slice(&chunk[..end]);
                reader.consume(end);
                if buf.ends_with(b"\n") {
                    return Some(std::mem::take(buf));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e)
                if waits
                    && matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
            Err(_) => return None,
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
///
/// On an endpoint, the connection is returned only after the listener proved the endpoint's token
/// and this side sent its own proof (Issue 968); a listener that answers with another proof is
/// `PermissionDenied`, and has been sent nothing but the challenge.
pub fn connect(path: &Path) -> io::Result<Stream> {
    if test_endpoints_on() {
        if let Some(e) = read_endpoint(path) {
            let until = Instant::now() + DEADLINE;
            let s = TcpStream::connect_timeout(&e.addr, DEADLINE)?;
            let nonce = match ask(&s, &e.token, until) {
                Ok(Some(nonce)) => nonce,
                Ok(None) => return Err(unproven(path)),
                Err(err) if err.kind() == io::ErrorKind::InvalidData => return Err(unproven(path)),
                Err(err) => return Err(err),
            };
            let line = format!("{PROOF} {}\n", proof("client", &e.token, &nonce));
            write_by(&s, line.as_bytes(), until)?;
            s.set_read_timeout(None)?;
            s.set_write_timeout(None)?;
            return Ok(Stream::Tcp(s));
        }
        if let Err(e) = std::fs::symlink_metadata(path)
            && e.kind() == io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    UnixStream::connect(path).map(Stream::Unix)
}

fn unproven(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("the endpoint at {} did not prove its token", path.display()),
    )
}

/// 16 random bytes, as 32 hex digits.
fn random_hex() -> io::Result<String> {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// A proof of `token` for `nonce`: the first 16 bytes of SHA-256, as 32 hex digits. `side` is
/// `server` or `client`, so that one side's proof is never the other's.
fn proof(side: &str, token: &str, nonce: &str) -> String {
    let d = Sha256::digest(format!("{MAGIC} {side} {token} {nonce}").as_bytes());
    d[..16].iter().map(|x| format!("{x:02x}")).collect()
}

/// Whether two byte strings are equal, in a time that does not depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The time left until `until`, or TimedOut.
fn left(until: Instant) -> io::Result<Duration> {
    Some(until.saturating_duration_since(Instant::now()))
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no answer within {} s", DEADLINE.as_secs()),
            )
        })
}

/// Read exactly `buf.len()` bytes by `until`: the time left is set before every partial read, so
/// a peer that drips bytes is cut at `until`, and nothing past `buf` is read.
fn read_by(s: &TcpStream, buf: &mut [u8], until: Instant) -> io::Result<()> {
    let mut n = 0;
    while n < buf.len() {
        s.set_read_timeout(Some(left(until)?))?;
        match (&*s).read(&mut buf[n..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "closed without an answer",
                ));
            }
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                left(until)?;
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "closed without an answer",
                ));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Write all of `bytes` by `until`, the time left set before every partial write.
fn write_by(s: &TcpStream, mut bytes: &[u8], until: Instant) -> io::Result<()> {
    while !bytes.is_empty() {
        s.set_write_timeout(Some(left(until)?))?;
        match (&*s).write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(k) => bytes = &bytes[k..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                left(until)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The client's first two steps of the challenge on `s`: send a nonce, read the listener's answer.
/// `Some(nonce)` when the answer proves `token`, `None` when it is a well-formed proof of another
/// token, InvalidData when it is not an answer at all; any other error is the connection's.
fn ask(s: &TcpStream, token: &str, until: Instant) -> io::Result<Option<String>> {
    let nonce = random_hex()?;
    write_by(s, format!("{PROBE} {nonce}\n").as_bytes(), until)?;
    let mut answer = [0u8; ANSWER_LEN];
    read_by(s, &mut answer, until)?;
    let got = answer
        .strip_prefix(format!("{MAGIC} ").as_bytes())
        .and_then(|a| a.strip_suffix(b"\n"))
        .and_then(|a| std::str::from_utf8(a).ok())
        .filter(|a| is_token(a))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed answer"))?;
    let want = proof("server", token, &nonce);
    Ok(same(got.as_bytes(), want.as_bytes()).then_some(nonce))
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

/// Ask the port of `e` to prove its token, within `DEADLINE` in all: the first two lines of the
/// challenge, after which the connection is closed and the listener hands it to nobody.
pub fn probe(e: &Endpoint) -> Probe {
    let until = Instant::now() + DEADLINE;
    let s = match TcpStream::connect_timeout(&e.addr, DEADLINE) {
        Ok(s) => s,
        Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => return Probe::Stale,
        Err(err) => return Probe::Unclear(format!("connect: {err}")),
    };
    match ask(&s, &e.token, until) {
        Ok(Some(_)) => Probe::Live,
        Ok(None) => Probe::Stale,
        Err(err) => Probe::Unclear(err.to_string()),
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

    /// Accept connections in this thread, each in a thread of its own: the challenge is run there
    /// (`screen`), and only a connection whose client proved the token goes to `handler`.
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

/// The listener's side of the challenge on `s`: the connection is given back, its timeouts
/// cleared and none of its own bytes read, only when the client proved the token; a probe, a wrong
/// proof or anything else is closed. The whole exchange ends within `DEADLINE` of the screen's
/// start: the time left is set before each read and each write.
fn screen(s: TcpStream, token: &str) -> Option<TcpStream> {
    let until = Instant::now() + DEADLINE;
    let mut hello = [0u8; HELLO_LEN];
    read_by(&s, &mut hello, until).ok()?;
    let nonce = hello
        .strip_prefix(format!("{PROBE} ").as_bytes())
        .and_then(|h| h.strip_suffix(b"\n"))
        .and_then(|h| std::str::from_utf8(h).ok())
        .filter(|h| is_token(h))?;
    let answer = format!("{MAGIC} {}\n", proof("server", token, nonce));
    write_by(&s, answer.as_bytes(), until).ok()?;
    let mut got = [0u8; PROOF_LEN];
    read_by(&s, &mut got, until).ok()?;
    let want = format!("{PROOF} {}\n", proof("client", token, nonce));
    if !same(&got, want.as_bytes()) {
        return None;
    }
    s.set_read_timeout(None).ok()?;
    s.set_write_timeout(None).ok()?;
    Some(s)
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
