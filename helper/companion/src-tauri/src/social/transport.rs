//! Requests to one trusted server, over connections that Companion controls completely.
//!
//! - The addresses of the server are looked up once for each session and stay the same. A
//!   name server that answers differently later can't send a token or file elsewhere. For the
//!   same reason system proxies aren't used.
//! - There is no cookie store, and redirects are errors.
//! - Answers are read piece by piece and never beyond a limit.
//!
//! Requests block, so they need a background thread. [`Cancellation`] ends them from another.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use url::Host;

use super::failure::Failure;
use super::secret::Secret;
use crate::origin::InstallOrigin;

#[cfg(target_os = "linux")]
#[path = "transport/tls_linux.rs"]
mod tls;
#[cfg(windows)]
#[path = "transport/tls_windows.rs"]
mod tls;

/// These are the limits of the older helper.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a download may stand still. All of it may take longer.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(windows)]
const INTERRUPT_INTERVAL: Duration = Duration::from_millis(10);
const MAX_HEAD: usize = 64 * 1024;
const MAX_CHUNK_LINE: usize = 1024;
const PIECE: usize = 64 * 1024;

/// Ends the requests of a session. Clones belong together.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<Mutex<Watched>>);

#[derive(Default)]
struct Watched {
    cancelled: bool,
    next: u64,
    sockets: Vec<(u64, TcpStream)>,
}

impl Cancellation {
    /// Never waits for a request.
    pub fn cancel(&self) {
        self.0.lock().unwrap().cancelled = true;
        // Windows only ends what a request is waiting for already, and it may be just about to.
        // Every request stops watching when it ends, so this ends soon after.
        #[cfg(windows)]
        if self.interrupt_all() {
            let this = self.clone();
            std::thread::spawn(move || {
                while this.interrupt_all() {
                    std::thread::sleep(INTERRUPT_INTERVAL);
                }
            });
        }
        #[cfg(target_os = "linux")]
        self.interrupt_all();
    }

    /// Returns whether there still are requests.
    fn interrupt_all(&self) -> bool {
        let watched = self.0.lock().unwrap();
        for (_, socket) in &watched.sockets {
            interrupt(socket);
        }
        !watched.sockets.is_empty()
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.lock().unwrap().cancelled
    }

    pub fn check(&self) -> Result<(), Failure> {
        if self.is_cancelled() {
            Err(Failure::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Closes `socket` when this is cancelled, until the returned value is dropped.
    fn watch(&self, socket: &TcpStream) -> Result<Watch, Failure> {
        let socket = socket.try_clone().map_err(|_| Failure::Unreachable)?;
        let mut watched = self.0.lock().unwrap();
        if watched.cancelled {
            return Err(Failure::Cancelled);
        }
        watched.next += 1;
        let id = watched.next;
        watched.sockets.push((id, socket));
        Ok(Watch(self.clone(), id))
    }
}

/// Ends what another thread is waiting for on `socket`, and everything it tries afterwards.
fn interrupt(socket: &TcpStream) {
    let _ = socket.shutdown(Shutdown::Both);
    // On Windows this usually doesn't end a read that has already begun.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::IO::CancelIoEx;

        let socket = HANDLE(socket.as_raw_socket() as *mut std::ffi::c_void);
        let _ = unsafe { CancelIoEx(socket, None) };
    }
}

struct Watch(Cancellation, u64);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().sockets.retain(|(id, _)| *id != self.1);
    }
}

/// Finds the addresses of a host name.
pub type Lookup = dyn Fn(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + Sync;

pub fn system_lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    Ok((host, port).to_socket_addrs()?.collect())
}

/// A server at the addresses it had when the session began.
#[derive(Clone)]
pub struct Server {
    origin: InstallOrigin,
    addresses: Vec<SocketAddr>,
    /// The only certificate to accept, instead of asking the system.
    #[cfg(test)]
    certificate: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
}

pub struct Call<'a> {
    pub method: Method,
    /// Always on the same origin, because nothing else can be said here.
    pub path: &'a str,
    pub bearer: Option<&'a Secret>,
    pub json: Option<&'a str>,
    /// For connecting, sending and the head of the answer, and for a JSON answer as a whole.
    pub limit: Duration,
}

impl Server {
    pub fn look_up(origin: &InstallOrigin, lookup: &Lookup) -> Result<Self, Failure> {
        let port = origin.url().port_or_known_default().ok_or(Failure::Unreachable)?;
        let addresses = match origin.url().host().ok_or(Failure::Unreachable)? {
            Host::Ipv4(address) => vec![SocketAddr::new(address.into(), port)],
            Host::Ipv6(address) => vec![SocketAddr::new(address.into(), port)],
            Host::Domain(name) => lookup(name, port).map_err(|_| Failure::Unreachable)?,
        };
        let usable = |address: &SocketAddr| {
            address.port() == port
                && !address.ip().is_unspecified()
                && !address.ip().is_multicast()
        };
        if addresses.is_empty() || !addresses.iter().all(usable) {
            return Err(Failure::Unreachable);
        }
        // A single public address among them could be the one that gets connected.
        if !is_encrypted(origin) && !addresses.iter().all(is_local) {
            return Err(Failure::InsecureServer);
        }
        Ok(Self {
            origin: origin.clone(),
            addresses,
            #[cfg(test)]
            certificate: None,
        })
    }

    pub fn origin(&self) -> &InstallOrigin {
        &self.origin
    }

    /// Any status but a redirect counts as an answer.
    pub fn send(&self, call: &Call<'_>, cancellation: &Cancellation) -> Result<Answer, Failure> {
        let until = Instant::now() + call.limit;
        let socket = self.connect(until, cancellation)?;
        let watch = cancellation.watch(&socket)?;
        let failed = |failure| if cancellation.is_cancelled() { Failure::Cancelled } else { failure };
        let mut stream = self.secure(socket, until).map_err(failed)?;

        let request = self.head(call) + call.json.unwrap_or_default();
        remaining(until)
            .and_then(|limit| stream.set_limit(limit))
            .and_then(|()| stream.write_all(request.as_bytes()))
            .and_then(|()| stream.flush())
            .map_err(|_| failed(Failure::Unreachable))?;

        let mut incoming = Incoming {
            stream,
            buffer: Vec::new(),
            until: Some(until),
            cancellation: cancellation.clone(),
            _watch: watch,
        };
        let head = loop {
            let head = Head::parse(&incoming.until_blank_line()?).ok_or(Failure::InvalidAnswer)?;
            // Such as "100 Continue". The answer itself still follows.
            if !(100..200).contains(&head.status) || head.status == 101 {
                break head;
            }
        };
        if (300..400).contains(&head.status) {
            return Err(Failure::RedirectRefused);
        }
        let framing = head.framing().ok_or(Failure::InvalidAnswer)?;
        Ok(Answer {
            head,
            framing,
            incoming,
        })
    }

    fn connect(&self, until: Instant, cancellation: &Cancellation) -> Result<TcpStream, Failure> {
        let until = until.min(Instant::now() + CONNECT_TIMEOUT);
        for address in &self.addresses {
            cancellation.check()?;
            let Ok(limit) = remaining(until) else {
                break;
            };
            if let Ok(socket) = TcpStream::connect_timeout(address, limit) {
                let _ = socket.set_nodelay(true);
                return Ok(socket);
            }
        }
        cancellation.check()?;
        Err(Failure::Unreachable)
    }

    fn secure(&self, socket: TcpStream, until: Instant) -> Result<Box<dyn Stream>, Failure> {
        if !is_encrypted(&self.origin) {
            return Ok(Box::new(socket));
        }
        let host = self.origin.url().host_str().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let limit = remaining(until).map_err(|_| Failure::Unreachable)?;
        let accepted = tls::Accepted {
            #[cfg(test)]
            only: self.certificate.clone(),
        };
        match tls::connect(socket, host, limit, accepted) {
            Ok(stream) => Ok(Box::new(stream)),
            Err(tls::Refused::Certificate) => Err(Failure::Certificate),
            Err(tls::Refused::Connection) => Err(Failure::Unreachable),
        }
    }

    fn head(&self, call: &Call<'_>) -> String {
        let url = self.origin.url();
        let mut host = url.host_str().unwrap_or_default().to_owned();
        if let Some(port) = url.port() {
            host.push_str(&format!(":{port}"));
        }
        let method = match call.method {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
        };
        debug_assert!(call.path.starts_with('/') && call.path.bytes().all(|it| it.is_ascii_graphic()));
        let mut head = format!(
            "{method} {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: CreatorCrate-Companion/{}\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n",
            call.path,
            env!("CARGO_PKG_VERSION"),
        );
        if let Some(token) = call.bearer {
            head.push_str(&format!("Authorization: Bearer {}\r\n", token.expose()));
        }
        if let Some(json) = call.json {
            head.push_str(&format!(
                "Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n",
                json.len()
            ));
        } else if call.method == Method::Post {
            // Says that there really is no body. Some proxies refuse a POST without it.
            head.push_str("Content-Length: 0\r\n");
        }
        head + "\r\n"
    }
}

fn is_encrypted(origin: &InstallOrigin) -> bool {
    origin.url().scheme() == "https"
}

/// This computer or a private network. The rules are those of `SocialTransportPolicy` in the
/// older helper, which leaves out link-local addresses.
fn is_local(address: &SocketAddr) -> bool {
    match address {
        SocketAddr::V4(address) => address.ip().is_loopback() || address.ip().is_private(),
        SocketAddr::V6(address) => {
            address.scope_id() == 0
                && match IpAddr::V6(*address.ip()) {
                    IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
                    IpAddr::V4(_) => false,
                }
        }
    }
}

fn remaining(until: Instant) -> io::Result<Duration> {
    let left = until.saturating_duration_since(Instant::now());
    // A time limit of zero would mean none.
    if left.is_zero() {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(left)
    }
}

trait Stream: Read + Write {
    /// How long one following call may take.
    fn set_limit(&self, limit: Duration) -> io::Result<()>;
}

impl Stream for TcpStream {
    fn set_limit(&self, limit: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(limit))?;
        self.set_write_timeout(Some(limit))
    }
}

struct Head {
    status: u16,
    /// Names in lowercase.
    fields: Vec<(String, String)>,
}

/// How to tell where the body ends.
enum Framing {
    Length(u64),
    /// How much of the current chunk is left.
    Chunked(u64),
    UntilClosed,
    Ended,
}

impl Head {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.split("\r\n");
        let (version, rest) = lines.next()?.split_once(' ')?;
        let status = rest.split(' ').next()?;
        if !matches!(version, "HTTP/1.1" | "HTTP/1.0")
            || status.len() != 3
            || !status.bytes().all(|digit| digit.is_ascii_digit())
        {
            return None;
        }
        let fields = lines.map(|line| {
            let (name, value) = line.split_once(':')?;
            let valid = !name.is_empty() && name.bytes().all(|it| it.is_ascii_graphic());
            valid.then(|| (name.to_ascii_lowercase(), value.trim().to_owned()))
        });
        Some(Self {
            status: status.parse().ok()?,
            fields: fields.collect::<Option<_>>()?,
        })
    }

    fn field(&self, name: &str) -> Option<&str> {
        let mut values = self.fields.iter().filter(|(field, _)| field == name);
        values.next().map(|(_, value)| value.as_str())
    }

    /// `None` if the head contradicts itself or uses something that wasn't asked for.
    fn framing(&self) -> Option<Framing> {
        let all = |name: &str| -> Vec<&str> {
            let fields = self.fields.iter().filter(|(field, _)| field == name);
            fields.map(|(_, value)| value.as_str()).collect()
        };
        if all("content-encoding").iter().any(|it| !it.eq_ignore_ascii_case("identity")) {
            return None;
        }
        if matches!(self.status, 204 | 304) {
            return Some(Framing::Ended);
        }
        match (all("transfer-encoding").as_slice(), all("content-length").as_slice()) {
            ([], []) => Some(Framing::UntilClosed),
            ([], [length, others @ ..]) => {
                let digits = length.bytes().all(|digit| digit.is_ascii_digit());
                let agree = others.iter().all(|other| other == length);
                (digits && agree).then(|| length.parse().ok().map(Framing::Length))?
            }
            ([coding], []) if coding.eq_ignore_ascii_case("chunked") => Some(Framing::Chunked(0)),
            _ => None,
        }
    }
}

/// What the server sends, from the connection's point of view.
struct Incoming {
    stream: Box<dyn Stream>,
    /// Received, but not used yet.
    buffer: Vec<u8>,
    until: Option<Instant>,
    cancellation: Cancellation,
    _watch: Watch,
}

impl Incoming {
    /// Waits for more. Returns `false` at the end.
    fn receive(&mut self) -> Result<bool, Failure> {
        let limit = match self.until {
            Some(until) => remaining(until),
            None => Ok(IDLE_TIMEOUT),
        };
        let mut piece = [0; 16 * 1024];
        let received = limit
            .and_then(|limit| self.stream.set_limit(limit))
            .and_then(|()| {
                loop {
                    match self.stream.read(&mut piece) {
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        result => return result,
                    }
                }
            });
        // A connection that was closed for this may look as if the server had closed it.
        self.cancellation.check()?;
        let received = received.map_err(|_| Failure::Unreachable)?;
        self.buffer.extend_from_slice(&piece[..received]);
        Ok(received > 0)
    }

    /// Takes everything before the next `end`, which is dropped.
    fn take_until(&mut self, end: &[u8], limit: usize) -> Result<Vec<u8>, Failure> {
        let mut searched = 0;
        loop {
            let found = self.buffer[searched..].windows(end.len()).position(|it| it == end);
            if let Some(index) = found.map(|index| searched + index).filter(|it| *it <= limit) {
                let rest = self.buffer.split_off(index + end.len());
                let mut taken = std::mem::replace(&mut self.buffer, rest);
                taken.truncate(index);
                return Ok(taken);
            }
            if self.buffer.len() >= limit + end.len() {
                return Err(Failure::InvalidAnswer);
            }
            searched = self.buffer.len().saturating_sub(end.len() - 1);
            if !self.receive()? {
                return Err(Failure::Unreachable);
            }
        }
    }

    fn until_blank_line(&mut self) -> Result<Vec<u8>, Failure> {
        self.take_until(b"\r\n\r\n", MAX_HEAD)
    }
}

/// A status, the header fields, and a body that hasn't been read yet.
pub struct Answer {
    head: Head,
    framing: Framing,
    incoming: Incoming,
}

/// Why a body couldn't be read as a whole.
#[derive(Debug, PartialEq, Eq)]
pub enum BodyError {
    TooLarge,
    Failed(Failure),
}

impl Answer {
    pub fn status(&self) -> u16 {
        self.head.status
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.head.status)
    }

    pub fn field(&self, name: &str) -> Option<&str> {
        self.head.field(name)
    }

    /// If the server says in advance how much it sends.
    pub fn length(&self) -> Option<u64> {
        match self.framing {
            Framing::Length(length) => Some(length),
            _ => None,
        }
    }

    /// Reads a small answer into memory, within the time limit of the request.
    pub fn read(mut self, limit: usize) -> Result<Vec<u8>, BodyError> {
        let mut body = Vec::new();
        self.each_piece(limit as u64, |piece| {
            body.extend_from_slice(piece);
            Ok(())
        })?;
        Ok(body)
    }

    /// Passes on a large answer piece by piece. It only has to keep moving.
    pub fn stream(
        mut self,
        limit: u64,
        write: impl FnMut(&[u8]) -> Result<(), Failure>,
    ) -> Result<u64, BodyError> {
        self.incoming.until = None;
        self.each_piece(limit, write)
    }

    /// Stops as soon as the server announces or sends more than `limit`.
    fn each_piece(
        &mut self,
        limit: u64,
        mut write: impl FnMut(&[u8]) -> Result<(), Failure>,
    ) -> Result<u64, BodyError> {
        if self.length().is_some_and(|length| length > limit) {
            return Err(BodyError::TooLarge);
        }
        let mut total = 0;
        while let Some(piece) = self.next_piece().map_err(BodyError::Failed)? {
            total += piece.len() as u64;
            if total > limit {
                return Err(BodyError::TooLarge);
            }
            write(&piece).map_err(BodyError::Failed)?;
        }
        Ok(total)
    }

    /// `None` at the end of the body. An answer that stops before is an error.
    fn next_piece(&mut self) -> Result<Option<Vec<u8>>, Failure> {
        if let Framing::Chunked(0) = self.framing {
            let line = self.incoming.take_until(b"\r\n", MAX_CHUNK_LINE)?;
            let size = chunk_size(&line).ok_or(Failure::InvalidAnswer)?;
            if size == 0 {
                // Fields may follow the last chunk. None of them matters.
                while !self.incoming.take_until(b"\r\n", MAX_HEAD)?.is_empty() {}
                self.framing = Framing::Ended;
            } else {
                self.framing = Framing::Chunked(size);
            }
        }
        let left = match self.framing {
            Framing::Ended | Framing::Length(0) => return Ok(None),
            Framing::Length(left) | Framing::Chunked(left) => left,
            Framing::UntilClosed => u64::MAX,
        };
        if self.incoming.buffer.is_empty() && !self.incoming.receive()? {
            return match self.framing {
                Framing::UntilClosed => Ok(None),
                _ => Err(Failure::Unreachable),
            };
        }
        let available = self.incoming.buffer.len().min(PIECE);
        let size = usize::try_from(left).map_or(available, |left| left.min(available));
        let rest = self.incoming.buffer.split_off(size);
        let piece = std::mem::replace(&mut self.incoming.buffer, rest);
        match &mut self.framing {
            Framing::Length(left) => *left -= size as u64,
            Framing::Chunked(left) => {
                *left -= size as u64;
                if *left == 0 && !self.incoming.take_until(b"\r\n", 0)?.is_empty() {
                    return Err(Failure::InvalidAnswer);
                }
            }
            Framing::UntilClosed | Framing::Ended => {}
        }
        Ok(Some(piece))
    }
}

fn chunk_size(line: &[u8]) -> Option<u64> {
    let line = std::str::from_utf8(line).ok()?;
    let size = line.split(';').next()?.trim_end();
    let valid = (1..=15).contains(&size.len()) && size.bytes().all(|it| it.is_ascii_hexdigit());
    valid.then(|| u64::from_str_radix(size, 16).ok())?
}

#[cfg(test)]
mod tests;
