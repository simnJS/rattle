//! `serve_async` over real loopback sockets: connections that stall, and
//! handlers whose futures wait on a timer or a socket, hold up no other, and
//! every handler runs on the server's one thread; the refusals of `serve`,
//! on the first request of a connection and on a later one; many requests on
//! one connection, pipelined ones in order, and the same rules as `serve`
//! for when it closes; the connection limit, which a kept connection counts
//! in; and the timeouts, for a client that sends nothing (before its first
//! request or between two), one that trickles a request and one that does
//! not read its answer.

use super::{answers, read_answer, status, HEAVY};
use crate::asynchronous::serve_with;
use crate::{async_handler, serve_async, AsyncHandler, Call, Handler, Respond, CONTINUE, MAX_BODY, MAX_CONNECTIONS, MAX_REQUESTS, TIMEOUT};
use http::request::MAX_HEAD;
use http::response::Response;
use http::router::Router;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::{sleep, ThreadId};
use std::time::{Duration, Instant};

/// The longest a test waits for an answer: a server that keeps a connection
/// it should have answered or closed fails the test instead of hanging it.
const WAIT: Duration = Duration::from_secs(5);

/// The length of the body of `GET /big`: more than the socket buffers of
/// both ends hold, so a client that does not read keeps it from being sent.
const BIG: usize = 32 << 20;

/// How long the future of `GET /slow` waits on a runtime timer.
const SLOW: Duration = Duration::from_secs(1);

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

/// Routes whose handlers give futures. `/slow` waits `SLOW` on a runtime
/// timer, `/relay` answers what it reads from `upstream`; the threads that
/// polled `/slow` and `/hi` to their end go in `seen`.
fn waiting(seen: Seen, upstream: SocketAddr) -> Router<AsyncHandler> {
    let hi = Arc::clone(&seen);
    Router::new()
        .route("GET", "/slow", async_handler(move |_| {
            let seen = Arc::clone(&seen);
            Box::pin(async move {
                runtime::sleep(SLOW).await;
                seen.lock().unwrap().push(std::thread::current().id());
                Response::text(200, "late")
            })
        }))
        .route("GET", "/hi", async_handler(move |_| {
            let seen = Arc::clone(&hi);
            Box::pin(async move {
                seen.lock().unwrap().push(std::thread::current().id());
                Response::text(200, "hi")
            })
        }))
        .route("GET", "/relay", async_handler(move |_| {
            Box::pin(async move {
                let stream = runtime::net::TcpStream::connect(upstream).await.unwrap();
                let mut out = Vec::new();
                stream.read_to_end(&mut out).await.unwrap();
                Response::text(200, &String::from_utf8_lossy(&out))
            })
        }))
        // The call is used after a wait: the future borrows it.
        .route("POST", "/echo/:name", async_handler(|call| {
            Box::pin(async move {
                runtime::yield_now().await;
                Response::text(200, &format!("{} {} {:?}", call.param("name").unwrap(), String::from_utf8_lossy(call.body), call.peer))
            })
        }))
        .route("GET", "/panic/:when", async_handler(|call| {
            if call.param("when") == Some("now") {
                panic!("handler bug, in the call");
            }
            Box::pin(async move {
                runtime::yield_now().await;
                if call.param("when") == Some("later") {
                    panic!("handler bug, in the future");
                }
                Response::text(200, "no panic")
            })
        }))
}

/// Starts the server on a thread of its own, the only thread it runs on,
/// with `TIMEOUT` or a shorter `limit`: its address, and that thread.
fn start(router: Router<Handler>, limit: Option<Duration>) -> (SocketAddr, ThreadId) {
    start_with(move || router, limit)
}

/// `start` for a router made on the server's thread, as one of
/// `AsyncHandler`s, which stay on their thread, has to be.
fn start_with<H: Respond + 'static>(make: impl FnOnce() -> Router<H> + Send + 'static, limit: Option<Duration>) -> (SocketAddr, ThreadId) {
    let listener = runtime::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || match limit {
        None => runtime::block_on(serve_async(listener, make())),
        Some(limit) => runtime::block_on(serve_with(listener, make(), limit)),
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

/// Sends `requests` on a connection of its own, says that no more will
/// come, and reads until the server closes it.
fn ask(address: SocketAddr, requests: &[u8]) -> String {
    let mut stream = connect(address);
    stream.write_all(requests).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    rest(&mut stream)
}

/// An answer of `/hi` or `/echo`, as the server writes it.
fn ok(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\n{CT}Content-Length: {}\r\n\r\n{body}", body.len())
}

/// The same, as the last answer of its connection.
fn last(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\n{CT}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

const HI: &str = "GET /hi HTTP/1.1\r\nHost: a\r\n\r\n";
const HI_CLOSE: &str = "GET /hi HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";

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
    assert_eq!(out, ok("b hello"));
    assert!(began.elapsed() < TIMEOUT / 4, "it waited {:?}", began.elapsed());
    // The stalled ones were only waiting: each is answered once it goes on.
    in_body.write_all(b"llo").unwrap();
    in_head.write_all(b"P/1.1\r\nHost: a\r\n\r\n").unwrap();
    assert_eq!(read_answer(&mut in_body), ok("a hello"));
    assert_eq!(read_answer(&mut in_head), ok("hi"));
    // The three handlers ran on the server's thread: no thread per connection.
    assert_eq!(*seen.lock().unwrap(), [server; 3]);
}

#[test]
fn two_and_three_requests_share_one_connection_until_one_asks_to_close() {
    let (address, _) = start(router(&Seen::default()), None);
    for kept in [1, 2] {
        let mut stream = connect(address);
        let mine = stream.local_addr().unwrap();
        // Each is answered, without `Connection: close`, before the next is sent.
        for n in 0..kept {
            stream.write_all(format!("POST /echo/{n} HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\n{n}").as_bytes()).unwrap();
            assert_eq!(read_answer(&mut stream), ok(&format!("{n} {n}")));
        }
        // The handler sees the client's address on a later request too.
        stream.write_all(b"GET /who HTTP/1.1\r\nHost: a\r\nconnection: Close\r\n\r\n").unwrap();
        assert_eq!(rest(&mut stream), last(&format!("Some({mine})")));
    }
}

#[test]
fn pipelined_requests_are_answered_in_order_and_a_head_answer_has_no_body() {
    let (address, _) = start(router(&Seen::default()), Some(Duration::from_secs(2)));
    // A body, a HEAD, a chunked body (its extensions and trailers dropped),
    // and one that asks to close, sent in one go or cut in the middle of one.
    let requests = [
        "POST /echo/a HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\n1",
        "HEAD /hi HTTP/1.1\r\nHost: a\r\n\r\n",
        "POST /echo/c HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n1;x=y\r\n3\r\n0\r\nX-T: 1\r\n\r\n",
        HI_CLOSE,
    ]
    .concat();
    let head = ok("hi").strip_suffix("hi").unwrap().to_string();
    let want = [ok("a 1"), head, ok("c 3"), last("hi")].concat();
    for cut in [requests.len(), 40, 60, 90, 150] {
        let mut stream = connect(address);
        stream.write_all(&requests.as_bytes()[..cut]).unwrap();
        sleep(Duration::from_millis(50));
        stream.write_all(&requests.as_bytes()[cut..]).unwrap();
        assert_eq!(rest(&mut stream), want, "cut at {cut}");
    }
}

#[test]
fn a_connection_closes_where_serve_closes_it_and_reads_nothing_behind() {
    let seen = Seen::default();
    let (address, _) = start(router(&seen), None);
    // Each of these is followed by text that would be a good request if the
    // server read on; none of it may be answered or reach a handler.
    let lookalike = "POST /echo/evil HTTP/1.1\r\nHost: a\r\nContent-Length: 0\r\n\r\n";
    let n = lookalike.len();
    let cases = [
        ("GET /hi HTTP/1.1\r\nHost: a\r\nConnection: keep-alive, CLOSE\r\n\r\n".to_string(), "200"),
        ("GET /hi HTTP/1.0\r\nConnection: keep-alive\r\n\r\n".to_string(), "200"),
        (format!("POST /nope HTTP/1.1\r\nHost: a\r\nContent-Length: {n}\r\n\r\n"), "404"),
        (format!("GET /echo/x HTTP/1.1\r\nHost: a\r\nContent-Length: {n}\r\n\r\n"), "405"),
        ("POST /echo/x HTTP/1.1\r\nHost: a\r\nbad header\r\n\r\n".to_string(), "400"),
        ("GET /panic HTTP/1.1\r\nHost: a\r\n\r\n".to_string(), "500"),
    ];
    for (request, want) in &cases {
        let out = ask(address, format!("{request}{lookalike}").as_bytes());
        assert_eq!((answers(&out), status(&out)), (1, *want), "{request}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{request}: {out}");
    }
    // A 404 or 405 with no body leaves nothing behind: the next one is answered.
    let out = ask(address, format!("GET /nope HTTP/1.1\r\nHost: a\r\n\r\n{HI_CLOSE}").as_bytes());
    assert_eq!((answers(&out), status(&out)), (2, "404"), "{out}");
    assert!(out.ends_with(&last("hi")), "{out}");
    // Only the two `/hi` asked for ran; no `/echo/evil`.
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn the_last_allowed_request_is_answered_with_close_and_the_next_is_not() {
    let (address, _) = start(router(&Seen::default()), None);
    let out = ask(address, HI.repeat(MAX_REQUESTS + 1).as_bytes());
    assert_eq!(answers(&out), MAX_REQUESTS, "{out}");
    assert_eq!(out.matches("Connection: close").count(), 1, "{out}");
    assert!(out.ends_with(&last("hi")), "only the last answer closes: {out}");
}

#[test]
fn refused_requests_get_their_status_and_never_reach_a_handler_on_any_request_of_a_connection() {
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
        // With no body to leave unread, these two keep the connection.
        ("POST /nope HTTP/1.1\r\nHost: a\r\n\r\n".to_string(), "404"),
        ("GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n".to_string(), "405"),
        // Chunked bodies: malformed, too large, too long a line.
        (format!("{post}{te}\r\nzz\r\n"), "400"),
        (format!("{post}{te}\r\n{:x}\r\n", MAX_BODY + 1), "413"),
        (format!("{post}{te}\r\n{}\r\n", "0".repeat(2000)), "431"),
    ];
    // Each first on a new connection, then behind a request that was
    // answered and kept the connection: the limits hold for every request.
    let who = "GET /who HTTP/1.1\r\nHost: a\r\n\r\n";
    for before in ["", who] {
        for (request, want) in &cases {
            let out = ask(address, format!("{before}{request}").as_bytes());
            // The refusal is the last answer.
            let answer = &out[out.rfind("HTTP/1.1 ").unwrap_or(0)..];
            assert_eq!(answers(&out), 1 + usize::from(!before.is_empty()), "{before}{request:.200}: {out}");
            assert_eq!(status(answer), *want, "{before}{request:.200}: {out}");
            let keeps = matches!(*want, "404" | "405");
            assert_eq!(answer.contains("Connection: close\r\n"), !keeps, "{before}{request:.200}: {out}");
        }
        assert!(ask(address, format!("{before}GET /echo/x HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes()).contains("Allow: POST\r\n"));
        // A head, a body and a chunked body that the client ends early.
        for request in [post.to_string(), format!("{post}Content-Length: 9\r\n\r\nshort"), format!("{post}{te}\r\n5\r\nhel")] {
            let out = ask(address, format!("{before}{request}").as_bytes());
            let answer = &out[out.rfind("HTTP/1.1 ").unwrap()..];
            assert_eq!(status(answer), "400", "{before}{request}: {out}");
        }
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn expect_100_continue_gets_100_before_the_body_is_read() {
    let (address, _) = start(router(&Seen::default()), None);
    // A client that sends no body until the 100 comes, on its first request
    // and on its second.
    let mut stream = connect(address);
    for name in ["x", "y"] {
        stream.write_all(format!("POST /echo/{name} HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 5\r\n\r\n").as_bytes()).unwrap();
        let mut interim = [0u8; 25];
        stream.read_exact(&mut interim).expect("no 100 Continue in time");
        assert_eq!(&interim[..], CONTINUE);
        stream.write_all(b"hello").unwrap();
        assert_eq!(read_answer(&mut stream), ok(&format!("{name} hello")));
    }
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
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
}

#[test]
fn what_this_server_cannot_send_yet_gets_501_and_closes_the_connection() {
    let (address, _) = start(router(&Seen::default()), None);
    for path in ["/stream", "/switch"] {
        // The request behind it is not answered.
        let out = ask(address, format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n{HI}").as_bytes());
        assert_eq!((answers(&out), status(&out)), (1, "501"), "{path}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{path}: {out}");
    }
}

#[test]
fn past_the_connection_limit_a_new_connection_gets_503_and_a_closed_one_gives_its_place_back() {
    let _turn = HEAVY.lock().unwrap_or_else(|p| p.into_inner());
    let (address, _) = start(router(&Seen::default()), None);
    // One place is held by a connection kept between two requests, the
    // others by requests that never end.
    let mut kept = connect(address);
    kept.write_all(HI.as_bytes()).unwrap();
    assert_eq!(read_answer(&mut kept), ok("hi"));
    let mut held: Vec<TcpStream> = (1..MAX_CONNECTIONS)
        .map(|_| {
            let mut stream = connect(address);
            stream.write_all(b"POST /echo/x HTTP/1.1\r\nHost: a\r\n").unwrap();
            stream
        })
        .collect();
    let out = rest(&mut connect(address));
    assert_eq!(status(&out), "503", "{out}");
    // The kept one still has its place: its next request is answered.
    kept.write_all(HI.as_bytes()).unwrap();
    assert_eq!(read_answer(&mut kept), ok("hi"));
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
                let _ = stream.write_all(HI_CLOSE.as_bytes()).and_then(|()| stream.read_to_end(&mut out));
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
fn a_kept_connection_that_goes_quiet_is_closed_after_the_timeout_with_no_answer() {
    let limit = Duration::from_millis(300);
    let (address, _) = start(router(&Seen::default()), Some(limit));
    let mut stream = connect(address);
    stream.write_all(HI.as_bytes()).unwrap();
    assert_eq!(read_answer(&mut stream), ok("hi"));
    let began = Instant::now();
    let out = rest(&mut stream);
    let took = began.elapsed();
    assert!(out.is_empty(), "{out}");
    assert!(took >= limit - Duration::from_millis(50), "closed after {took:?}");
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
    // On a new connection, and on one that a request was answered on.
    for before in [false, true] {
        for fast in [0, head.len()] {
            let mut stream = connect(address);
            if before {
                stream.write_all(b"GET /who HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
                assert!(read_answer(&mut stream).starts_with("HTTP/1.1 200 OK\r\n"));
            }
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
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn a_client_that_does_not_read_its_answer_is_cut_at_the_timeout_and_holds_up_no_other() {
    let limit = Duration::from_secs(1);
    let (address, _) = start(router(&Seen::default()), Some(limit));
    // Its first answer, or its second, fills the buffers, and the server
    // waits for room for the rest.
    let mut first = connect(address);
    first.write_all(b"GET /big HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    let mut second = connect(address);
    second.write_all(HI.as_bytes()).unwrap();
    assert_eq!(read_answer(&mut second), ok("hi"));
    second.write_all(b"GET /big HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    sleep(Duration::from_millis(200));
    let began = Instant::now();
    let out = ask(address, HI.as_bytes());
    assert_eq!(out, ok("hi"));
    assert!(began.elapsed() < limit / 2, "it waited {:?}", began.elapsed());
    // Well past the timeout the server has given up: each answer is cut short.
    sleep(limit + Duration::from_secs(1));
    for slow in [&mut first, &mut second] {
        let mut got = Vec::new();
        let _ = slow.read_to_end(&mut got);
        assert!(got.starts_with(b"HTTP/1.1 200 OK\r\n"), "{:?}", String::from_utf8_lossy(&got[..got.len().min(100)]));
        assert!(got.len() < BIG, "the whole answer was written: {} bytes", got.len());
    }
}

#[test]
fn a_slow_async_handler_waits_beside_the_other_connections_on_the_one_thread() {
    let seen = Seen::default();
    let mine = Arc::clone(&seen);
    let unused = "127.0.0.1:9".parse().unwrap();
    let (address, server) = start_with(move || waiting(mine, unused), None);
    let began = Instant::now();
    let mut slow = connect(address);
    slow.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    // While its future waits on a timer, other connections are answered at once.
    for _ in 0..3 {
        assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
    }
    assert!(began.elapsed() < SLOW / 2, "they waited {:?}", began.elapsed());
    assert_eq!(read_answer(&mut slow), ok("late"));
    assert!(began.elapsed() >= SLOW, "answered after {:?}", began.elapsed());
    // Its connection is kept, and serves the next request.
    slow.write_all(HI_CLOSE.as_bytes()).unwrap();
    assert_eq!(rest(&mut slow), last("hi"));
    // Every future was polled to its end on the server's thread.
    assert_eq!(*seen.lock().unwrap(), [server; 5]);
}

#[test]
fn an_async_handler_that_waits_on_a_socket_holds_up_no_other() {
    let upstream = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = upstream.local_addr().unwrap();
    let (accepted, has_accepted) = channel();
    let (go, wait) = channel::<()>();
    let other = std::thread::spawn(move || {
        let (mut stream, _) = upstream.accept().unwrap();
        accepted.send(()).unwrap();
        wait.recv().unwrap();
        stream.write_all(b"pong").unwrap();
    });
    let (address, _) = start_with(move || waiting(Seen::default(), at), None);
    let mut relay = connect(address);
    relay.write_all(b"GET /relay HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    has_accepted.recv_timeout(WAIT).expect("the handler never connected");
    // Its future waits to read from the other side: another connection is answered.
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
    relay.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let early = relay.read(&mut [0u8; 1]);
    assert!(early.as_ref().is_err_and(|e| matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)), "{early:?}");
    go.send(()).unwrap();
    other.join().unwrap();
    relay.set_read_timeout(Some(WAIT)).unwrap();
    assert_eq!(read_answer(&mut relay), ok("pong"));
}

#[test]
fn an_async_handler_gets_the_call_and_a_panic_in_it_is_a_500() {
    let unused = "127.0.0.1:9".parse().unwrap();
    let (address, _) = start_with(move || waiting(Seen::default(), unused), None);
    // The params, the body and the peer, on two requests of one connection.
    let mut stream = connect(address);
    let mine = stream.local_addr().unwrap();
    stream.write_all(b"POST /echo/a HTTP/1.1\r\nHost: a\r\nContent-Length: 2\r\n\r\nhePOST /echo/b HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nyo\r\n0\r\n\r\n").unwrap();
    assert_eq!(read_answer(&mut stream), ok(&format!("a he Some({mine})")));
    assert_eq!(read_answer(&mut stream), ok(&format!("b yo Some({mine})")));
    // A panic in the call, or in the future after it waited: 500, and the
    // connection closes. The server goes on.
    for when in ["now", "later"] {
        let out = ask(address, format!("GET /panic/{when} HTTP/1.1\r\nHost: a\r\n\r\n{HI}").as_bytes());
        assert_eq!((answers(&out), status(&out)), (1, "500"), "{when}: {out}");
        assert!(out.contains("Connection: close\r\n"), "{when}: {out}");
    }
    assert_eq!(ask(address, b"GET /panic/never HTTP/1.1\r\nHost: a\r\n\r\n"), ok("no panic"));
}
