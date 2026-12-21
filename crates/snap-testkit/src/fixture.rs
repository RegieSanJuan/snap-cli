//! Offline HTML fixtures and the loopback server that serves them.
//!
//! The server binds an ephemeral port on `127.0.0.1`, serves only the pages
//! embedded in this crate, and stops when the [`FixtureServer`] is dropped.
//! Nothing it serves depends on the public internet.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Longest delay the `/slow` endpoint will honor.
const MAX_SLOW: Duration = Duration::from_secs(120);
/// Rows in the generated catalog page used for output-size measurements.
const CATALOG_ROWS: usize = 300;

const PAGES: &[(&str, &str)] = &[
    ("/signup.html", include_str!("../fixtures/signup.html")),
    ("/traps.html", include_str!("../fixtures/traps.html")),
    ("/spa.html", include_str!("../fixtures/spa.html")),
    ("/fresh.html", include_str!("../fixtures/fresh.html")),
    ("/frames.html", include_str!("../fixtures/frames.html")),
    ("/inner.html", include_str!("../fixtures/inner.html")),
    ("/inner2.html", include_str!("../fixtures/inner2.html")),
    ("/xo.html", include_str!("../fixtures/xo.html")),
];

/// A loopback HTTP server for the benchmark and end-to-end fixtures.
#[derive(Debug)]
pub struct FixtureServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl FixtureServer {
    /// Starts the server on an ephemeral loopback port.
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let accept = {
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("fixture-accept".into())
                .spawn(move || accept_loop(&listener, &stop, addr.port()))?
        };
        Ok(Self {
            addr,
            stop,
            accept: Some(accept),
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
}

impl FixtureServer {
    /// Stops accepting connections and waits for the accept thread, which owns
    /// the listening socket, to end.
    fn stop(&mut self) {
        let Some(handle) = self.accept.take() else {
            return;
        };
        self.stop.store(true, Ordering::SeqCst);
        // Unblock the accept call so the thread can observe the stop flag.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        let _ = handle.join();
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: &TcpListener, stop: &AtomicBool, port: u16) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        // Each connection is short and independent. A slow response must not
        // delay the others, so every connection gets its own thread.
        let _ = thread::Builder::new()
            .name("fixture-conn".into())
            .spawn(move || {
                let _ = serve(stream, port);
            });
    }
}

fn serve(stream: TcpStream, port: u16) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Drain the headers. The fixtures never need them.
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" || header == "\n" {
            break;
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let response = if method == "GET" || method == "HEAD" {
        respond(target, port)
    } else {
        Response::new("405 Method Not Allowed", "method not allowed")
    };
    response.write(stream, method == "HEAD")
}

struct Response {
    status: &'static str,
    body: String,
    /// Sends `Cache-Control: no-store`, as many real API responses do.
    no_store: bool,
}

impl Response {
    fn new(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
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
        let head = format!(
            "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n{cache}Connection: close\r\n\r\n",
            self.status,
            self.body.len()
        );
        stream.write_all(head.as_bytes())?;
        if !head_only {
            stream.write_all(self.body.as_bytes())?;
        }
        stream.flush()
    }
}

/// Routes one request.
///
/// `/slow?ms=<n>` answers after `n` milliseconds. Adding `&cache=no-store`
/// marks that answer uncacheable, which changes how long some tools wait
/// after an action that triggers the request.
fn respond(target: &str, port: u16) -> Response {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path == "/slow" {
        let delay = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("ms="))
            .and_then(|ms| ms.parse::<u64>().ok())
            .map_or(Duration::from_secs(5), Duration::from_millis);
        thread::sleep(delay.min(MAX_SLOW));
        let body = "<!doctype html><title>Slow</title><h1>Slow page</h1>";
        return Response {
            no_store: query.split('&').any(|pair| pair == "cache=no-store"),
            ..Response::new("200 OK", body)
        };
    }
    if path == "/big.html" {
        return Response::new("200 OK", catalog_page());
    }
    match PAGES.iter().find(|(name, _)| *name == path) {
        Some((_, html)) => Response::new("200 OK", html.replace("{{PORT}}", &port.to_string())),
        None => Response::new("404 Not Found", "not found"),
    }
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
    use std::io::Read;
    use std::time::Instant;

    fn fetch(server: &FixtureServer, target: &str) -> (String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port())).expect("connect");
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
    fn only_the_no_store_variant_of_the_slow_endpoint_forbids_caching() {
        let server = FixtureServer::start().expect("start");
        let (head, _) = fetch(&server, "/slow?ms=1");
        assert!(!head.contains("Cache-Control"), "{head}");
        let (head, body) = fetch(&server, "/slow?ms=1&cache=no-store");
        assert!(head.contains("Cache-Control: no-store"), "{head}");
        assert!(body.contains("Slow page"));
        let (head, _) = fetch(&server, "/signup.html");
        assert!(!head.contains("Cache-Control"), "{head}");
    }

    #[test]
    fn serves_embedded_pages_and_rejects_unknown_paths() {
        let server = FixtureServer::start().expect("start");
        let (status, body) = get(&server, "/signup.html");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(body.contains("Create account"), "{body}");
        let (status, _) = get(&server, "/missing.html");
        assert_eq!(status, "HTTP/1.1 404 Not Found");
        let (status, _) = get(&server, "/../Cargo.toml");
        assert_eq!(status, "HTTP/1.1 404 Not Found");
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
    fn catalog_page_has_one_row_per_item() {
        let server = FixtureServer::start().expect("start");
        let (status, body) = get(&server, "/big.html");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(body.matches("<tr><td>").count(), CATALOG_ROWS);
        assert!(body.contains("Add item 300 to cart"));
    }

    #[test]
    fn slow_endpoint_delays_only_its_own_connection() {
        let server = FixtureServer::start().expect("start");
        let port = server.port();
        let slow = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            write!(stream, "GET /slow?ms=400 HTTP/1.1\r\n\r\n").expect("write");
            let started = Instant::now();
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read");
            (started.elapsed(), response)
        });
        let started = Instant::now();
        let (status, _) = get(&server, "/spa.html");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(started.elapsed() < Duration::from_millis(300));
        let (elapsed, response) = slow.join().expect("slow thread");
        assert!(elapsed >= Duration::from_millis(380), "{elapsed:?}");
        assert!(response.contains("Slow page"));
    }

    #[test]
    fn stop_ends_the_accept_thread_that_owns_the_listener() {
        // Asserting on the port after shutdown would race with other tests,
        // which can be handed the freed port. The thread ending is the fact
        // that matters: it owns the listener, so the socket closes with it.
        let mut server = FixtureServer::start().expect("start");
        let started = Instant::now();
        server.stop();
        assert!(server.accept.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        // A second stop, as `Drop` will perform, is a no-op.
        server.stop();
    }
}
