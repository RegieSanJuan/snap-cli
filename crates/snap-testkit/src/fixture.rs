//! Offline HTML fixtures and the loopback server that serves them.
//!
//! The server binds an ephemeral port on `127.0.0.1` and serves only the pages
//! embedded in this crate. It is also the benchmark's independent witness:
//!
//! - **Ground truth.** A page opened with a `t` token records the input events
//!   and handler calls that really happened. It hands them over when the
//!   harness asks ([`Witness::collect`]), or once as it is left
//!   ([`Witness::left`]) so that it makes no request while a command is being
//!   timed. Verdicts rest on this, not on what a tool says it did.
//! - **Request log.** Every request that carries an `id` is recorded with the
//!   time it arrived and the time it was answered ([`Witness::request`]).
//!
//! The witness sees what had happened in the page by the time it was asked.
//! Something a tool causes later than that is not seen.
//!
//! Every read, write, wait, and shutdown step is bounded.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Longest delay the `/slow` endpoint will honor.
const MAX_SLOW: Duration = Duration::from_secs(120);
/// Rows in the generated catalog page used for output-size measurements.
const CATALOG_ROWS: usize = 300;
/// Deepest frame the generated nesting page builds.
pub const NEST_DEPTH: u32 = 5;
/// Time allowed to receive a complete request head.
const READ_DEADLINE: Duration = Duration::from_secs(5);
/// Largest request head accepted.
const MAX_HEAD: usize = 16 * 1024;
/// Largest request body accepted. Only an event log is ever posted.
const MAX_BODY: usize = 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections served at once. Further connections get `503`.
const MAX_CONNECTIONS: usize = 256;
/// Longest a page's pending ground-truth request is held before it is told to
/// ask again.
const POLL_HOLD: Duration = Duration::from_secs(5);
/// Granularity at which blocked handlers notice a shutdown.
const STOP_CHECK: Duration = Duration::from_millis(20);
/// Time allowed for the accept thread to end on shutdown.
const STOP_DEADLINE: Duration = Duration::from_secs(2);

const HTML: &str = "text/html; charset=utf-8";
const PAGES: &[(&str, &str, &str)] = &[
    (
        "/signup.html",
        HTML,
        include_str!("../fixtures/signup.html"),
    ),
    ("/traps.html", HTML, include_str!("../fixtures/traps.html")),
    ("/edges.html", HTML, include_str!("../fixtures/edges.html")),
    ("/spa.html", HTML, include_str!("../fixtures/spa.html")),
    ("/fresh.html", HTML, include_str!("../fixtures/fresh.html")),
    ("/warm.html", HTML, include_str!("../fixtures/warm.html")),
    (
        "/frames.html",
        HTML,
        include_str!("../fixtures/frames.html"),
    ),
    ("/inner.html", HTML, include_str!("../fixtures/inner.html")),
    (
        "/inner2.html",
        HTML,
        include_str!("../fixtures/inner2.html"),
    ),
    ("/xo.html", HTML, include_str!("../fixtures/xo.html")),
    ("/t.js", "text/javascript", include_str!("../fixtures/t.js")),
];

/// When the server saw one request that carried an `id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub arrived: Instant,
    /// `None` while the response is still being prepared or delayed.
    pub answered: Option<Instant>,
}

/// A source of ground truth about what happened in a page.
///
/// [`FixtureServer`] is the production implementation. Tests substitute their
/// own so that scenario logic can be exercised without a browser.
pub trait Witness: Send + Sync {
    /// The events, in order, that the open page loaded with `token` reports
    /// for all its frames, or `None` when it did not answer within `timeout`
    /// or fewer than `frames` frames have loaded.
    fn collect(&self, token: &str, frames: usize, timeout: Duration) -> Option<Vec<String>>;

    /// The events, in order, that the page loaded with `token` in leave mode
    /// reported as it was left, or `None` when no such report arrived within
    /// `timeout`.
    fn left(&self, token: &str, timeout: Duration) -> Option<Vec<String>>;

    /// When the request carrying `id` was seen.
    fn request(&self, id: &str) -> Option<Request>;
}

#[derive(Default)]
struct Token {
    /// The log as of the newest answered flush request.
    events: Vec<String>,
    /// The flush request the page last answered.
    answered: u64,
    /// Incremented by every flush request from the harness.
    flush: u64,
    /// The log a leave-mode page sent as it was left.
    left: Option<Vec<String>>,
}

#[derive(Default)]
struct Log {
    tokens: BTreeMap<String, Token>,
    requests: BTreeMap<String, Request>,
}

struct Shared {
    // Keep this loopback port reserved without ever listening on it.
    _refused: (TcpStream, TcpStream),
    refused_port: u16,
    port: u16,
    stop: AtomicBool,
    connections: AtomicUsize,
    log: Mutex<Log>,
    changed: Condvar,
}

/// A loopback HTTP server for the benchmark and end-to-end fixtures.
pub struct FixtureServer {
    addr: SocketAddr,
    shared: Arc<Shared>,
    /// Signals when the accept thread, which owns the listener, has ended.
    accept_ended: Mutex<Option<mpsc::Receiver<()>>>,
}

impl FixtureServer {
    /// Starts the server on an ephemeral loopback port.
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        // A bound but unconnected socket can silently drop SYNs on macOS.
        // The client end of an established connection reserves a port that
        // refuses new connections, without a race to rebind a released port.
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        reserve.set_nonblocking(true)?;
        let client = TcpStream::connect_timeout(&reserve.local_addr()?, READ_DEADLINE)?;
        let local = client.local_addr()?;
        let until = Instant::now() + READ_DEADLINE;
        let peer = loop {
            match reserve.accept() {
                Ok((stream, addr)) if addr == local => break stream,
                Ok(_) => return Err(io::Error::other("unexpected reservation peer")),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(STOP_CHECK)
                }
                Err(e) => return Err(e),
            }
        };
        let refused = (client, peer);
        let refused_port = local.port();
        let shared = Arc::new(Shared {
            _refused: refused,
            refused_port,
            port: addr.port(),
            stop: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
            log: Mutex::new(Log::default()),
            changed: Condvar::new(),
        });
        let (ended_tx, ended_rx) = mpsc::channel();
        let for_accept = Arc::clone(&shared);
        thread::Builder::new()
            .name("fixture-accept".into())
            .spawn(move || {
                accept_loop(&listener, &for_accept);
                drop(listener);
                let _ = ended_tx.send(());
            })?;
        Ok(Self {
            addr,
            shared,
            accept_ended: Mutex::new(Some(ended_rx)),
        })
    }

    /// The port the server listens on.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The absolute URL for a fixture path such as `/signup.html`.
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.addr.port())
    }

    /// Stops accepting connections, wakes blocked handlers, and waits a
    /// bounded time for the accept thread, which owns the listener, to end.
    ///
    /// Returns whether the listener is confirmed closed.
    fn stop(&mut self) -> bool {
        let pending = self.accept_ended.get_mut().ok().and_then(Option::take);
        let Some(ended) = pending else {
            return true;
        };
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.changed.notify_all();
        // Unblock the accept call so the thread can observe the stop flag.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        ended.recv_timeout(STOP_DEADLINE).is_ok()
    }
}

impl FixtureServer {
    /// Asks the page opened with `token` for its event log once and waits
    /// until `until` for the answer to this very request.
    fn flush(&self, token: &str, until: Instant) -> Option<Vec<String>> {
        let mut log = self.shared.log.lock().ok()?;
        let flush = {
            let entry = log.tokens.entry(token.to_owned()).or_default();
            entry.flush += 1;
            entry.flush
        };
        self.shared.changed.notify_all();
        loop {
            let entry = log.tokens.get(token)?;
            if entry.answered == flush {
                return Some(entry.events.clone());
            }
            let remaining = until.checked_duration_since(Instant::now())?;
            log = self
                .shared
                .changed
                .wait_timeout(log, remaining.min(STOP_CHECK * 5))
                .ok()?
                .0;
        }
    }
}

/// The frames that have reported in `events`: the top document, and every
/// child frame that announced itself with a `<frame>:loaded` event.
fn frames_reported(events: &[String]) -> usize {
    let children: std::collections::BTreeSet<&str> = events
        .iter()
        .filter_map(|event| event.strip_suffix(":loaded"))
        .collect();
    1 + children.len()
}

impl Witness for FixtureServer {
    /// Asks the page for its event log. Each event is prefixed with the name
    /// of the frame it happened in. A `None` means the page is not loaded, is
    /// busy, or is blocked, or that fewer than `frames` frames have loaded,
    /// and the caller must treat the trial as unverified.
    fn collect(&self, token: &str, frames: usize, timeout: Duration) -> Option<Vec<String>> {
        let until = Instant::now() + timeout;
        loop {
            let events = self.flush(token, until)?;
            if frames_reported(&events) >= frames {
                return Some(events);
            }
            // Some frames are still loading. Ask again shortly.
            if until.saturating_duration_since(Instant::now()) < STOP_CHECK * 5 {
                return None;
            }
            thread::sleep(STOP_CHECK * 5);
        }
    }

    fn left(&self, token: &str, timeout: Duration) -> Option<Vec<String>> {
        let until = Instant::now() + timeout;
        let mut log = self.shared.log.lock().ok()?;
        loop {
            if let Some(events) = log.tokens.get(token).and_then(|entry| entry.left.clone()) {
                return Some(events);
            }
            let remaining = until.checked_duration_since(Instant::now())?;
            log = self
                .shared
                .changed
                .wait_timeout(log, remaining.min(STOP_CHECK * 5))
                .ok()?
                .0;
        }
    }

    fn request(&self, id: &str) -> Option<Request> {
        self.shared.log.lock().ok()?.requests.get(id).copied()
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        if shared.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            // Bounded, because this write happens on the accept thread.
            if stream.set_write_timeout(Some(STOP_CHECK * 5)).is_ok() {
                let _ = Response::new("503 Service Unavailable", "busy").write(stream, false);
            }
            continue;
        }
        // A slow or held response must not delay the others, so every
        // connection gets its own thread.
        let for_conn = Arc::clone(shared);
        let spawned = thread::Builder::new()
            .name("fixture-conn".into())
            .spawn(move || {
                let _ = serve(stream, &for_conn);
                for_conn.connections.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Reads the request line and any body under a total deadline and size caps.
fn read_request(stream: &mut TcpStream) -> io::Result<(String, String)> {
    let until = Instant::now() + READ_DEADLINE;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut read_more = |bytes: &mut Vec<u8>| -> io::Result<()> {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "request not received",
            ));
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(&mut chunk)? {
            0 => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before the request ended",
            )),
            n => {
                bytes.extend_from_slice(&chunk[..n]);
                Ok(())
            }
        }
    };
    let head_end = loop {
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if bytes.len() > MAX_HEAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
        read_more(&mut bytes)?;
    };
    let head = String::from_utf8_lossy(&bytes[..head_end]).into_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request body too large",
        ));
    }
    while bytes.len() < head_end + length {
        read_more(&mut bytes)?;
    }
    let body = String::from_utf8_lossy(&bytes[head_end..head_end + length]).into_owned();
    Ok((head.lines().next().unwrap_or_default().to_owned(), body))
}

fn serve(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    let (request_line, body) = read_request(&mut stream)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let response = if matches!(method, "GET" | "HEAD" | "POST") {
        respond(method, target, &body, shared)
    } else {
        Response::new("405 Method Not Allowed", "method not allowed")
    };
    response.write(stream, method == "HEAD")
}

struct Response {
    redirect_port: Option<u16>,
    status: &'static str,
    content_type: &'static str,
    body: String,
    /// Sends `Cache-Control: no-store`, as many real API responses do.
    no_store: bool,
}

impl Response {
    fn new(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            redirect_port: None,
            content_type: HTML,
            body: body.into(),
            no_store: false,
        }
    }

    fn write(&self, mut stream: TcpStream, head_only: bool) -> io::Result<()> {
        let cache = if self.no_store {
            "Cache-Control: no-store\r\n"
        } else {
            ""
        };
        let location = self
            .redirect_port
            .map(|port| format!("Location: http://127.0.0.1:{port}/\r\n"))
            .unwrap_or_default();
        let head = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{cache}{location}Connection: close\r\n\r\n",
            self.status,
            self.content_type,
            self.body.len()
        );
        stream.write_all(head.as_bytes())?;
        if !head_only {
            stream.write_all(self.body.as_bytes())?;
        }
        stream.flush()
    }
}

/// The value of query parameter `name`, percent-decoded.
fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| percent_decode(value))
    })
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Sleeps for `delay`, returning early if the server is stopping.
fn interruptible_sleep(delay: Duration, shared: &Shared) {
    let until = Instant::now() + delay;
    while !shared.stop.load(Ordering::SeqCst) {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        thread::sleep(remaining.min(STOP_CHECK));
    }
}

/// Routes one request.
///
/// - `/slow?ms=<n>[&cache=no-store]` answers after `n` milliseconds.
/// - `/poll?t=<token>&f=top` is held until the harness asks for events.
/// - `POST /log?t=<token>&f=top&g=<generation>` delivers a page's event log
///   as the request body. `g` is the flush request being answered, or `leave`.
/// - `/mark` answers at once. With an `id` it only serves to be logged.
/// - `/nest.html?level=<n>` is a page that embeds the next nesting level.
///
/// Any request with an `id` parameter is entered in the request log, with the
/// time it arrived and the time its response was ready.
fn respond(method: &str, target: &str, body: &str, shared: &Shared) -> Response {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let id = param(query, "id");
    let note = |arrived: Instant, answered: Option<Instant>| {
        if let (Some(id), Ok(mut log)) = (&id, shared.log.lock()) {
            log.requests
                .insert(id.clone(), Request { arrived, answered });
        }
    };
    let arrived = Instant::now();
    note(arrived, None);
    let posted = method == "POST";
    let response = match path {
        "/log" if posted => log(query, body, shared),
        "/mark" => Response::new("200 OK", "ok"),
        _ if posted => Response::new("405 Method Not Allowed", "method not allowed"),
        "/slow" => slow(query, shared),
        "/refuse" => {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, shared.refused_port));
            if !matches!(TcpStream::connect_timeout(&addr,READ_DEADLINE),Err(e) if e.kind()==io::ErrorKind::ConnectionRefused)
            {
                // Leave the request unanswered in the witness. No proof of
                // connection refusal means this trial cannot be judged.
                return Response::new("503 Service Unavailable", "refusal unavailable");
            }
            Response {
                redirect_port: Some(shared.refused_port),
                no_store: true,
                ..Response::new("302 Found", "")
            }
        }
        "/poll" => poll(query, shared),
        "/big.html" => Response::new("200 OK", catalog_page()),
        "/nest.html" => Response::new("200 OK", nest_page(query)),
        _ => match PAGES.iter().find(|(name, _, _)| *name == path) {
            Some((_, content_type, body)) => Response {
                content_type,
                ..Response::new("200 OK", body.replace("{{PORT}}", &shared.port.to_string()))
            },
            None => Response::new("404 Not Found", "not found"),
        },
    };
    note(arrived, Some(Instant::now()));
    response
}

fn slow(query: &str, shared: &Shared) -> Response {
    let delay = param(query, "ms")
        .and_then(|ms| ms.parse::<u64>().ok())
        .map_or(Duration::from_secs(5), Duration::from_millis)
        .min(MAX_SLOW);
    interruptible_sleep(delay, shared);
    Response {
        no_store: param(query, "cache").as_deref() == Some("no-store"),
        ..Response::new(
            "200 OK",
            if param(query, "t").is_some() {
                "<!doctype html><script src='/t.js'></script><title>Slow</title><h1>Slow page</h1><p id=\"out\">UPDATED</p><script>ev('loaded:slow')</script>"
            } else {
                "<!doctype html><title>Slow</title><h1>Slow page</h1><p id=\"out\">UPDATED</p>"
            },
        )
    }
}

fn poll(query: &str, shared: &Shared) -> Response {
    let Some(token) = param(query, "t") else {
        return Response::new("400 Bad Request", "t is required");
    };
    let until = Instant::now() + POLL_HOLD;
    let Ok(mut log) = shared.log.lock() else {
        return Response::new("500 Internal Server Error", "log unavailable");
    };
    loop {
        let entry = log.tokens.entry(token.clone()).or_default();
        if entry.answered < entry.flush {
            return Response::new("200 OK", format!("flush:{}", entry.flush));
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() || shared.stop.load(Ordering::SeqCst) {
            return Response::new("200 OK", "wait");
        }
        match shared
            .changed
            .wait_timeout(log, remaining.min(STOP_CHECK * 5))
        {
            Ok((guard, _)) => log = guard,
            Err(_) => return Response::new("500 Internal Server Error", "log unavailable"),
        }
    }
}

fn log(query: &str, body: &str, shared: &Shared) -> Response {
    let (Some(token), Some(generation)) = (param(query, "t"), param(query, "g")) else {
        return Response::new("400 Bad Request", "t and g are required");
    };
    let events: Vec<String> = body
        .split(',')
        .filter(|event| !event.is_empty())
        .map(str::to_owned)
        .collect();
    if let Ok(mut log) = shared.log.lock() {
        let entry = log.tokens.entry(token).or_default();
        if generation == "leave" {
            entry.left = Some(events);
        } else if generation.parse() == Ok(entry.flush) {
            // Only the answer to the newest request counts. A reply to an
            // older one may predate what the harness is asking about.
            entry.events = events;
            entry.answered = entry.flush;
        }
        shared.changed.notify_all();
    }
    Response::new("200 OK", "ok")
}

/// One level of the frame-nesting fixture. Level 0 is the top document and
/// each level up to [`NEST_DEPTH`] embeds the next in an iframe.
fn nest_page(query: &str) -> String {
    let level = param(query, "level")
        .and_then(|l| l.parse::<u32>().ok())
        .unwrap_or(0)
        .min(NEST_DEPTH);
    // The token is reflected into markup, so it is cut down to safe characters.
    let token: String = param(query, "t")
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let body = if level == 0 {
        "<h1>Nested frames</h1>".to_owned()
    } else {
        format!(
            "<button id=\"level-{level}\" onclick=\"ev('handler:level-{level}')\">Level {level} button</button>"
        )
    };
    let child = if level < NEST_DEPTH {
        let next = level + 1;
        format!(
            "<iframe title=\"Level {next}\" width=\"{w}\" height=\"{h}\" src=\"/nest.html?level={next}&t={token}&f=level{next}\"></iframe>",
            w = 700 - 60 * next,
            h = 420 - 60 * next,
        )
    } else {
        String::new()
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Nest {level}</title></head><body><script src=\"/t.js\"></script>{body}{child}</body></html>"
    )
}

/// A long, regular page for measuring snapshot size and latency on large trees.
fn catalog_page() -> String {
    let mut rows = String::new();
    for i in 1..=CATALOG_ROWS {
        let cents = i * 317;
        rows.push_str(&format!(
            "<tr><td>{i}</td><td><a href=\"/item/{i}\">Item {i} — Widget model {model}</a></td><td>${dollars}.{rem:02}</td><td><button aria-label=\"Add item {i} to cart\">Add</button></td><td><div><div><span>In stock: {stock}</span></div></div></td></tr>",
            model = i * 7 % 97,
            dollars = cents / 100,
            rem = cents % 100,
            stock = i % 13,
        ));
    }
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Catalog — Bench</title></head><body><header><nav><a href=\"/signup.html\">Sign up</a> <a href=\"/spa.html\">SPA</a></nav><input type=\"search\" aria-label=\"Search catalog\"></header><main><h1>Catalog</h1><table><thead><tr><th>#</th><th>Name</th><th>Price</th><th>Cart</th><th>Stock</th></tr></thead><tbody>{rows}</tbody></table></main><footer><a href=\"/terms\">Terms</a></footer></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(server: &FixtureServer, target: &str) -> (String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("timeout");
        write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read");
        let (head, body) = response.split_once("\r\n\r\n").expect("header terminator");
        (head.to_owned(), body.to_owned())
    }

    fn get(server: &FixtureServer, target: &str) -> (String, String) {
        let (head, body) = fetch(server, target);
        (head.lines().next().unwrap_or_default().to_owned(), body)
    }

    #[test]
    fn serves_embedded_pages_and_rejects_unknown_paths() {
        let server = FixtureServer::start().expect("start");
        let (status, body) = get(&server, "/signup.html?t=abc");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(body.contains("Create account"), "{body}");
        let (head, body) = fetch(&server, "/t.js");
        assert!(head.contains("Content-Type: text/javascript"), "{head}");
        assert!(body.contains("/poll?") && body.contains("sendBeacon"));
        assert_eq!(get(&server, "/missing.html").0, "HTTP/1.1 404 Not Found");
        assert_eq!(get(&server, "/../Cargo.toml").0, "HTTP/1.1 404 Not Found");
    }

    #[test]
    fn refusal_redirect_reserves_an_unlistened_loopback_port() {
        let server = FixtureServer::start().expect("start");
        let (head, _) = fetch(&server, "/refuse?id=refused");
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, server.shared.refused_port));
        assert!(head.starts_with("HTTP/1.1 302 Found"));
        assert!(head.contains(&format!("Location: http://{address}/")));
        assert!(server.request("refused").unwrap().answered.is_some());
        assert_eq!(
            TcpStream::connect_timeout(&address, READ_DEADLINE)
                .unwrap_err()
                .kind(),
            io::ErrorKind::ConnectionRefused
        );
    }

    #[test]
    fn frames_page_points_its_cross_origin_frame_at_this_server() {
        let server = FixtureServer::start().expect("start");
        let (_, body) = get(&server, "/frames.html");
        let expected = format!("http://localhost:{}/xo.html", server.port());
        assert!(body.contains(&expected), "{body}");
        assert!(!body.contains("{{PORT}}"));
    }

    #[test]
    fn nesting_page_embeds_the_next_level_until_the_deepest() {
        let server = FixtureServer::start().expect("start");
        let (_, top) = get(&server, "/nest.html?level=0&t=tok");
        assert!(
            top.contains("src=\"/nest.html?level=1&t=tok&f=level1\""),
            "{top}"
        );
        assert!(!top.contains("<button"));
        let (_, third) = get(&server, "/nest.html?level=3&t=tok");
        assert!(third.contains("Level 3 button") && third.contains("level=4"));
        let (_, last) = get(&server, &format!("/nest.html?level={NEST_DEPTH}&t=tok"));
        assert!(last.contains("Level 5 button") && !last.contains("<iframe"));
        let (_, odd) = get(&server, "/nest.html?level=1&t=%22%3E%3Cscript%3Ex");
        assert!(!odd.contains("\"><script>x"), "{odd}");
    }

    #[test]
    fn catalog_page_has_one_row_per_item() {
        let server = FixtureServer::start().expect("start");
        let (status, body) = get(&server, "/big.html");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(body.matches("<tr><td>").count(), CATALOG_ROWS);
        assert!(body.contains("Add item 300 to cart"));
    }

    #[test]
    fn slow_endpoint_delays_only_its_own_connection_and_logs_the_request() {
        let server = FixtureServer::start().expect("start");
        assert_eq!(server.request("r1"), None);
        let port = server.port();
        let slow = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            write!(stream, "GET /slow?ms=400&id=r1 HTTP/1.1\r\n\r\n").expect("write");
            let started = Instant::now();
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read");
            (started.elapsed(), response)
        });
        let started = Instant::now();
        assert_eq!(get(&server, "/spa.html").0, "HTTP/1.1 200 OK");
        assert!(started.elapsed() < Duration::from_millis(300));
        let (elapsed, response) = slow.join().expect("slow thread");
        assert!(elapsed >= Duration::from_millis(380), "{elapsed:?}");
        assert!(response.contains("id=\"out\">UPDATED"));
        let seen = server.request("r1").expect("logged");
        let answered = seen.answered.expect("answered");
        assert!(answered.duration_since(seen.arrived) >= Duration::from_millis(380));
    }

    #[test]
    fn any_request_with_an_id_is_logged_and_one_without_is_not() {
        let server = FixtureServer::start().expect("start");
        assert_eq!(get(&server, "/warm.html?id=g7").0, "HTTP/1.1 200 OK");
        assert_eq!(get(&server, "/mark?id=wedge-t1").0, "HTTP/1.1 200 OK");
        assert_eq!(get(&server, "/warm.html").0, "HTTP/1.1 200 OK");
        assert!(server.request("g7").is_some_and(|r| r.answered.is_some()));
        assert!(server.request("wedge-t1").is_some());
        assert_eq!(server.request("g8"), None);
        assert_eq!(server.request(""), None);
    }

    #[test]
    fn only_the_no_store_variant_of_the_slow_endpoint_forbids_caching() {
        let server = FixtureServer::start().expect("start");
        assert!(!fetch(&server, "/slow?ms=1").0.contains("Cache-Control"));
        let (head, _) = fetch(&server, "/slow?ms=1&cache=no-store");
        assert!(head.contains("Cache-Control: no-store"), "{head}");
        assert!(!fetch(&server, "/signup.html").0.contains("Cache-Control"));
    }

    fn request(port: u16, method: &str, target: &str, body: &str) -> Option<String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
        write!(
            stream,
            "{method} {target} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .ok()?;
        let mut response = String::new();
        stream.read_to_string(&mut response).ok()?;
        Some(response)
    }

    /// Plays the part of `t.js` in a top document: hold a poll, then post the
    /// log under the generation the server named, as often as it asks.
    fn page(port: u16, token: &'static str, events: &'static str) {
        thread::spawn(move || {
            for _ in 0..20 {
                let Some(answer) = request(port, "GET", &format!("/poll?t={token}&f=top"), "")
                else {
                    return;
                };
                if let Some((_, generation)) = answer.rsplit_once("flush:") {
                    request(
                        port,
                        "POST",
                        &format!("/log?t={token}&f=top&g={generation}"),
                        events,
                    );
                }
            }
        });
    }

    #[test]
    fn collect_returns_the_events_the_page_reports_in_order() {
        let server = FixtureServer::start().expect("start");
        page(
            server.port(),
            "trial1",
            "inner:loaded,top:click:noop,inner:handler:inner",
        );
        thread::sleep(Duration::from_millis(150));
        let events = server
            .collect("trial1", 2, Duration::from_secs(5))
            .expect("events");
        assert_eq!(
            events,
            ["inner:loaded", "top:click:noop", "inner:handler:inner"]
        );
        // The page keeps answering, so a second collection also works.
        assert!(
            server
                .collect("trial1", 1, Duration::from_secs(5))
                .is_some()
        );
    }

    #[test]
    fn collect_is_unverified_when_the_page_or_a_frame_does_not_answer() {
        let server = FixtureServer::start().expect("start");
        let started = Instant::now();
        // No page ever loaded with this token.
        assert_eq!(
            server.collect("absent", 1, Duration::from_millis(200)),
            None
        );
        // The top document answers, but a second frame never loaded.
        page(server.port(), "partial", "top:click:noop");
        thread::sleep(Duration::from_millis(150));
        assert_eq!(
            server.collect("partial", 2, Duration::from_millis(500)),
            None
        );
        assert!(
            server
                .collect("partial", 1, Duration::from_secs(5))
                .is_some()
        );
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn a_reply_to_an_older_request_is_not_taken_for_the_newest() {
        let server = FixtureServer::start().expect("start");
        let port = server.port();
        // The harness asks. Nobody answers in time, so the request lapses.
        assert_eq!(server.collect("late", 1, Duration::from_millis(100)), None);
        // The harness asks again, which is generation 2 or later. While it
        // waits, the reply to generation 1 turns up with an older log.
        let stale = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            request(port, "POST", "/log?t=late&f=top&g=1", "top:click:old")
        });
        assert_eq!(server.collect("late", 1, Duration::from_millis(400)), None);
        assert!(stale.join().expect("thread").is_some());
        // Garbage generations are ignored too.
        request(port, "POST", "/log?t=late&f=top&g=x", "top:click:old");
        assert_eq!(server.collect("late", 1, Duration::from_millis(100)), None);
    }

    #[test]
    fn a_leave_mode_page_reports_once_as_it_is_left() {
        let server = FixtureServer::start().expect("start");
        assert_eq!(server.left("warm1", Duration::from_millis(100)), None);
        let port = server.port();
        let leaving = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            request(
                port,
                "POST",
                "/log?t=warm1&f=top&g=leave",
                "top:click:counter,top:value:name:w0,top:click:counter",
            )
        });
        // The witness waits for the report instead of reading too early.
        let events = server.left("warm1", Duration::from_secs(5)).expect("left");
        assert_eq!(
            events,
            [
                "top:click:counter",
                "top:value:name:w0",
                "top:click:counter"
            ]
        );
        assert!(leaving.join().expect("thread").is_some());
        // A leave report does not answer a flush request.
        assert_eq!(server.collect("warm1", 1, Duration::from_millis(100)), None);
        // A log is only accepted by POST.
        assert!(
            request(port, "GET", "/log?t=x&f=top&g=leave", "")
                .is_some_and(|r| r.starts_with("HTTP/1.1 404"))
        );
    }

    #[test]
    fn frames_are_counted_from_their_loaded_reports() {
        let events = |list: &[&str]| list.iter().map(|e| (*e).to_owned()).collect::<Vec<_>>();
        assert_eq!(frames_reported(&[]), 1);
        assert_eq!(
            frames_reported(&events(&[
                "level1:loaded",
                "level2:loaded",
                "level1:loaded",
                "top:click:x"
            ])),
            3
        );
    }

    #[test]
    fn an_oversized_body_is_refused() {
        let server = FixtureServer::start().expect("start");
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).expect("connect");
        write!(
            stream,
            "POST /log?t=big&f=top&g=leave HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        )
        .expect("write");
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        assert!(response.is_empty(), "{response}");
        assert_eq!(server.left("big", Duration::from_millis(50)), None);
    }

    #[test]
    fn an_incomplete_request_is_dropped_at_the_read_deadline() {
        let server = FixtureServer::start().expect("start");
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).expect("connect");
        stream
            .write_all(b"GET /signup.html HTTP/1.1\r\n")
            .expect("write");
        stream
            .set_read_timeout(Some(READ_DEADLINE + Duration::from_secs(3)))
            .expect("timeout");
        let started = Instant::now();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        assert!(started.elapsed() < READ_DEADLINE + Duration::from_secs(2));
        assert!(response.is_empty(), "{response}");
        // The server still serves other clients.
        assert_eq!(get(&server, "/spa.html").0, "HTTP/1.1 200 OK");
    }

    #[test]
    fn stop_is_bounded_and_releases_held_requests() {
        // Asserting on the port after shutdown would race with other tests,
        // which can be handed the freed port. The accept thread ending is the
        // fact that matters, because it owns the listener.
        let mut server = FixtureServer::start().expect("start");
        let port = server.port();
        let held = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            write!(stream, "GET /slow?ms=60000 HTTP/1.1\r\n\r\n").expect("write");
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
        });
        thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        assert!(server.stop(), "accept thread did not end");
        assert!(started.elapsed() < STOP_DEADLINE);
        held.join().expect("held request thread");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "slow request outlived the server"
        );
        // A second stop, as `Drop` will perform, is a no-op.
        assert!(server.stop());
    }

    #[test]
    fn query_parameters_are_percent_decoded() {
        assert_eq!(param("t=a%3Ab&f=top", "t").as_deref(), Some("a:b"));
        assert_eq!(param("e=x%2Cy+z", "e").as_deref(), Some("x,y z"));
        assert_eq!(param("t=1", "missing"), None);
        assert_eq!(percent_decode("100%"), "100%");
    }
}
