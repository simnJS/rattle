//! A `101` over `serve_async`: `switching_async` hands the socket over,
//! with the bytes read past the request, to a future that runs beside the
//! other connections; only when the connection can switch, within its own
//! limit; and a write on it is cut at the timeout.
//!
//! The WebSocket here is written by hand, from RFC 6455, since this crate
//! does not use `ws`: the handshake of section 1.3 (its key, and the accept
//! that the key gives), and frames of section 5. Only what the test needs:
//! short frames (under 126 bytes), masked from the client, plain from the
//! server.

use super::{ask, connect, ok, rest, start_within, HI, WAIT};
use crate::asynchronous::{Limits, LIMITS};
use crate::tests::{answers, status};
use crate::{switching_async, Call, Handler, Upgraded};
use http::response::Response;
use http::router::Router;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The key of the handshake in RFC 6455 section 1.3, and the accept it gives.
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

/// The client's handshake: the request of section 1.3.
const HANDSHAKE: &str = "GET /ws HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";

/// The `101` the server answers it with.
const SWITCHED: &str = "HTTP/1.1 101 \r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";

/// The opcodes of a text frame and a close frame (section 5.2).
const TEXT: u8 = 0x1;
const CLOSE: u8 = 0x8;

/// A whole frame from the client: FIN and `opcode`, then the mask bit and
/// the length, the masking key, and the payload masked with it (5.3).
fn masked(opcode: u8, payload: &[u8], key: [u8; 4]) -> Vec<u8> {
    assert!(payload.len() < 126);
    let mut frame = vec![0x80 | opcode, 0x80 | payload.len() as u8];
    frame.extend_from_slice(&key);
    frame.extend(payload.iter().enumerate().map(|(i, byte)| byte ^ key[i % 4]));
    frame
}

/// A whole frame from the server: FIN and `opcode`, the length, the payload.
fn plain(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0x80 | opcode, payload.len() as u8];
    frame.extend_from_slice(payload);
    frame
}

/// The server's end: reads each masked frame from the client and sends its
/// payload back in a plain frame of the same opcode, until the client's
/// close, which it echoes (section 5.5.1) before it returns. A frame it
/// does not expect, or the end of the stream, ends it too. Returning drops
/// the socket, which closes the connection.
async fn echo(socket: Upgraded, mut early: Vec<u8>) {
    loop {
        // A short masked frame: two bytes, the key, the payload.
        while early.len() < 2 || early.len() < 6 + usize::from(early[1] & 0x7f) {
            let mut chunk = [0u8; 256];
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => early.extend_from_slice(&chunk[..n]),
            }
        }
        let (fin_and_opcode, length) = (early[0], usize::from(early[1] & 0x7f));
        if early[1] & 0x80 == 0 || length > 125 {
            return;
        }
        let key = [early[2], early[3], early[4], early[5]];
        let payload: Vec<u8> = early[6..6 + length].iter().enumerate().map(|(i, byte)| byte ^ key[i % 4]).collect();
        early.drain(..6 + length);
        let opcode = fin_and_opcode & 0x0f;
        if socket.write_all(&plain(opcode, &payload)).await.is_err() || opcode == CLOSE {
            return;
        }
    }
}

/// `/ws`, the WebSocket echo; `/flood`, which switches and writes 64 MiB,
/// sending how that went to `flooded`; `/boom`, which switches and panics;
/// `/blocking`, a `101` of `switching`; `/second` and `/inside`, which give
/// takeovers that are not theirs to run; `/hi`.
fn router(flooded: Sender<(ErrorKind, Instant)>) -> Router<Handler> {
    let flooded = Mutex::new(flooded);
    Router::new()
        .route("GET", "/ws", Box::new(|call: &Call| {
            if call.request.header("Sec-WebSocket-Key") != Some(KEY) {
                return Response::text(400, "not the key of RFC 6455 section 1.3");
            }
            let response = Response::new(101)
                .header("Upgrade", "websocket")
                .and_then(|response| response.header("Connection", "Upgrade"))
                .and_then(|response| response.header("Sec-WebSocket-Accept", ACCEPT))
                .unwrap();
            switching_async(response, echo)
        }) as Handler)
        .route("GET", "/flood", Box::new(move |_: &Call| {
            let flooded = flooded.lock().unwrap().clone();
            switching_async(Response::new(101), move |socket: Upgraded, _| async move {
                let began = Instant::now();
                let wrote = socket.write_all(&vec![b'x'; 64 << 20]).await;
                let _ = flooded.send((wrote.err().map_or(ErrorKind::Other, |e| e.kind()), began));
            })
        }) as Handler)
        .route("GET", "/boom", Box::new(|_: &Call| {
            switching_async(Response::new(101), |socket: Upgraded, _| async move {
                // It holds the socket when it panics.
                let _held = socket;
                if true {
                    panic!("takeover bug");
                }
            })
        }) as Handler)
        .route("GET", "/blocking", Box::new(|_: &Call| Response::new(101).switching(|_, _| {})) as Handler)
        // Two takeovers given, and the second answered: only it may run.
        .route("GET", "/second", Box::new(|_: &Call| {
            let _dropped = switching_async(Response::new(101), |socket: Upgraded, _| async move {
                let _ = socket.write_all(b"first").await;
            });
            switching_async(Response::new(101), |socket: Upgraded, _| async move {
                let _ = socket.write_all(b"second").await;
            })
        }) as Handler)
        // A takeover, on the server's thread but in no handler, gives one:
        // it writes the status it got.
        .route("GET", "/inside", Box::new(|_: &Call| {
            switching_async(Response::new(101), |socket: Upgraded, _| async move {
                let status = switching_async(Response::new(101), |_: Upgraded, _| async {}).status;
                let _ = socket.write_all(status.to_string().as_bytes()).await;
            })
        }) as Handler)
        .route("GET", "/hi", Box::new(|_: &Call| Response::text(200, "hi")) as Handler)
}

/// Starts the server within `limits`, and gives its address and where
/// `/flood` sends its result.
fn start(limits: Limits) -> (SocketAddr, std::sync::mpsc::Receiver<(ErrorKind, Instant)>) {
    let (flooded, flood) = channel();
    let (address, _) = start_within(move || router(flooded), limits);
    (address, flood)
}

fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8];
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

/// Opens a WebSocket on `/ws`, with `first` sent behind the handshake, in
/// the same write; gives it once the `101` is read.
fn open(address: SocketAddr, first: &[u8]) -> TcpStream {
    let mut stream = connect(address);
    stream.write_all(&[HANDSHAKE.as_bytes(), first].concat()).unwrap();
    assert_eq!(read_head(&mut stream), SWITCHED);
    stream
}

/// Reads `n` bytes: a frame whose length is known.
fn frame(stream: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    stream.read_exact(&mut out).unwrap();
    out
}

#[test]
fn a_websocket_echoes_over_serve_async_beside_an_ordinary_request_and_closes() {
    let (address, _) = start(LIMITS);
    // The masked "Hello" of section 5.7, sent with the handshake: the server
    // reads it past the request, and hands it over with the socket.
    let hello = [0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58];
    let mut socket = open(address, &hello);
    // Its answer: the unmasked "Hello" of section 5.7.
    assert_eq!(frame(&mut socket, 7), [0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]);
    // While it waits for the next frame, an ordinary request is answered at once.
    let began = Instant::now();
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
    assert!(began.elapsed() < WAIT / 4, "it waited {:?}", began.elapsed());
    // A frame sent after the switch, in two writes.
    let again = masked(TEXT, "and again".as_bytes(), [1, 2, 3, 4]);
    socket.write_all(&again[..4]).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    socket.write_all(&again[4..]).unwrap();
    assert_eq!(frame(&mut socket, 11), plain(TEXT, b"and again"));
    // Our close, code 1000 (section 7.4.1): echoed, then the connection ends.
    socket.write_all(&masked(CLOSE, &1000u16.to_be_bytes(), [9, 8, 7, 6])).unwrap();
    assert_eq!(frame(&mut socket, 4), plain(CLOSE, &1000u16.to_be_bytes()));
    assert_eq!(rest(&mut socket), "", "the connection stays open after the close");
}

#[test]
fn a_switched_connection_has_a_place_of_its_own_until_it_closes() {
    // One place for requests and one for switched connections.
    let (address, _) = start(Limits { connections: 1, upgraded: 1, ..LIMITS });
    let socket = open(address, &[]);
    // It gave its place among the connections back: a request is answered.
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
    // But it holds the one switched place: another switch is refused, and
    // no `101` is written. The request behind it is not answered.
    let out = ask(address, format!("{HANDSHAKE}{HI}").as_bytes());
    assert_eq!((answers(&out), status(&out)), (1, "503"), "{out}");
    assert!(out.contains("Connection: close\r\n"), "{out}");
    // The client closes, with no close frame: the echo reads the end and
    // returns, and the place comes back.
    drop(socket);
    let began = Instant::now();
    let mut again = loop {
        let mut stream = connect(address);
        stream.write_all(HANDSHAKE.as_bytes()).unwrap();
        let head = read_head(&mut stream);
        if head == SWITCHED {
            break stream;
        }
        assert!(head.starts_with("HTTP/1.1 503 "), "{head}");
        assert!(began.elapsed() < WAIT, "the switched place never came back");
        std::thread::sleep(Duration::from_millis(20));
    };
    again.write_all(&masked(TEXT, b"hi", [0; 4])).unwrap();
    assert_eq!(frame(&mut again, 4), plain(TEXT, b"hi"));
}

#[test]
fn a_switch_that_cannot_be_served_is_refused_and_writes_no_101() {
    let (address, _) = start(LIMITS);
    let switch = HANDSHAKE.strip_suffix("\r\n").unwrap();
    // `HEAD`, a request that asks to close, HTTP/1.0: 503. A `101` of
    // `switching`, whose takeover blocks: 501. The request behind is not answered.
    let cases = [
        (HANDSHAKE.replacen("GET", "HEAD", 1), "503"),
        (format!("{switch}Connection: close\r\n\r\n"), "503"),
        (HANDSHAKE.replacen("HTTP/1.1", "HTTP/1.0", 1), "503"),
        ("GET /blocking HTTP/1.1\r\nHost: a\r\n\r\n".to_string(), "501"),
    ];
    for (request, want) in &cases {
        let out = ask(address, format!("{request}{HI}").as_bytes());
        assert_eq!((answers(&out), status(&out)), (1, *want), "{request}: {out}");
        assert!(out.contains("Connection: close\r\n") && !out.contains("Sec-WebSocket-Accept"), "{request}: {out}");
    }
    // Outside a handler of `serve_async`, nobody can take the socket: a 501.
    let outside = switching_async(Response::new(101), |_: Upgraded, _| async {});
    assert_eq!((outside.status, outside.is_switching()), (501, false));
    // A status other than 101 keeps no takeover, as with `switching`.
    let plain = switching_async(Response::new(200), |_: Upgraded, _| async {});
    assert_eq!((plain.status, plain.is_switching()), (200, false));
}

#[test]
fn only_the_takeover_of_the_answer_runs_and_none_is_given_outside_a_handler() {
    let (address, _) = start(LIMITS);
    for (path, want) in [("/second", "second"), ("/inside", "501")] {
        let mut stream = connect(address);
        stream.write_all(format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n").as_bytes()).unwrap();
        assert_eq!(read_head(&mut stream), "HTTP/1.1 101 \r\n\r\n", "{path}");
        assert_eq!(rest(&mut stream), want, "{path}");
    }
}

#[test]
fn a_write_on_a_switched_socket_is_cut_at_the_timeout() {
    let limit = Duration::from_secs(1);
    let (address, flood) = start(Limits { timeout: limit, ..LIMITS });
    // The client switches and reads nothing: the buffers fill.
    let mut stream = connect(address);
    stream.write_all(b"GET /flood HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    let (kind, began) = flood.recv_timeout(limit * 4).expect("the write was never cut");
    assert_eq!(kind, ErrorKind::TimedOut);
    assert!(began.elapsed() >= limit, "cut after {:?}", began.elapsed());
    assert!(read_head(&mut stream).starts_with("HTTP/1.1 101 "));
}

#[test]
fn a_panic_in_a_takeover_ends_its_connection_and_the_server_goes_on() {
    let (address, _) = start(LIMITS);
    let mut stream = connect(address);
    stream.write_all(b"GET /boom HTTP/1.1\r\nHost: a\r\n\r\n").unwrap();
    assert!(read_head(&mut stream).starts_with("HTTP/1.1 101 "));
    assert_eq!(rest(&mut stream), "", "closed after the panic");
    assert_eq!(ask(address, HI.as_bytes()), ok("hi"));
}
