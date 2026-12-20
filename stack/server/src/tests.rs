//! The properties the crate doc claims: each answer through `handle` on an
//! in-memory stream, and the whole server over a real loopback socket.

use crate::{handle, run, serve, Call, Handler, Life, MAX_BODY, MAX_CONNECTIONS, MAX_REQUESTS, TIMEOUT, WRITE_SLICE};
use http::response::Response;
use http::router::Router;
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// An in-memory connection: reads from `input` at most `step` bytes at a
/// time, collects what is written.
struct Pipe {
    step: usize,
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.step);
        self.input.read(&mut buf[..n])
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.output.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn router(calls: Arc<AtomicUsize>) -> Router<Handler> {
    let counted = Arc::clone(&calls);
    Router::new()
        .route("POST", "/echo/:name", Box::new(move |call: &Call| {
            counted.fetch_add(1, Ordering::SeqCst);
            let text = format!("{} {}", call.param("name").unwrap(), String::from_utf8_lossy(call.body));
            Response::text(200, &text)
        }) as Handler)
        .route("POST", "/ignore", Box::new(|_: &Call| Response::text(200, "ignored")) as Handler)
        .route("GET", "/hi", Box::new(|_: &Call| Response::text(200, "hi")) as Handler)
        .route("GET", "/nocontent", Box::new(|_: &Call| Response::text(204, "x")) as Handler)
        .route("GET", "/unchanged", Box::new(|_: &Call| Response::text(304, "x")) as Handler)
        .route("GET", "/panic", Box::new(|_: &Call| -> Response { panic!("handler bug") }) as Handler)
}

/// Answers `request` twice: arriving a byte at a time, the worst a socket
/// can do, and all at once, so bytes past the head arrive with it. Both
/// answers must be the same.
fn exchange(router: &Router<Handler>, request: &[u8]) -> String {
    let answers: Vec<String> = [1, usize::MAX]
        .into_iter()
        .map(|step| {
            let mut pipe = Pipe { step, input: Cursor::new(request.to_vec()), output: Vec::new() };
            handle(&mut pipe, router).unwrap();
            String::from_utf8(pipe.output).unwrap()
        })
        .collect();
    assert_eq!(answers[0], answers[1], "{}", String::from_utf8_lossy(request));
    answers[0].clone()
}

fn status(response: &str) -> &str {
    &response[9..12]
}

/// How many answers `out` holds.
fn answers(out: &str) -> usize {
    out.matches("HTTP/1.1 ").count()
}

/// The two tests that hold `MAX_CONNECTIONS` open take turns, so that
/// together they stay under a limit of 1024 open files.
static HEAVY: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn start(router: Router<Handler>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || serve(listener, router));
    address
}

/// Reads one answer off a connection that stays open: the head, then as
/// many body bytes as its `Content-Length` says.
fn read_answer(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let length: usize = head.split("Content-Length: ").nth(1).unwrap().split("\r\n").next().unwrap().parse().unwrap();
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).unwrap();
    head + &String::from_utf8(body).unwrap()
}

#[test]
fn a_routed_request_reaches_its_handler_with_body_and_params() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    let out = exchange(&router, b"POST /echo/a%20b HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 5\r\n\r\nhelloEXTRA");
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
    assert!(out.contains("Connection: close\r\n"));
    assert!(out.ends_with("\r\n\r\na b hello"), "{out}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn refused_requests_get_their_status_and_never_reach_a_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    let big = format!("POST /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
    let long = format!("POST /echo/x HTTP/1.1\r\nHost: a\r\nX: {}\r\n\r\n", "y".repeat(20_000));
    let cases: [(&[u8], &str); 12] = [
        // RFC 9112 section 3.2: no Host, two, or an invalid one.
        (b"POST /echo/x HTTP/1.1\r\n\r\n", "400"),
        (b"POST /echo/x HTTP/1.1\r\nHost: a\r\nHost: a\r\n\r\n", "400"),
        (b"POST /echo/x HTTP/1.1\r\nHost: a@b\r\n\r\n", "400"),
        (b"POST /echo/x HTTP/1.1\r\nHost: a\r\nbad header\r\n\r\n", "400"),
        (long.as_bytes(), "431"),
        (b"POST /echo/x HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: gzip\r\n\r\n", "501"),
        (b"POST /echo/x HTTP/3.0\r\n\r\n", "505"),
        (big.as_bytes(), "413"),
        (b"POST /nope HTTP/1.1\r\nHost: a\r\n\r\n", "404"),
        (b"GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n", "405"),
        (b"POST /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: 9\r\n\r\nshort", "400"),
        (b"POST /echo/x HTTP/1.1\r\nHost: a\r\n", "400"),
    ];
    for (request, want) in cases {
        let out = exchange(&router, request);
        assert_eq!(status(&out), want, "{}", String::from_utf8_lossy(request));
    }
    assert!(exchange(&router, b"GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n").contains("Allow: POST\r\n"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_panicking_handler_gets_500() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let out = exchange(&router, b"GET /panic HTTP/1.1\r\nHost: a\r\n\r\n");
    std::panic::set_hook(hook);
    assert_eq!(status(&out), "500");
}

#[test]
fn the_server_answers_over_a_real_socket_and_survives_a_panic() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    std::thread::spawn(move || serve(listener, router));
    let ask = |request: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    };
    assert_eq!(status(&ask("GET /panic HTTP/1.1\r\nHost: a\r\n\r\n")), "500");
    let out = ask("POST /echo/z HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 2\r\n\r\nhi");
    assert!(out.ends_with("z hi"), "{out}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Many at once, under the connection limit, all answered.
    let threads: Vec<_> = (0..MAX_CONNECTIONS / 8)
        .map(|i| {
            std::thread::spawn(move || {
                let mut stream = TcpStream::connect(address).unwrap();
                write!(stream, "POST /echo/{i} HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 1\r\n\r\n.").unwrap();
                let mut out = String::new();
                stream.read_to_string(&mut out).unwrap();
                out.ends_with(&format!("{i} ."))
            })
        })
        .collect();
    assert!(threads.into_iter().all(|t| t.join().unwrap()));
}

#[test]
fn past_the_connection_limit_a_new_connection_gets_503() {
    let _turn = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || serve(listener, router(Arc::new(AtomicUsize::new(0)))));
    // Hold every slot open with a request that never finishes.
    let held: Vec<TcpStream> = (0..MAX_CONNECTIONS)
        .map(|_| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.write_all(b"POST /echo/x HTTP/1.1\r\nHost: a\r\n").unwrap();
            stream
        })
        .collect();
    let mut extra = TcpStream::connect(address).unwrap();
    let mut out = String::new();
    extra.read_to_string(&mut out).unwrap();
    assert_eq!(status(&out), "503", "{out}");
    drop(held);
}

#[test]
fn two_requests_share_one_connection_until_one_asks_to_close() {
    let address = start(router(Arc::new(AtomicUsize::new(0))));
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(b"POST /echo/a HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\n1").unwrap();
    let first = read_answer(&mut stream);
    assert!(first.ends_with("a 1") && !first.contains("Connection"), "{first}");
    stream.write_all(b"POST /echo/b HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nconnection: Close\r\n\r\n2").unwrap();
    let mut rest = String::new();
    stream.read_to_string(&mut rest).unwrap();
    assert!(rest.contains("Connection: close\r\n") && rest.ends_with("b 2"), "{rest}");
}

#[test]
fn pipelined_requests_are_answered_in_order() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    let out = exchange(
        &router,
        b"POST /echo/a HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\n1GET /hi HTTP/1.1\r\nHost: a\r\n\r\nPOST /echo/c HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\n3",
    );
    assert_eq!(answers(&out), 3, "{out}");
    let at = |text: &str| out.find(text).unwrap();
    assert!(at("a 1") < at("hi") && at("hi") < at("c 3"), "{out}");
    assert!(!out.contains("Connection"), "{out}");
}

#[test]
fn close_is_read_from_every_field_and_item_in_any_case() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    let next = "GET /hi HTTP/1.1\r\nHost: a\r\n\r\n";
    for line in ["Connection: close", "Connection: keep-alive, CLOSE", "connection:\tClose ,x", "Connection: x\r\nConnection: close"] {
        let out = exchange(&router, format!("GET /hi HTTP/1.1\r\nHost: a\r\n{line}\r\n\r\n{next}").as_bytes());
        assert_eq!(answers(&out), 1, "{line}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{line}: {out}");
    }
    for line in ["Connection: closed", "Connection: x-close", "Connection: keep-alive", "Close: 1"] {
        let out = exchange(&router, format!("GET /hi HTTP/1.1\r\nHost: a\r\n{line}\r\n\r\n{next}").as_bytes());
        assert_eq!(answers(&out), 2, "{line}: {out}");
    }
}

#[test]
fn http_1_0_is_closed_even_when_it_asks_to_stay() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    for head in ["GET /hi HTTP/1.0\r\n\r\n", "GET /hi HTTP/1.0\r\nConnection: keep-alive\r\n\r\n"] {
        let out = exchange(&router, format!("{head}GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
        assert_eq!(answers(&out), 1, "{out}");
        assert!(out.contains("Connection: close\r\n"), "{out}");
    }
}

/// Answers `request` on an in-memory connection that hands it over
/// `step` bytes at a time.
fn exchange_in_steps(router: &Router<Handler>, request: &[u8], step: usize) -> String {
    let mut pipe = Pipe { step, input: Cursor::new(request.to_vec()), output: Vec::new() };
    handle(&mut pipe, router).unwrap();
    String::from_utf8(pipe.output).unwrap()
}

#[test]
fn expect_100_continue_gets_100_before_the_body_is_read() {
    let calls = Arc::new(AtomicUsize::new(0));
    let routes = router(Arc::clone(&calls));
    let continued = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\n";
    // A byte at a time, the head is in before any of the body: 100, then the answer.
    let sized = b"POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\nhello";
    let out = exchange_in_steps(&routes, sized, 1);
    assert!(out.starts_with(continued), "{out}");
    assert!(out.ends_with("x hello"), "{out}");
    let chunked = b"POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
    let out = exchange_in_steps(&routes, chunked, 1);
    assert!(out.starts_with(continued), "{out}");
    assert!(out.ends_with("x hello"), "{out}");
    // The body came with the head: no 100 is needed (RFC 9110 section 10.1.1 lets it go).
    let out = exchange_in_steps(&routes, sized, usize::MAX);
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
    assert_eq!(answers(&out), 1, "{out}");
    // No body, HTTP/1.0, or no expectation: no 100.
    for request in [
        &b"POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 0\r\n\r\n"[..],
        b"POST /echo/x HTTP/1.0\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\nhello",
        b"POST /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhello",
    ] {
        let out = exchange_in_steps(&routes, request, 1);
        assert!(!out.contains(" 100 "), "{out}");
        assert_eq!(answers(&out) + out.matches("HTTP/1.0 ").count(), 1, "{out}");
    }
    // Over a real socket, a client that sends no body until the 100 comes.
    let address = start(router(Arc::clone(&calls)));
    let mut stream = TcpStream::connect(address).unwrap();
    // Well inside TIMEOUT: a server that never sends the 100 fails here.
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    stream.write_all(b"POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n").unwrap();
    let mut interim = [0u8; 25];
    stream.read_exact(&mut interim).expect("no 100 Continue within 3 s");
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(b"hello").unwrap();
    let answer = read_answer(&mut stream);
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.ends_with("x hello"), "{answer}");
    assert_eq!(calls.load(Ordering::SeqCst), 7);
}

#[test]
fn expect_100_continue_on_a_request_answered_at_once_gets_only_the_final_status() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    let too_large = format!("POST /echo/x HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n", MAX_BODY * 10);
    for (request, want) in [
        (too_large.as_str(), "413"),
        ("POST /nowhere HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n", "404"),
        ("PUT /hi HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n", "405"),
    ] {
        let out = exchange_in_steps(&router, request.as_bytes(), 1);
        assert_eq!(status(&out), want, "{out}");
        assert_eq!(answers(&out), 1, "{out}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_body_is_read_in_full_even_when_the_handler_ignores_it() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    let lookalike = "GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n";
    let post = format!("POST /ignore HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n{lookalike}", lookalike.len());
    let out = exchange(&router, format!("{post}POST /echo/n HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\nz").as_bytes());
    assert_eq!(answers(&out), 2, "{out}");
    assert!(out.contains("ignored") && out.ends_with("n z"), "{out}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn after_a_refusal_or_an_unread_body_the_connection_closes() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    // Each of these is followed by text that would be a good request if the
    // server read on; none of it may be answered or reach a handler.
    let lookalike = "POST /echo/evil HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n\r\n";
    let n = lookalike.len();
    let big = format!("POST /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n", MAX_BODY * 3);
    let heads = [
        (format!("POST /nope HTTP/1.1\r\nHost: a\r\nContent-Length: {n}\r\n\r\n"), "404"),
        (format!("GET /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: {n}\r\n\r\n"), "405"),
        (big, "413"),
        ("POST /echo/x HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: gzip\r\n\r\n0\r\n\r\n".to_string(), "501"),
        ("POST /nope HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string(), "404"),
        ("GET /echo/x HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string(), "405"),
        ("POST /echo/x HTTP/1.1\r\nHost: a\r\nbad header\r\n\r\n".to_string(), "400"),
        ("POST /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n".to_string(), "400"),
        ("POST /echo/x HTTP/2.0\r\n\r\n".to_string(), "505"),
    ];
    for (head, want) in heads {
        let out = exchange(&router, format!("{head}{lookalike}").as_bytes());
        assert_eq!(answers(&out), 1, "{head}: {out}");
        assert_eq!(status(&out), want, "{head}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{head}: {out}");
    }
    // Without a body there is nothing to leave behind: the next one is answered.
    let out = exchange(&router, b"GET /nope HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!((answers(&out), status(&out)), (2, "404"), "{out}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_panicking_handler_closes_the_connection() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let out = exchange(&router, b"GET /panic HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    std::panic::set_hook(hook);
    assert_eq!((answers(&out), status(&out)), (1, "500"), "{out}");
}

#[test]
fn head_204_and_304_keep_the_framing_right() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    let out = exchange(
        &router,
        b"HEAD /hi HTTP/1.1\r\nHost: a\r\n\r\nGET /nocontent HTTP/1.1\r\nHost: a\r\n\r\nGET /unchanged HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n",
    );
    let ct = "Content-Type: text/plain; charset=utf-8\r\n";
    let want = format!(
        "HTTP/1.1 200 OK\r\n{ct}Content-Length: 2\r\n\r\n\
         HTTP/1.1 204 No Content\r\n{ct}\r\n\
         HTTP/1.1 304 Not Modified\r\n{ct}\r\n\
         HTTP/1.1 200 OK\r\n{ct}Content-Length: 2\r\n\r\nhi"
    );
    assert_eq!(out, want);
}

#[test]
fn the_last_allowed_request_is_answered_with_close_and_the_next_is_not() {
    let router = router(Arc::new(AtomicUsize::new(0)));
    let out = exchange(&router, "GET /hi HTTP/1.1\r\nHost: a\r\n\r\n".repeat(MAX_REQUESTS + 1).as_bytes());
    assert_eq!(answers(&out), MAX_REQUESTS, "{out}");
    assert_eq!(out.matches("Connection: close").count(), 1);
    assert!(out.ends_with("Connection: close\r\nContent-Length: 2\r\n\r\nhi"), "only the last answer closes");
}

#[test]
fn a_quiet_connection_is_closed_after_the_timeout_and_blocks_no_one() {
    let address = start(router(Arc::new(AtomicUsize::new(0))));
    let mut idle = TcpStream::connect(address).unwrap();
    idle.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    read_answer(&mut idle);
    let began = Instant::now();
    let mut other = TcpStream::connect(address).unwrap();
    other.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    other.read_to_string(&mut out).unwrap();
    assert_eq!(status(&out), "200");
    assert!(began.elapsed() < TIMEOUT / 2);
    // Silence, then end of file with nothing written: no 400 for an idle line.
    let mut rest = Vec::new();
    idle.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "{rest:?}");
    assert!(began.elapsed() >= TIMEOUT - Duration::from_secs(1));
}

#[test]
fn a_chunked_body_reaches_the_handler_decoded_and_the_next_request_is_answered() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    let post = "POST /echo/c HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    // Extensions and trailers are read and dropped; a request inside the data stays data.
    let data = "3;x=y\r\nhe\n\r\n5\r\nllo\r\n\r\n0\r\nX-T: 1\r\n\r\n";
    let out = exchange(&router, format!("{post}{data}GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
    assert_eq!(answers(&out), 2, "{out}");
    assert!(out.contains("c he\nllo\r\n"), "{out}");
    assert!(out.ends_with("\r\n\r\nhi") && !out.contains("Connection"), "{out}");
    let inner = "3\r\nGET\r\n0\r\n\r\n";
    let out = exchange(&router, format!("{post}{inner}POST /echo/d HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\nz").as_bytes());
    assert_eq!((answers(&out), out.contains("c GET"), out.ends_with("d z")), (2, true, true), "{out}");
    // Exactly the limit is accepted, as one chunk or many.
    let half = MAX_BODY / 2;
    let body = "x".repeat(half);
    let big = format!("{post}{half:x}\r\n{body}\r\n{half:x}\r\n{body}\r\n0\r\n\r\n");
    let out = exchange(&router, big.as_bytes());
    assert_eq!((status(&out), out.len() > MAX_BODY), ("200", true));
    assert_eq!(calls.load(Ordering::SeqCst), 2 + 4 + 2);
}

#[test]
fn a_chunked_body_that_is_refused_closes_the_connection_and_never_reaches_a_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = router(Arc::clone(&calls));
    let lookalike = "GET /hi HTTP/1.1\r\nHost: a\r\n\r\n";
    let head = "POST /echo/x HTTP/1.1\r\nHost: a\r\n";
    let te = "Transfer-Encoding: chunked\r\n";
    let over = format!("{:x}", MAX_BODY + 1);
    let half = format!("{:x}", MAX_BODY / 2 + 1);
    let trailers = "T: 1\r\n".repeat(40);
    let cases = [
        (format!("{head}{te}\r\nzz\r\n0\r\n\r\n"), "400"),
        (format!("{head}{te}\r\n5\nhello\r\n0\r\n\r\n"), "400"),
        (format!("{head}{te}\r\n5\r\nhelloX\r\n0\r\n\r\n"), "400"),
        (format!("{head}{te}\r\n0\r\nbad trailer\r\n\r\n"), "400"),
        (format!("{head}{te}Content-Length: 5\r\n\r\n5\r\nhello\r\n0\r\n\r\n"), "400"),
        (format!("{head}Content-Length: 5\r\n{te}\r\n5\r\nhello\r\n0\r\n\r\n"), "400"),
        (format!("{head}{te}{te}\r\n5\r\nhello\r\n0\r\n\r\n"), "400"),
        (format!("{head}Transfer-Encoding: chunked, chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"), "400"),
        (format!("{head}Transfer-Encoding: chunked, gzip\r\n\r\n5\r\nhello\r\n0\r\n\r\n"), "400"),
        ("POST /echo/x HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n".to_string(), "400"),
        (format!("{head}Transfer-Encoding: gzip, chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"), "501"),
        (format!("{head}{te}\r\n{over}\r\n"), "413"),
        (format!("{head}{te}\r\n{0}\r\n{1}\r\n{0}\r\n", half, "x".repeat(MAX_BODY / 2 + 1)), "413"),
        (format!("{head}{te}\r\nffffffffffffffffffff\r\n"), "413"),
        (format!("{head}{te}\r\n0\r\n{trailers}\r\n"), "431"),
        (format!("{head}{te}\r\n{}\r\n", "0".repeat(2000)), "431"),
    ];
    for (request, want) in cases {
        let out = exchange(&router, format!("{request}{lookalike}").as_bytes());
        assert_eq!(answers(&out), 1, "{request:.200}: {out}");
        assert_eq!(status(&out), want, "{request:.200}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{request:.200}: {out}");
    }
    // The body ends before its last chunk.
    for cut in ["", "5\r\nhel", "5\r\nhello\r\n", "5\r\nhello\r\n0\r\n", "5\r\nhello\r\n0\r\n\r"] {
        let out = exchange(&router, format!("{head}{te}\r\n{cut}").as_bytes());
        assert_eq!(status(&out), "400", "{cut:?}: {out}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_chunked_request_works_over_a_real_socket_in_pieces() {
    let address = start(router(Arc::new(AtomicUsize::new(0))));
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(b"POST /echo/s HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nhi\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    stream.write_all(b"1\r\n!\r\n0\r\n\r\n").unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    assert!(out.ends_with("s hi!"), "{out}");
}

/// The body of a chunked answer or request, decoded; its end must be exact.
fn dechunk(out: &str) -> String {
    let body = &out.as_bytes()[out.find("\r\n\r\n").unwrap() + 4..];
    let mut decoder = http::chunked::Decoder::new(http::chunked::Limits::new(usize::MAX / 2));
    let used = decoder.feed(body).unwrap_or_else(|e| panic!("{e:?}: {out}"));
    assert!(decoder.is_done() && used == body.len(), "not complete: {out:?}");
    String::from_utf8(decoder.into_body()).unwrap()
}

fn streams(pulled: Arc<AtomicUsize>) -> Router<Handler> {
    let counting = move |status: u16| {
        let pulled = Arc::clone(&pulled);
        let mut left = vec![b"ab".to_vec(), Vec::new(), b"cde".to_vec()].into_iter();
        Response::streaming(status, std::iter::from_fn(move || {
            pulled.fetch_add(1, Ordering::SeqCst);
            left.next().map(Ok)
        }))
    };
    let (a, b, c) = (counting.clone(), counting.clone(), counting);
    Router::new()
        .route("GET", "/pieces", Box::new(move |_: &Call| a(200)) as Handler)
        .route("GET", "/nocontent", Box::new(move |_: &Call| b(204)) as Handler)
        .route("GET", "/unchanged", Box::new(move |_: &Call| c(304)) as Handler)
        .route("GET", "/cut", Box::new(|_: &Call| {
            let mut n = 0;
            Response::streaming(200, std::iter::from_fn(move || {
                n += 1;
                Some(if n == 1 { Ok(b"ab".to_vec()) } else { Err(std::io::Error::other("disk gone")) })
            }))
        }) as Handler)
        .route("GET", "/cut-first", Box::new(|_: &Call| {
            Response::streaming(200, std::iter::once(Err(std::io::Error::other("disk gone"))))
        }) as Handler)
        .route("GET", "/boom-first", Box::new(|_: &Call| {
            Response::streaming(200, std::iter::from_fn(|| -> Option<std::io::Result<Vec<u8>>> { panic!("producer bug") }))
        }) as Handler)
        .route("GET", "/empty", Box::new(|_: &Call| Response::streaming(200, std::iter::empty())) as Handler)
        .route("GET", "/to-close", Box::new(|_: &Call| Response::streaming(200, std::iter::once(Ok(b"abcde".to_vec()))).until_close()) as Handler)
        .route("GET", "/boom", Box::new(|_: &Call| {
            let mut n = 0;
            Response::streaming(200, std::iter::from_fn(move || {
                n += 1;
                if n > 1 {
                    panic!("producer bug");
                }
                Some(Ok(b"ab".to_vec()))
            }))
        }) as Handler)
}

#[test]
fn a_streamed_response_is_chunked_for_http_1_1_and_until_close_for_http_1_0() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let router = streams(Arc::clone(&pulled));
    // HTTP/1.1: chunked with no length, and the connection goes on after the last chunk.
    let out = exchange(&router, b"GET /pieces HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert_eq!(answers(&out), 2, "{out}");
    assert!(out.starts_with("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n3\r\ncde\r\n0\r\n\r\nHTTP/1.1 200 OK\r\n"), "{out}");
    assert!(!out.contains("Content-Length"), "{out}");
    let last = &out[out.rfind("HTTP/1.1 200").unwrap()..];
    assert!(last.contains("Connection: close\r\n") && dechunk(last) == "abcde", "{last}");
    // HTTP/1.0: no chunks, the end of the connection is the end of the body.
    let out = exchange(&router, b"GET /pieces HTTP/1.0\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabcde");
    // Cut short there, nothing tells the client but the missing end of the body.
    let out = exchange(&router, b"GET /cut HTTP/1.0\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nab");
}

#[test]
fn a_body_that_ends_with_the_connection_closes_it_also_for_http_1_1() {
    let router = streams(Arc::new(AtomicUsize::new(0)));
    // `until_close` on HTTP/1.1: no length and no chunks, so only the close
    // can end the body. The connection closes and says so, and the request
    // behind it is not answered, so its answer is never read as body.
    let out = exchange(&router, b"GET /to-close HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabcde");
    // A `HEAD` answer has no body to end, so the connection goes on.
    let out = exchange(&router, b"HEAD /to-close HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert_eq!(answers(&out), 2, "{out}");
    assert!(!out.contains("Connection: close\r\n\r\nHTTP/1.1"), "{out}");
}

#[test]
fn a_streamed_response_reads_nothing_for_head_204_and_304() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let router = streams(Arc::clone(&pulled));
    let mut pipe = Pipe { step: usize::MAX, input: Cursor::new(b"HEAD /pieces HTTP/1.1\r\nHost: a\r\n\r\nGET /nocontent HTTP/1.1\r\nHost: a\r\n\r\nGET /unchanged HTTP/1.1\r\nHost: a\r\n\r\n".to_vec()), output: Vec::new() };
    handle(&mut pipe, &router).unwrap();
    let out = String::from_utf8(pipe.output).unwrap();
    assert_eq!(
        out,
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nHTTP/1.1 204 No Content\r\n\r\nHTTP/1.1 304 Not Modified\r\n\r\n"
    );
    assert_eq!(pulled.load(Ordering::SeqCst), 0);
}

#[test]
fn a_streamed_body_that_fails_is_cut_with_no_end_and_the_connection_closes() {
    let router = streams(Arc::new(AtomicUsize::new(0)));
    for path in ["/cut", "/boom"] {
        let out = exchange(&router, format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
        let body = &out[out.find("\r\n\r\n").unwrap() + 4..];
        // What was sent stays, the last chunk never comes, and nothing else is answered.
        assert_eq!((answers(&out), body), (1, "2\r\nab\r\n"), "{path}: {out}");
    }
}

#[test]
fn a_failure_in_the_first_piece_gives_a_clean_500_not_a_cut_200() {
    let router = streams(Arc::new(AtomicUsize::new(0)));
    for path in ["/cut-first", "/boom-first"] {
        for version in ["1.1", "1.0"] {
            let out = exchange(&router, format!("GET {path} HTTP/{version}\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
            assert_eq!((answers(&out), status(&out)), (1, "500"), "{path}: {out}");
            assert!(out.contains("Connection: close\r\n") && out.ends_with("internal server error"), "{out}");
            assert!(!out.contains("Transfer-Encoding"), "{out}");
        }
    }
    // A stream with no pieces is a complete, empty body.
    let out = exchange(&router, b"GET /empty HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
}

#[test]
fn a_streamed_response_works_over_a_real_socket() {
    let address = start(streams(Arc::new(AtomicUsize::new(0))));
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(b"GET /pieces HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    assert_eq!(dechunk(&out), "abcde");
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(b"GET /cut HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    assert!(out.ends_with("\r\n\r\n2\r\nab\r\n"), "{out:?}");
}

/// Stopping: every test runs the real server over loopback and waits for
/// events, never for time. The deadlines below are far above what a pass
/// needs; only the test of the deadline itself ends by one, and it shortens
/// it on purpose.
mod shutdown {
    use super::{read_answer, router, status};
    use crate::{serve, Call, Handler, Report, Server, Shared, Stopper, MAX_CONNECTIONS, TIMEOUT, WAKE_TIMEOUT};
    use http::response::Response;
    use http::router::Router;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    const LONG: Duration = Duration::from_secs(60);

    type Served = JoinHandle<std::io::Result<()>>;

    /// `GET /slow` says it began (on `began`), then waits for `release`.
    fn slow_router() -> (Router<Handler>, Receiver<()>, Sender<()>) {
        let (began_tx, began) = channel();
        let (release, release_rx) = channel();
        let (began_tx, release_rx) = (Mutex::new(began_tx), Mutex::new(release_rx));
        let router = router(Arc::new(AtomicUsize::new(0))).route("GET", "/slow", Box::new(move |_: &Call| {
            began_tx.lock().unwrap().send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv();
            Response::text(200, "slow")
        }) as Handler);
        (router, began, release)
    }

    fn start_on(bind: &str, router: Router<Handler>) -> (SocketAddr, Stopper, Served) {
        let listener = TcpListener::bind(bind).unwrap();
        let address = listener.local_addr().unwrap();
        let server = Server::new(listener).unwrap();
        let stopper = server.stopper();
        (address, stopper, std::thread::spawn(move || server.serve(router)))
    }

    fn connect(address: SocketAddr) -> TcpStream {
        let stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        stream
    }

    fn stop_in_thread(stopper: &Stopper, deadline: Duration) -> JoinHandle<Report> {
        let stopper = stopper.clone();
        std::thread::spawn(move || stopper.stop(deadline))
    }

    /// Waits until a `stop` has begun, however long its thread takes to run.
    fn begun(stopper: &Stopper) {
        let limit = Instant::now() + LONG;
        while !stopper.is_stopping() {
            assert!(Instant::now() < limit, "stop never began");
            std::thread::yield_now();
        }
    }

    /// What a client of a stopped server may see: a refused connection, or
    /// one that answers 503 or closes, but never one that hangs.
    fn refused_not_hanging(address: SocketAddr) {
        match TcpStream::connect_timeout(&address, LONG) {
            Err(_) => {}
            Ok(mut stream) => {
                stream.set_read_timeout(Some(LONG)).unwrap();
                let _ = stream.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
                let mut out = Vec::new();
                match stream.read_to_end(&mut out) {
                    Ok(_) => assert!(out.is_empty() || out.starts_with(b"HTTP/1.1 503"), "{}", String::from_utf8_lossy(&out)),
                    Err(e) => assert!(
                        !matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock),
                        "the connection was left hanging"
                    ),
                }
            }
        }
    }

    #[test]
    fn serve_still_serves_as_before() {
        let address = super::start(router(Arc::new(AtomicUsize::new(0))));
        let mut stream = connect(address);
        stream.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        assert_eq!(status(&out), "200");
        assert!(!out.contains("Connection: close\r\nConnection"));
        // The free function is a server nobody can stop.
        let _: fn(TcpListener, Router<Handler>) -> std::io::Result<()> = serve;
    }

    #[test]
    fn an_idle_server_stops_and_refuses_what_comes_after() {
        let (address, stopper, served) = start_on("127.0.0.1:0", router(Arc::new(AtomicUsize::new(0))));
        assert!(!stopper.is_stopping());
        assert_eq!(stopper.stop(LONG), Report { cut_off: 0, woken: true });
        assert!(stopper.is_stopping());
        served.join().unwrap().unwrap();
        refused_not_hanging(address);
        // Again, from another handle: harmless, and nothing is left to cut off.
        assert_eq!(stopper.clone().stop(LONG), Report { cut_off: 0, woken: true });
    }

    #[test]
    fn a_stop_with_no_deadline_at_all_waits_and_does_not_overflow() {
        let (_, stopper, served) = start_on("127.0.0.1:0", router(Arc::new(AtomicUsize::new(0))));
        assert_eq!(stopper.stop(Duration::MAX), Report { cut_off: 0, woken: true });
        served.join().unwrap().unwrap();
    }

    #[test]
    fn a_stop_before_serve_began_ends_serve_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::new(listener).unwrap();
        let stopper = server.stopper();
        let stopped = stop_in_thread(&stopper, LONG);
        begun(&stopper);
        // The wake-up connection waits in the queue until `serve` accepts it.
        server.serve(router(Arc::new(AtomicUsize::new(0)))).unwrap();
        assert_eq!(stopped.join().unwrap(), Report { cut_off: 0, woken: true });
    }

    /// A server whose `stop` knocks at a port where nobody listens.
    fn start_unreachable() -> (SocketAddr, Stopper, Served) {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let Server { listener, shared } = Server::new(listener).unwrap();
        let shared = Arc::into_inner(shared).unwrap();
        let server = Server { listener, shared: Arc::new(Shared { wake: vec![closed], ..shared }) };
        let stopper = server.stopper();
        (address, stopper, std::thread::spawn(move || server.serve(router(Arc::new(AtomicUsize::new(0))))))
    }

    #[test]
    fn a_client_that_comes_before_the_wake_up_ends_the_loop_as_well() {
        let (address, stopper, served) = start_unreachable();
        let stopped = stop_in_thread(&stopper, LONG);
        begun(&stopper);
        refused_not_hanging(address);
        assert_eq!(stopped.join().unwrap(), Report { cut_off: 0, woken: true });
        served.join().unwrap().unwrap();
    }

    #[test]
    fn a_loop_that_nobody_wakes_is_told_and_ends_with_the_next_client() {
        let (address, stopper, served) = start_unreachable();
        let began = Instant::now();
        assert_eq!(stopper.stop(LONG), Report { cut_off: 0, woken: false });
        assert!(began.elapsed() >= WAKE_TIMEOUT && began.elapsed() < LONG / 2, "{:?}", began.elapsed());
        refused_not_hanging(address);
        served.join().unwrap().unwrap();
    }

    #[test]
    fn a_listener_on_every_address_is_woken_through_loopback() {
        let (address, stopper, served) = start_on("0.0.0.0:0", router(Arc::new(AtomicUsize::new(0))));
        assert!(address.ip().is_unspecified());
        assert_eq!(stopper.stop(LONG), Report { cut_off: 0, woken: true });
        served.join().unwrap().unwrap();
    }

    #[test]
    fn an_idle_kept_connection_is_closed_at_once_not_after_the_timeout() {
        let (address, stopper, served) = start_on("127.0.0.1:0", router(Arc::new(AtomicUsize::new(0))));
        let mut idle = connect(address);
        idle.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
        let first = read_answer(&mut idle);
        assert!(!first.contains("Connection: close"), "{first}");
        let began = Instant::now();
        assert_eq!(stopper.stop(LONG), Report { cut_off: 0, woken: true });
        assert!(began.elapsed() < TIMEOUT / 2, "{:?}", began.elapsed());
        let mut rest = Vec::new();
        idle.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "no answer is owed to an idle line: {rest:?}");
        served.join().unwrap().unwrap();
    }

    #[test]
    fn a_request_in_flight_is_finished_and_closed_and_pipelined_ones_are_not_started() {
        let (router, began, release) = slow_router();
        let (address, stopper, served) = start_on("127.0.0.1:0", router);
        let mut client = connect(address);
        client.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
        began.recv().unwrap();
        let stopped = stop_in_thread(&stopper, LONG);
        begun(&stopper);
        release.send(()).unwrap();
        let mut out = String::new();
        client.read_to_string(&mut out).unwrap();
        assert_eq!(status(&out), "200", "{out}");
        assert!(out.ends_with("Connection: close\r\nContent-Length: 4\r\n\r\nslow"), "{out}");
        assert_eq!(out.matches("HTTP/1.1 ").count(), 1, "{out}");
        assert_eq!(stopped.join().unwrap(), Report { cut_off: 0, woken: true });
        served.join().unwrap().unwrap();
    }

    #[test]
    fn what_never_ends_is_cut_off_at_the_deadline_and_counted() {
        let (router, began, release) = slow_router();
        let (address, stopper, served) = start_on("127.0.0.1:0", router);
        let mut stuck = connect(address);
        stuck.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
        began.recv().unwrap();
        let report = stopper.stop(Duration::from_millis(100));
        assert_eq!(report, Report { cut_off: 1, woken: true });
        served.join().unwrap().unwrap();
        // The client sees the connection end without an answer.
        let mut out = Vec::new();
        let _ = stuck.read_to_end(&mut out);
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        // Let the handler go so its thread ends.
        release.send(()).unwrap();
    }

    #[test]
    fn a_new_connection_while_the_last_request_drains_is_refused_not_left_hanging() {
        let (router, began, release) = slow_router();
        let (address, stopper, served) = start_on("127.0.0.1:0", router);
        let mut busy = connect(address);
        busy.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
        began.recv().unwrap();
        let stopped = stop_in_thread(&stopper, LONG);
        begun(&stopper);
        // `serve` returns once its listener is closed and the drain is done,
        // so wait for the listener's end by asking until the system refuses.
        let limit = Instant::now() + LONG;
        loop {
            refused_not_hanging(address);
            if TcpStream::connect_timeout(&address, LONG).is_err() {
                break;
            }
            assert!(Instant::now() < limit, "the listener stayed open");
            std::thread::yield_now();
        }
        release.send(()).unwrap();
        let mut out = String::new();
        busy.read_to_string(&mut out).unwrap();
        assert_eq!(status(&out), "200", "{out}");
        assert_eq!(stopped.join().unwrap(), Report { cut_off: 0, woken: true });
        served.join().unwrap().unwrap();
    }

    #[test]
    fn a_full_connection_limit_does_not_stop_the_stop() {
        let _turn = super::HEAVY.lock().unwrap_or_else(|p| p.into_inner());
        let (address, stopper, served) = start_on("127.0.0.1:0", router(Arc::new(AtomicUsize::new(0))));
        let held: Vec<TcpStream> = (0..MAX_CONNECTIONS)
            .map(|_| {
                let mut stream = connect(address);
                stream.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
                read_answer(&mut stream);
                stream
            })
            .collect();
        assert_eq!(stopper.stop(LONG), Report { cut_off: 0, woken: true });
        served.join().unwrap().unwrap();
        drop(held);
    }
}

fn sized() -> Router<Handler> {
    let five = |length: u64| {
        let mut left = vec![b"ab".to_vec(), b"cde".to_vec()].into_iter();
        Response::streaming_sized(200, length, std::iter::from_fn(move || left.next().map(Ok)))
    };
    let (a, b, c) = (five, five, five);
    Router::new()
        .route("GET", "/five", Box::new(move |_: &Call| a(5)) as Handler)
        .route("GET", "/short", Box::new(move |_: &Call| b(6)) as Handler)
        .route("GET", "/long", Box::new(move |_: &Call| c(4)) as Handler)
        .route("GET", "/hi", Box::new(|_: &Call| Response::text(200, "hi")) as Handler)
}

#[test]
fn a_sized_stream_is_written_as_it_is_and_cut_when_its_pieces_miss_the_length() {
    let router = sized();
    // Exactly as long as promised: no chunks, and the connection goes on, for 1.1 and 1.0.
    let out = exchange(&router, b"GET /five HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert!(out.starts_with("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabcdeHTTP/1.1 200 OK\r\n"), "{out}");
    assert_eq!(answers(&out), 2, "{out}");
    let out = exchange(&router, b"GET /five HTTP/1.0\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 5\r\n\r\nabcde");
    // Too short: the pieces end at 5 of 6, nothing more is answered, so the client sees the cut.
    let out = exchange(&router, b"GET /short HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!((answers(&out), out.ends_with("\r\n\r\nabcde")), (1, true), "{out}");
    // Too long: what would pass 4 is not written.
    let out = exchange(&router, b"GET /long HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!((answers(&out), out.ends_with("Content-Length: 4\r\n\r\nab")), (1, true), "{out}");
}

/// A client with a clock: bytes it sends arrive at once for the first `fast`
/// bytes, then one at a time every `delay`; what is written is taken `room`
/// bytes at a time, every `delay`, the way a slow reader does it. It sleeps
/// for real, so a deadline that does not hold shows as a result that is
/// wrong, never as a test that waits long.
struct Slow {
    input: Cursor<Vec<u8>>,
    fast: usize,
    room: usize,
    delay: Duration,
    /// The largest `write` that was given to it.
    largest: usize,
    output: Vec<u8>,
}

impl Slow {
    fn new(request: &[u8], fast: usize, room: usize, delay: Duration) -> Slow {
        Slow { input: Cursor::new(request.to_vec()), fast, room, delay, largest: 0, output: Vec::new() }
    }
}

impl Read for Slow {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let at = self.input.position() as usize;
        let n = if at < self.fast { buf.len().min(self.fast - at) } else { std::thread::sleep(self.delay); 1.min(buf.len()) };
        self.input.read(&mut buf[..n])
    }
}

impl Write for Slow {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::thread::sleep(self.delay);
        self.largest = self.largest.max(buf.len());
        let n = buf.len().min(self.room);
        self.output.extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What `run` makes of `client` when one request may take `timeout`.
fn serve_slow(client: &mut Slow, router: &Router<Handler>, timeout: Duration) -> std::io::Result<()> {
    let never = AtomicBool::new(false);
    run(client, router, &Life { stopping: &never, set_timeout: None, set_write_timeout: None, timeout, peer: None, can_switch: false, reserve: None }).map(drop)
}

fn big() -> Router<Handler> {
    Router::new()
        .route("GET", "/big", Box::new(|_: &Call| Response::text(200, &"x".repeat(40_000))) as Handler)
        .route("GET", "/stream", Box::new(|_: &Call| {
            let mut left = 1;
            Response::streaming(200, std::iter::from_fn(move || {
                left -= 1;
                (left >= 0).then(|| Ok(vec![b'x'; 40_000]))
            }))
        }) as Handler)
        .route("POST", "/echo", Box::new(|call: &Call| Response::text(200, &String::from_utf8_lossy(call.body))) as Handler)
}

const GET_BIG: &[u8] = b"GET /big HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";

#[test]
fn a_client_that_reads_slowly_cannot_hold_a_response_or_a_streamed_piece_past_the_timeout() {
    // It takes 1000 bytes every 20 ms: the 40 KB answer needs 800 ms and
    // makes progress with every `write`, so only a deadline for the whole
    // write stops it. Each `write` of a socket has the timeout again.
    let mut client = Slow::new(GET_BIG, usize::MAX, 1000, Duration::from_millis(20));
    let result = serve_slow(&mut client, &big(), Duration::from_millis(200));
    assert_eq!(result.map_err(|e| e.kind()), Err(std::io::ErrorKind::TimedOut));
    assert!(client.output.len() < 40_000, "it was written in full");
    // One piece of a streamed answer has the same limit.
    let request = b"GET /stream HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";
    let mut client = Slow::new(request, usize::MAX, 1000, Duration::from_millis(20));
    let result = serve_slow(&mut client, &big(), Duration::from_millis(200));
    assert_eq!(result.map_err(|e| e.kind()), Err(std::io::ErrorKind::TimedOut));
    // The same client, with time enough, gets all of it.
    let mut client = Slow::new(GET_BIG, usize::MAX, 1000, Duration::from_millis(1));
    serve_slow(&mut client, &big(), Duration::from_secs(30)).unwrap();
    assert!(client.output.len() > 40_000);
}

#[test]
fn a_write_is_given_at_most_a_slice_so_the_deadline_is_checked_between_slices() {
    // On macOS the timeout of a socket counts each wait for room, not the
    // whole `write`, so a large one to a slow reader never ends.
    let mut client = Slow::new(GET_BIG, usize::MAX, usize::MAX, Duration::ZERO);
    let router = Router::new().route("GET", "/big", Box::new(|_: &Call| Response::text(200, &"x".repeat(3 * WRITE_SLICE))) as Handler);
    serve_slow(&mut client, &router, TIMEOUT).unwrap();
    assert!(client.output.len() > 3 * WRITE_SLICE);
    assert_eq!(client.largest, WRITE_SLICE);
}

#[test]
fn a_client_that_trickles_its_head_is_cut_at_the_timeout() {
    // One byte every 10 ms, and no pause longer than that: only a deadline
    // for the whole request stops it.
    let mut client = Slow::new(b"GET /big HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n", 0, usize::MAX, Duration::from_millis(10));
    let result = serve_slow(&mut client, &big(), Duration::from_millis(100));
    assert_eq!(result.map_err(|e| e.kind()), Err(std::io::ErrorKind::TimedOut));
    assert!(client.output.is_empty(), "no answer to a request that did not arrive");
}

#[test]
fn a_client_that_trickles_a_body_is_cut_at_the_timeout() {
    let head = b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 60\r\n\r\n";
    let mut request = head.to_vec();
    request.extend(vec![b'y'; 60]);
    let mut client = Slow::new(&request, head.len(), usize::MAX, Duration::from_millis(10));
    let result = serve_slow(&mut client, &big(), Duration::from_millis(150));
    assert_eq!(result.map_err(|e| e.kind()), Err(std::io::ErrorKind::TimedOut));
    assert!(client.output.is_empty());
}

#[test]
fn a_client_that_trickles_a_chunked_body_is_cut_at_the_timeout() {
    let head = b"POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    let mut request = head.to_vec();
    for _ in 0..30 {
        request.extend(b"1\r\nz\r\n");
    }
    request.extend(b"0\r\n\r\n");
    let mut client = Slow::new(&request, head.len(), usize::MAX, Duration::from_millis(10));
    let result = serve_slow(&mut client, &big(), Duration::from_millis(150));
    assert_eq!(result.map_err(|e| e.kind()), Err(std::io::ErrorKind::TimedOut));
    assert!(client.output.is_empty());
}

#[test]
fn a_slow_client_within_the_timeout_is_served() {
    let head = b"POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\nConnection: close\r\n\r\n";
    let mut request = head.to_vec();
    request.extend(b"hello");
    let mut client = Slow::new(&request, 0, usize::MAX, Duration::from_millis(1));
    serve_slow(&mut client, &big(), Duration::from_secs(30)).unwrap();
    assert!(String::from_utf8(client.output).unwrap().ends_with("hello"));
}

#[test]
fn a_handler_sees_the_client_address_over_a_socket_and_none_on_a_pipe() {
    let router = || {
        Router::new().route("GET", "/who", Box::new(|call: &Call| {
            let text = match call.peer {
                Some(peer) => format!("{} {}", peer.ip(), peer.port()),
                None => "none".to_string(),
            };
            Response::text(200, &text)
        }) as Handler)
    };
    let address = start(router());
    let mut stream = TcpStream::connect(address).unwrap();
    let port = stream.local_addr().unwrap().port();
    stream.write_all(b"GET /who HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    assert!(out.ends_with(&format!("127.0.0.1 {port}")), "{out}");
    let out = exchange(&router(), b"GET /who HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert!(out.ends_with("none"), "{out}");
}

mod switch;

#[cfg(unix)]
mod asynchronous;
