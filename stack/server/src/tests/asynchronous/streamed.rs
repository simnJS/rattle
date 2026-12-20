//! Streamed answers over `serve_async`: the bytes `serve` writes for them
//! (chunks, a promised length, or the end of the connection), cut and closed
//! where `serve` cuts them; a piece is pulled only once the last one is
//! written; and neither a client that reads slowly or stops, nor a slow
//! source, holds up another connection.

use super::{ask, connect, last, ok, rest, start, start_within, HI, HI_CLOSE, WAIT};
use crate::asynchronous::{Limits, LIMITS};
use crate::tests::{answers, dechunk, sized, status, streams};
use crate::{Call, Handler, TIMEOUT};
use http::chunked::{Decoder, Limits as ChunkLimits};
use http::response::Response;
use http::router::Router;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// `/large` has this many pieces of `PIECE` bytes: 64 MiB, far more than
/// the socket buffers of both ends hold, so a client that does not read
/// keeps the rest from being written.
const PIECES: usize = 1024;
const PIECE: usize = 64 << 10;

/// `/drip` has this many pieces of one byte, and its source takes `DRIP` to
/// make each, holding the thread meanwhile.
const DRIPS: usize = 200;
const DRIP: Duration = Duration::from_millis(10);

/// `/large` and `/drip`, which count the pieces pulled in `pulled`, and `/hi`.
fn slow(pulled: Arc<AtomicUsize>) -> Router<Handler> {
    let drips = Arc::clone(&pulled);
    Router::new()
        .route("GET", "/large", Box::new(move |_: &Call| {
            let pulled = Arc::clone(&pulled);
            Response::streaming(200, (0..PIECES).map(move |n| {
                pulled.fetch_add(1, Ordering::SeqCst);
                Ok(vec![b'a' + (n % 26) as u8; PIECE])
            }))
        }) as Handler)
        .route("GET", "/drip", Box::new(move |_: &Call| {
            let pulled = Arc::clone(&drips);
            Response::streaming(200, (0..DRIPS).map(move |_| {
                sleep(DRIP);
                pulled.fetch_add(1, Ordering::SeqCst);
                Ok(b"x".to_vec())
            }))
        }) as Handler)
        .route("GET", "/hi", Box::new(|_: &Call| Response::text(200, "hi")) as Handler)
}

/// The body of `/large`, whole.
fn large_body() -> Vec<u8> {
    (0..PIECES).flat_map(|n| vec![b'a' + (n % 26) as u8; PIECE]).collect()
}

/// Reads one chunked answer off a connection that stays open, `step` bytes
/// at a time with `pause` between two reads: its head, and its body decoded.
fn read_chunked(stream: &mut std::net::TcpStream, step: usize, pause: Duration, mut between: impl FnMut(usize)) -> (String, Vec<u8>) {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    let mut decoder = Decoder::new(ChunkLimits::new(usize::MAX / 2));
    let (mut buffer, mut chunk, mut read) = (Vec::new(), vec![0u8; step], 0);
    while !decoder.is_done() {
        sleep(pause);
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "the body ended early, after {read} bytes");
        read += n;
        buffer.extend_from_slice(&chunk[..n]);
        let used = decoder.feed(&buffer).unwrap();
        buffer.drain(..used);
        between(read);
    }
    assert!(buffer.is_empty(), "bytes past the last chunk");
    (String::from_utf8(head).unwrap(), decoder.into_body())
}

/// Waits until the source has given its first piece.
fn began_to_pull(pulled: &AtomicUsize) {
    let began = Instant::now();
    while pulled.load(Ordering::SeqCst) == 0 {
        assert!(began.elapsed() < WAIT, "the stream never began");
        sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_streamed_response_is_chunked_for_http_1_1_and_until_close_for_http_1_0() {
    let (address, _) = start(streams(Arc::new(AtomicUsize::new(0))), None);
    // HTTP/1.1: chunked with no length, and the connection goes on after the last chunk.
    let out = ask(address, b"GET /pieces HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert_eq!(answers(&out), 2, "{out}");
    assert!(out.starts_with("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n3\r\ncde\r\n0\r\n\r\nHTTP/1.1 200 OK\r\n"), "{out}");
    assert!(!out.contains("Content-Length"), "{out}");
    let second = &out[out.rfind("HTTP/1.1 200").unwrap()..];
    assert!(second.contains("Connection: close\r\n") && dechunk(second) == "abcde", "{second}");
    // HTTP/1.0: no chunks, the end of the connection is the end of the body,
    // and the request behind it is not answered.
    let out = ask(address, b"GET /pieces HTTP/1.0\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabcde");
    // Cut short there, nothing tells the client but the missing end of the body.
    assert_eq!(ask(address, b"GET /cut HTTP/1.0\r\n\r\n"), "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nab");
}

#[test]
fn a_body_that_ends_with_the_connection_closes_it_also_for_http_1_1() {
    let (address, _) = start(streams(Arc::new(AtomicUsize::new(0))), None);
    // `until_close` on HTTP/1.1: only the close can end the body, so the
    // request behind it is not answered.
    let out = ask(address, b"GET /to-close HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabcde");
    // A `HEAD` answer has no body to end, so the connection goes on.
    let out = ask(address, b"HEAD /to-close HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert_eq!(answers(&out), 2, "{out}");
    assert!(!out.contains("Connection: close\r\n\r\nHTTP/1.1"), "{out}");
}

#[test]
fn a_streamed_response_reads_nothing_for_head_204_and_304() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let (address, _) = start(streams(Arc::clone(&pulled)), None);
    let out = ask(address, b"HEAD /pieces HTTP/1.1\r\nHost: a\r\n\r\nGET /nocontent HTTP/1.1\r\nHost: a\r\n\r\nGET /unchanged HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(out, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nHTTP/1.1 204 No Content\r\n\r\nHTTP/1.1 304 Not Modified\r\n\r\n");
    assert_eq!(pulled.load(Ordering::SeqCst), 0);
}

#[test]
fn a_streamed_body_that_fails_is_cut_with_no_end_and_the_connection_closes() {
    let (address, _) = start(streams(Arc::new(AtomicUsize::new(0))), None);
    for path in ["/cut", "/boom"] {
        let out = ask(address, format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
        let body = &out[out.find("\r\n\r\n").unwrap() + 4..];
        // What was sent stays, the last chunk never comes, and nothing else is answered.
        assert_eq!((answers(&out), body), (1, "2\r\nab\r\n"), "{path}: {out}");
    }
    // The server goes on.
    assert_eq!(dechunk(&ask(address, b"GET /pieces HTTP/1.1\r\nHost: a\r\n\r\n")), "abcde");
}

#[test]
fn a_failure_in_the_first_piece_gives_a_clean_500_not_a_cut_200() {
    let (address, _) = start(streams(Arc::new(AtomicUsize::new(0))), None);
    for path in ["/cut-first", "/boom-first"] {
        for version in ["1.1", "1.0"] {
            let out = ask(address, format!("GET {path} HTTP/{version}\r\nHost: a\r\n\r\nGET /pieces HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes());
            assert_eq!((answers(&out), status(&out)), (1, "500"), "{path}: {out}");
            assert!(out.contains("Connection: close\r\n") && out.ends_with("internal server error"), "{out}");
            assert!(!out.contains("Transfer-Encoding"), "{out}");
        }
    }
    // A stream with no pieces is a complete, empty body.
    assert_eq!(ask(address, b"GET /empty HTTP/1.1\r\nHost: a\r\n\r\n"), "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
}

#[test]
fn a_sized_stream_is_written_as_it_is_and_cut_when_its_pieces_miss_the_length() {
    let (address, _) = start(sized(), None);
    // Exactly as long as promised: no chunks, and the connection goes on, for 1.1 and 1.0.
    let out = ask(address, b"GET /five HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert!(out.starts_with("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabcdeHTTP/1.1 200 OK\r\n"), "{out}");
    assert_eq!(answers(&out), 2, "{out}");
    assert_eq!(ask(address, b"GET /five HTTP/1.0\r\n\r\n"), "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 5\r\n\r\nabcde");
    // Too short: the pieces end at 5 of 6, nothing more is answered, so the client sees the cut.
    let out = ask(address, b"GET /short HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!((answers(&out), out.ends_with("\r\n\r\nabcde")), (1, true), "{out}");
    // Too long: what would pass 4 is not written.
    let out = ask(address, b"GET /long HTTP/1.1\r\nHost: a\r\n\r\nGET /hi HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!((answers(&out), out.ends_with("Content-Length: 4\r\n\r\nab")), (1, true), "{out}");
}

#[test]
fn a_large_body_read_slowly_is_pulled_no_faster_than_it_is_read_and_holds_up_no_other() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let (address, _) = start(slow(Arc::clone(&pulled)), None);
    let mut reader = connect(address);
    reader.write_all(b"GET /large HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    began_to_pull(&pulled);
    // It reads nothing for a while: the buffers fill, and the server waits
    // for room instead of pulling the rest of the body.
    sleep(Duration::from_millis(300));
    let stalled = pulled.load(Ordering::SeqCst);
    assert!(stalled > 0 && stalled < PIECES / 2, "{stalled} of {PIECES} pieces pulled while nothing was read");
    // Another connection is answered at once meanwhile.
    let began = Instant::now();
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
    assert!(began.elapsed() < TIMEOUT / 4, "it waited {:?}", began.elapsed());
    // Then it reads 64 KiB every millisecond. Halfway, others are still
    // answered at once, and the source is never far ahead of the reader.
    let mut asked = false;
    let (head, body) = read_chunked(&mut reader, PIECE, Duration::from_millis(1), |read| {
        let ahead = pulled.load(Ordering::SeqCst).saturating_sub(read / PIECE);
        assert!(ahead < PIECES / 2, "{ahead} pieces pulled ahead of the reader");
        if !asked && read > PIECES * PIECE / 2 {
            asked = true;
            let began = Instant::now();
            assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
            assert!(began.elapsed() < TIMEOUT / 4, "it waited {:?}", began.elapsed());
        }
    });
    assert_eq!(head, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
    assert!(asked);
    assert!(body == large_body(), "the body came wrong: {} bytes", body.len());
    // The connection is kept, and serves the next request.
    reader.write_all(b"GET /hi HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
    assert_eq!(rest(&mut reader), last("hi"));
}

#[test]
fn a_slow_source_holds_up_the_other_connections_for_one_piece_not_the_whole_body() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let (address, _) = start(slow(Arc::clone(&pulled)), None);
    let mut dripping = connect(address);
    dripping.write_all(b"GET /drip HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").unwrap();
    began_to_pull(&pulled);
    // Each piece holds the thread for `DRIP`, but the others go on between
    // two: this one is answered long before the body ends.
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
    let done = pulled.load(Ordering::SeqCst);
    assert!(done < DRIPS / 2, "answered only after {done} of {DRIPS} pieces");
    assert_eq!(dechunk(&rest(&mut dripping)), "x".repeat(DRIPS));
}

/// Whether a new connection is taken in and answered, rather than turned
/// away with a 503. It sends nothing until it knows, so that a refusal is
/// read, not reset.
fn served(address: std::net::SocketAddr) -> bool {
    let mut stream = connect(address);
    stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    match stream.read(&mut [0u8; 1]) {
        // Taken in, it waits for a request.
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
            stream.set_read_timeout(Some(WAIT)).unwrap();
            stream.write_all(HI_CLOSE.as_bytes()).unwrap();
            assert_eq!(rest(&mut stream), last("hi"));
            true
        }
        _ => false,
    }
}

#[test]
fn a_client_that_stops_reading_a_stream_is_cut_at_the_timeout_and_gives_its_place_back() {
    let limit = Duration::from_secs(1);
    let pulled = Arc::new(AtomicUsize::new(0));
    let mine = Arc::clone(&pulled);
    // One place: while the client that stopped holds it, others get 503.
    let (address, _) = start_within(move || slow(mine), Limits { timeout: limit, connections: 1, ..LIMITS });
    let mut stopped = connect(address);
    stopped.write_all(b"GET /large HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    let began = Instant::now();
    sleep(Duration::from_millis(200));
    assert_eq!(status(&rest(&mut connect(address))), "503");
    // The piece it waits on is cut at the timeout, and its place comes back.
    let served = loop {
        if served(address) {
            break began.elapsed();
        }
        assert!(began.elapsed() < limit * 4, "the place never came back");
        sleep(Duration::from_millis(50));
    };
    assert!(served >= limit - Duration::from_millis(250), "the place came back after {served:?}");
    // The client has what was written before the cut, never the end.
    let mut got = Vec::new();
    let _ = stopped.read_to_end(&mut got);
    assert!(got.starts_with(b"HTTP/1.1 200 OK\r\n") && !got.ends_with(b"\r\n0\r\n\r\n"), "{} bytes", got.len());
    assert!(pulled.load(Ordering::SeqCst) < PIECES / 2);
}
