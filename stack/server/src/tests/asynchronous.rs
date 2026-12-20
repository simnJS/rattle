//! `serve_async` over real loopback sockets: connections that stall hold up
//! no other, and every handler runs on the server's one thread; the
//! refusals of `serve`; one answer for each connection, which closes it; the
//! connection limit; and the timeouts, for a client that sends nothing, one
//! that trickles its request and one that does not read its answer.

use super::{status, HEAVY};
use crate::asynchronous::serve_with;
use crate::{serve_async, Call, Handler, CONTINUE, MAX_BODY, MAX_CONNECTIONS, TIMEOUT};
use http::request::MAX_HEAD;
use http::response::Response;
use http::router::Router;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::{sleep, ThreadId};
use std::time::{Duration, Instant};

/// The longest a test waits for an answer: a server that keeps a connection
/// it should have answered or closed fails the test instead of hanging it.
const WAIT: Duration = Duration::from_secs(5);

/// The length of the body of `GET /big`: more than the socket buffers of
/// both ends hold, so a client that does not read keeps it from being sent.
const BIG: usize = 32 << 20;

const CT: &str = "Content-Type: text/plain; charset=utf-8\r\n";

/// The threads that the handlers of `/echo` and `/hi` ran on.
type Seen = Arc<Mutex<Vec<ThreadId>>>;

fn router(seen: &Seen) -> Router<Handler> {
    let note = |seen: &Seen| {
        let seen = Arc::clone(seen);
        move || seen.lock().unwrap().push(std::thread::current().id())
    };
    let (echo, hi) = (note(seen), note(seen));
    Router::new()
        .route("POST", "/echo/:name", Box::new(move |call: &Call| {
            echo();
            Response::text(200, &format!("{} {}", call.param("name").unwrap(), String::from_utf8_lossy(call.body)))
        }) as Handler)
        .route("GET", "/hi", Box::new(move |_: &Call| {
            hi();
            Response::text(200, "hi")
        }) as Handler)
        .route("GET", "/who", Box::new(|call: &Call| Response::text(200, &format!("{:?}", call.peer))) as Handler)
        .route("GET", "/panic", Box::new(|_: &Call| -> Response { panic!("handler bug") }) as Handler)
        .route("GET", "/stream", Box::new(|_: &Call| Response::streaming(200, std::iter::once(Ok(b"piece".to_vec())))) as Handler)
        .route("GET", "/switch", Box::new(|_: &Call| Response::new(101).switching(|_, _| {})) as Handler)
        .route("GET", "/big", Box::new(|_: &Call| {
            let mut big = Response::new(200);
            big.body = vec![b'x'; BIG];
            big
        }) as Handler)
}

/// Starts the server on a thread of its own, the only thread it runs on,
/// with `TIMEOUT` or a shorter `limit`: its address, and that thread.
fn start(router: Router<Handler>, limit: Option<Duration>) -> (SocketAddr, ThreadId) {
    let listener = runtime::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || match limit {
        None => runtime::block_on(serve_async(listener, router)),
        Some(limit) => runtime::block_on(serve_with(listener, router, limit)),
    });
    (address, server.thread().id())
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream
}

/// What the server sends until it closes the connection.
fn rest(stream: &mut TcpStream) -> String {
    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("the connection was neither answered nor closed in time");
    String::from_utf8(out).unwrap()
}

/// Sends `request` on a connection of its own, and reads until it is closed.
fn ask(address: SocketAddr, request: &[u8]) -> String {
    let mut stream = connect(address);
    stream.write_all(request).unwrap();
    rest(&mut stream)
}

#[test]
fn stalled_connections_hold_up_no_other_and_every_handler_runs_on_the_one_thread() {
    let seen = Seen::default();
    let (address, server) = start(router(&seen), None);
    // Three clients stall: in the body, in the head, and before a byte.
    let mut in_body = connect(address);
    in_body.write_all(b"POST /echo/a HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhe").unwrap();
    let mut in_head = connect(address);
    in_head.write_all(b"GET /hi HTT").unwrap();
    let _silent = connect(address);
    // An ordinary request with a body is answered at once, not after their timeout.
    let began = Instant::now();
    let out = ask(address, b"POST /echo/b HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhello");
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n") && out.ends_with("\r\n\r\nb hello"), "{out}");
    assert!(began.elapsed() < TIMEOUT / 4, "it waited {:?}", began.elapsed());
    // The stalled ones were only waiting: each is answered once it goes on.
    in_body.write_all(b"llo").unwrap();
    in_head.write_all(b"P/1.1\r\nHost: a\r\n\r\n").unwrap();
    let out = rest(&mut in_body);
    assert!(out.ends_with("\r\n\r\na hello"), "{out}");
    let out = rest(&mut in_head);
    assert!(out.ends_with("\r\n\r\nhi"), "{out}");
    // The three handlers ran on the server's thread: no thread per connection.
    assert_eq!(*seen.lock().unwrap(), [server; 3]);
}

#[test]
fn a_connection_carries_one_request_and_its_answer_says_close() {
    let (address, _) = start(router(&Seen::default()), None);
    let hi = format!("HTTP/1.1 200 OK\r\n{CT}Connection: close\r\nContent-Length: 2\r\n\r\n");
    // A request pipelined behind it is not answered: the client sends it
    // again on a new connection (RFC 9112 section 9.3.2).
    let out = ask(address, b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, format!("{hi}hi"));
    // HEAD gets the head only; HTTP/1.0 is closed even when it asks to stay.
    assert_eq!(ask(address, b"HEAD /hi HTTP/1.1\r\nHost: a\r\n\r\n"), hi);
    assert_eq!(ask(address, b"GET /hi HTTP/1.0\r\nConnection: keep-alive\r\n\r\n"), format!("{hi}hi"));
    // A chunked body reaches the handler decoded, its extensions and trailers dropped.
    let out = ask(address, b"POST /echo/c HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3;x=y\r\nhe\n\r\n5\r\nllo\r\n\r\n0\r\nX-T: 1\r\n\r\n");
    assert!(out.contains("Connection: close\r\n") && out.ends_with("\r\n\r\nc he\nllo\r\n"), "{out}");
    // The handler sees the client's address.
    let mut stream = connect(address);
    let mine = stream.local_addr().unwrap();
    stream.write_all(b"GET /who HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    let out = rest(&mut stream);
    assert!(out.ends_with(&format!("\r\n\r\nSome({mine})")), "{out}");
}

#[test]
fn refused_requests_get_their_status_and_never_reach_a_handler() {
    let seen = Seen::default();
    let (address, _) = start(router(&seen), None);
    let post = "POST /echo/x HTTP/1.1\r\nHost: a\r\n";
    let te = "Transfer-Encoding: chunked\r\n";
    // A head that reaches `MAX_HEAD` with no end. Each client sends no more
    // than the server reads before it answers, so no reset can drop the answer.
    let long = format!("{post}X: {}", "y".repeat(MAX_HEAD - post.len() - 3));
    let cases = [
        ("POST /echo/x HTTP/1.1\r\n\r\n".to_string(), "400"),
        (format!("{post}bad header\r\n\r\n"), "400"),
        (long, "431"),
        (format!("{post}Transfer-Encoding: gzip\r\n\r\n"), "501"),
        ("POST /echo/x HTTP/3.0\r\n\r\n".to_string(), "505"),
        (format!("{post}Content-Length: 1\r\n{te}\r\n"), "400"),
        // Answered before the body is read, and the client never sends it.
        (format!("{post}Content-Length: {}\r\n\r\n", MAX_BODY + 1), "413"),
        ("POST /nope HTTP/1.1\r\nHost: a\r\n\r\n".to_string(), "404"),
        ("GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n".to_string(), "405"),
        // Chunked bodies: malformed, too large, too long a line.
        (format!("{post}{te}\r\nzz\r\n"), "400"),
        (format!("{post}{te}\r\n{:x}\r\n", MAX_BODY + 1), "413"),
        (format!("{post}{te}\r\n{}\r\n", "0".repeat(2000)), "431"),
    ];
    for (request, want) in &cases {
        let out = ask(address, request.as_bytes());
        assert_eq!(status(&out), *want, "{request:.200}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{request:.200}: {out}");
    }
    assert!(ask(address, b"GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n").contains("Allow: POST\r\n"));
    // A head, a body and a chunked body that the client ends early.
    for request in [post.to_string(), format!("{post}Content-Length: 9\r\n\r\nshort"), format!("{post}{te}\r\n5\r\nhel")] {
        let mut stream = connect(address);
        stream.write_all(request.as_bytes()).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let out = rest(&mut stream);
        assert_eq!(status(&out), "400", "{request}: {out}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn expect_100_continue_gets_100_before_the_body_is_read() {
    let (address, _) = start(router(&Seen::default()), None);
    // A client that sends no body until the 100 comes.
    let mut stream = connect(address);
    stream.write_all(b"POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n").unwrap();
    let mut interim = [0u8; 25];
    stream.read_exact(&mut interim).expect("no 100 Continue in time");
    assert_eq!(&interim[..], CONTINUE);
    stream.write_all(b"hello").unwrap();
    let out = rest(&mut stream);
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n") && out.ends_with("x hello"), "{out}");
    // The body came with the head, there is none, or HTTP/1.0: no 100.
    for request in [
        "POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\nhello",
        "POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 0\r\n\r\n",
        "POST /echo/x HTTP/1.0\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\nhello",
    ] {
        let out = ask(address, request.as_bytes());
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{request}: {out}");
    }
}

#[test]
fn a_panicking_handler_gets_500_and_the_server_goes_on() {
    let (address, _) = start(router(&Seen::default()), None);
    let out = ask(address, b"GET /panic HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(status(&out), "500", "{out}");
    assert!(out.contains("Connection: close\r\n"), "{out}");
    assert!(ask(address, b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").ends_with("\r\n\r\nhi"));
}

#[test]
fn what_this_server_cannot_send_yet_gets_501_not_a_broken_answer() {
    let (address, _) = start(router(&Seen::default()), None);
    for path in ["/stream", "/switch"] {
        let out = ask(address, format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
        assert_eq!(status(&out), "501", "{path}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{path}: {out}");
    }
}

#[test]
fn past_the_connection_limit_a_new_connection_gets_503_and_a_closed_one_gives_its_place_back() {
    let _turn = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let (address, _) = start(router(&Seen::default()), None);
    // Every place held by a request that never ends.
    let mut held: Vec<TcpStream> = (0..MAX_CONNECTIONS)
        .map(|_| {
            let mut stream = connect(address);
            stream.write_all(b"POST /echo/x HTTP/1.1\r\nHost: a\r\n").unwrap();
            stream
        })
        .collect();
    let out = rest(&mut connect(address));
    assert_eq!(status(&out), "503", "{out}");
    // One of them leaves: a new connection is taken in, and answered.
    drop(held.pop());
    let served = (0..50).any(|_| {
        let mut stream = connect(address);
        stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        match stream.read(&mut [0u8; 1]) {
            // Taken in, it waits for a request.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                stream.set_read_timeout(Some(WAIT)).unwrap();
                let mut out = Vec::new();
                let _ = stream.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").and_then(|()| stream.read_to_end(&mut out));
                out.ends_with(b"\r\n\r\nhi")
            }
            // A 503: the place is not back yet.
            _ => {
                sleep(Duration::from_millis(50));
                false
            }
        }
    });
    assert!(served, "the place of a closed connection never came back");
    drop(held);
}

#[test]
fn a_quiet_connection_is_closed_after_the_timeout_with_no_answer() {
    let limit = Duration::from_millis(300);
    let (address, _) = start(router(&Seen::default()), Some(limit));
    let began = Instant::now();
    let out = rest(&mut connect(address));
    let took = began.elapsed();
    assert!(out.is_empty(), "{out}");
    assert!(took >= limit, "closed after {took:?}");
}

#[test]
fn a_client_that_trickles_its_request_is_cut_at_the_timeout() {
    let limit = Duration::from_millis(300);
    let seen = Seen::default();
    let (address, _) = start(router(&seen), Some(limit));
    let head = b"POST /echo/t HTTP/1.1\r\nHost: a\r\nContent-Length: 40\r\n\r\n";
    let mut whole = head.to_vec();
    whole.extend([b'y'; 40]);
    // The head a byte at a time, or the head at once and then the body a byte
    // at a time: one every 20 ms, so no pause is long, and over 800 ms in all.
    for fast in [0, head.len()] {
        let mut stream = connect(address);
        let mut writer = stream.try_clone().unwrap();
        let (now, slow) = (whole[..fast].to_vec(), whole[fast..].to_vec());
        let trickle = std::thread::spawn(move || -> std::io::Result<()> {
            writer.write_all(&now)?;
            for byte in slow {
                sleep(Duration::from_millis(20));
                writer.write_all(&[byte])?;
            }
            Ok(())
        });
        // The end, or a reset once the trickle goes on after the cut.
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        assert!(out.is_empty(), "answered a request that did not come in time: {}", String::from_utf8_lossy(&out));
        let _ = trickle.join();
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn a_client_that_does_not_read_its_answer_is_cut_at_the_timeout_and_holds_up_no_other() {
    let limit = Duration::from_secs(1);
    let (address, _) = start(router(&Seen::default()), Some(limit));
    let mut slow = connect(address);
    slow.write_all(b"GET /big HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    // Its answer fills the buffers, and the server waits for room for the rest.
    sleep(Duration::from_millis(200));
    let began = Instant::now();
    let out = ask(address, b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert!(out.ends_with("\r\n\r\nhi"), "{out}");
    assert!(began.elapsed() < limit / 2, "it waited {:?}", began.elapsed());
    // Well past the timeout the server has given up: the answer is cut short.
    sleep(limit + Duration::from_secs(1));
    let mut got = Vec::new();
    let _ = slow.read_to_end(&mut got);
    assert!(got.starts_with(b"HTTP/1.1 200 OK\r\n"), "{:?}", String::from_utf8_lossy(&got[..got.len().min(100)]));
    assert!(got.len() < BIG, "the whole answer was written: {} bytes", got.len());
}
