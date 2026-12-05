//! Real-browser lifecycle probe. The transport in this file is test-only.
#[path = "../src/browser/mod.rs"]
mod browser;
#[path = "../src/platform/mod.rs"]
mod platform;

use browser::{DevToolsEndpoint, DiscoverOpts, LaunchFailure, LaunchOpts, discover, launch};
use serde_json::{Value, json};
use std::env;
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

#[test]
fn browser_launch() {
    let exe = match discover(&DiscoverOpts {
        path: None,
        kind: None,
    }) {
        Ok(exe) => exe,
        Err(error)
            if matches!(
                error.failure,
                LaunchFailure::Discovery(browser::DiscoveryError::NotFound(None))
            ) && env::var_os("SNAP_REQUIRE_BROWSER_E2E").is_none() =>
        {
            eprintln!(
                "SKIP browser_launch: no supported browser found; set SNAP_BROWSER_PATH to run the real probe"
            );
            return;
        }
        Err(error) => panic!("browser discovery failed: {error}"),
    };
    let opts = LaunchOpts {
        headed: false,
        viewport: Some((1000, 700)),
        session: "p106-e2e",
    };
    let mut browser = launch(&exe, &opts, Instant::now() + Duration::from_secs(20)).unwrap();
    let profile = browser.profile_path().to_owned();
    assert!(profile.join("DevToolsActivePort").is_file());
    assert!(browser.pid().is_some());

    let probe_deadline = Instant::now() + Duration::from_secs(2);
    let mut socket =
        connect(browser.endpoint(), probe_deadline).expect("loopback WebSocket handshake");
    let version = cdp(&mut socket, 1, "Browser.getVersion").expect("version reply");
    let product = version["product"].as_str().expect("browser product");
    let protocol = version["protocolVersion"]
        .as_str()
        .expect("CDP protocol version");
    assert!(!product.is_empty());

    let started = Instant::now();
    let report = run_shutdown(browser.shutdown(
        started + Duration::from_secs(6),
        async |_, deadline| {
            assert!(deadline <= started + Duration::from_millis(2100));
            socket.get_mut().deadline = deadline;
            cdp(&mut socket, 2, "Browser.close").map(|_| ())
        },
    ));
    assert!(
        report.root_exited_before_escalation,
        "root had not exited following Browser.close: {report:?}"
    );
    assert_clean(&report, &profile);
    // A browser may close the socket without sending the acknowledgment.
    let close = match report.close {
        Some(Ok(())) => "acknowledged",
        Some(Err(ref error)) if error.kind() == io::ErrorKind::ConnectionAborted => {
            "disconnected before acknowledgement"
        }
        _ => panic!("missing Browser.close attempt: {report:?}"),
    };
    eprintln!(
        "{product} CDP {protocol}: Browser.close {close}, root exited before escalation, process={:?}, profile removed in {:?}",
        report.process,
        started.elapsed()
    );

    let mut fallback = launch(&exe, &opts, Instant::now() + Duration::from_secs(20)).unwrap();
    let fallback_profile = fallback.profile_path().to_owned();
    assert_ne!(profile, fallback_profile);
    let report = run_shutdown(
        fallback.shutdown(Instant::now() + Duration::from_secs(6), async |_, _| {
            Err(io::Error::other("simulated CDP failure"))
        }),
    );
    assert!(matches!(report.close, Some(Err(_))));
    assert!(!report.root_exited_before_escalation);
    assert_clean(&report, &fallback_profile);
    eprintln!(
        "Fallback after simulated CDP failure: process={:?}, profile removed",
        report.process
    );

    let repeat = run_shutdown(fallback.shutdown(
        Instant::now() + Duration::from_secs(1),
        async |_, _| {
            panic!("completed teardown retried Browser.close");
        },
    ));
    assert_clean(&repeat, &fallback_profile);
}

fn run_shutdown(future: impl Future<Output = browser::ShutdownReport>) -> browser::ShutdownReport {
    // Test CDP I/O is synchronous and deadline-bounded, so this future is
    // ready in one poll. The real CDP caller can await its own async I/O.
    let Poll::Ready(report) = std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("test shutdown unexpectedly yielded");
    };
    report
}

fn assert_clean(report: &browser::ShutdownReport, profile: &std::path::Path) {
    assert!(
        matches!(report.process, Ok(outcome) if outcome != platform::KillOutcome::Incomplete),
        "{report:?}"
    );
    assert!(matches!(report.profile, Some(Ok(()))), "{report:?}");
    assert!(!profile.exists());
}

fn connect(
    endpoint: &DevToolsEndpoint,
    deadline: Instant,
) -> io::Result<WebSocket<DeadlineStream>> {
    let socket = TcpStream::connect_timeout(&endpoint.addr().into(), remaining(deadline)?)?;
    let url = format!("ws://{}{}", endpoint.addr(), endpoint.path());
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_frame_size(Some(65_536))
        .max_message_size(Some(65_536));
    tungstenite::client::client_with_config(url, DeadlineStream { socket, deadline }, Some(config))
        .map(|(socket, _)| socket)
        .map_err(|_| io::Error::other("DevTools WebSocket handshake failed"))
}

fn cdp(socket: &mut WebSocket<DeadlineStream>, id: u64, method: &str) -> io::Result<Value> {
    socket
        .send(Message::Text(
            json!({"id": id, "method": method}).to_string().into(),
        ))
        .map_err(io_error)?;
    loop {
        let message = socket.read().map_err(io_error)?;
        if message.is_close() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if let Message::Text(text) = message {
            let reply: Value = serde_json::from_str(text.as_str())?;
            if reply["id"].as_u64() == Some(id) {
                return reply
                    .get("result")
                    .cloned()
                    .ok_or_else(|| io::Error::other("CDP error reply"));
            }
        }
    }
}

fn io_error(error: tungstenite::Error) -> io::Error {
    match error {
        tungstenite::Error::ConnectionClosed
        | tungstenite::Error::AlreadyClosed
        | tungstenite::Error::Protocol(
            tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
        ) => io::ErrorKind::ConnectionAborted.into(),
        tungstenite::Error::Io(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
            ) =>
        {
            io::ErrorKind::ConnectionAborted.into()
        }
        tungstenite::Error::Io(error) => error,
        _ => io::Error::other("DevTools WebSocket probe failed"),
    }
}

struct DeadlineStream {
    socket: TcpStream,
    deadline: Instant,
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(remaining)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.socket
            .set_read_timeout(Some(remaining(self.deadline)?))?;
        self.socket.read(buffer)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.socket
            .set_write_timeout(Some(remaining(self.deadline)?))?;
        self.socket.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
