//! `serve_async`: the server on the one thread of `runtime::block_on`, with
//! a task for each connection instead of a thread. See issue #270 (part of
//! #69).
//!
//! Owns: reading a request off a non-blocking socket and writing its answer,
//! each within `TIMEOUT`, and the count of open connections. What a request
//! means is `serve`'s own code, in `lib.rs`, over the `http` crate: the head
//! (`parse`), its route and the answers it gets at once (`route`: 413, 404,
//! 405), `100 Continue` (`continues`), a chunked body (`chunked_body`,
//! `chunk_refusal`) and the handler's call (`call`: a panic is a 500).
//! Never absorbs, in this first version: a second request on a connection,
//! streamed bodies, a `101` and a clean stop. Each connection carries one
//! request and its answer says `Connection: close`; a handler that answers
//! with a stream or a `101` gets a 501 sent in its place, since both are
//! served with blocking calls that would hold every connection of the
//! thread.
//!
//! The properties, tested over loopback in `tests/asynchronous.rs`: a
//! connection that stalls in its head, in its body or before its first byte
//! holds up no other, and every handler runs on the one thread; a request
//! gets the same refusals as with `serve`, and never reaches a handler then;
//! a connection sends one answer, with `Connection: close`, and is closed;
//! past `MAX_CONNECTIONS` a new connection gets 503 at once, and a closed one
//! gives its place back; a client that sends nothing for `TIMEOUT` is closed
//! without an answer, one that takes over `TIMEOUT` to send its request (from
//! its first byte) or to take its answer is cut off, however slowly it keeps
//! going.

use crate::{call, chunk_refusal, chunked_body, closing, continues, refusal, route, Answer, Handler, CONTINUE, MAX_CONNECTIONS, TIMEOUT};
use http::request::{parse, Framing, Parsed, Request};
use http::response::Response;
use http::router::Router;
use runtime::net::{TcpListener, TcpStream};
use runtime::{spawn, timeout, Elapsed};
use std::cell::Cell;
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

/// Serves `router` on `listener` until accepting fails, and gives that
/// error. Run it in `runtime::block_on`: each connection is a task on that
/// thread, and the handlers run there too, so a handler that blocks holds
/// every connection until it returns.
pub async fn serve_async(listener: TcpListener, router: Router<Handler>) -> io::Result<()> {
    serve_with(listener, router, TIMEOUT).await
}

/// `serve_async` with `limit` for `TIMEOUT`, for tests.
pub(crate) async fn serve_with(listener: TcpListener, router: Router<Handler>, limit: Duration) -> io::Result<()> {
    let router = Rc::new(router);
    let open = Rc::new(Cell::new(0));
    loop {
        let (stream, peer) = listener.accept().await?;
        if open.get() >= MAX_CONNECTIONS {
            // One try, and no wait: an answer this short fits in the empty
            // buffer of a new connection.
            let busy = closing(Response::text(503, "busy")).to_bytes();
            let _ = timeout(Duration::ZERO, stream.write_all(&busy)).await;
            continue;
        }
        let place = Place::take(&open);
        let router = Rc::clone(&router);
        spawn(async move {
            let _place = place;
            // A client that hangs up early, or is too slow, is its own problem.
            let _ = connection(&stream, &router, peer, limit).await;
        });
    }
}

/// One of the `MAX_CONNECTIONS` places, given back when its task ends,
/// however it ends.
struct Place(Rc<Cell<usize>>);

impl Place {
    fn take(open: &Rc<Cell<usize>>) -> Place {
        open.set(open.get() + 1);
        Place(Rc::clone(open))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// Answers the one request that a connection carries. The connection is
/// closed when this returns.
async fn connection(stream: &TcpStream, router: &Router<Handler>, peer: SocketAddr, limit: Duration) -> io::Result<()> {
    let Some(answer) = answer(stream, router, peer, limit).await? else { return Ok(()) };
    within(limit, stream.write_all(&reply(answer))).await
}

/// What `future` gives, or `TimedOut` once `limit` has passed; then the
/// read or write it waits on is dropped.
async fn within<T>(limit: Duration, future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(limit, future).await.unwrap_or_else(|Elapsed| Err(ErrorKind::TimedOut.into()))
}

/// Reads one request and calls its handler. None when the client sent
/// nothing within `limit`, or left before its first byte.
async fn answer(stream: &TcpStream, router: &Router<Handler>, peer: SocketAddr, limit: Duration) -> io::Result<Option<Answer>> {
    let mut chunk = [0u8; 4096];
    let n = match timeout(limit, stream.read(&mut chunk)).await {
        Ok(read) => read?,
        Err(Elapsed) => return Ok(None),
    };
    if n == 0 {
        return Ok(None);
    }
    // From its first byte, the whole request has `limit` to come in.
    let read = within(limit, request(stream, router, chunk[..n].to_vec())).await?;
    Ok(Some(match read {
        Ok(Read { found, request, params, body }) => call(found, &request, params, &body, Some(peer)),
        Err(answer) => answer,
    }))
}

/// A request read in full, and the handler of its route.
struct Read<'r> {
    found: &'r Handler,
    request: Request,
    params: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Reads the rest of a request that begins with `buffer`: its head, then
/// the body its framing says, or gives the answer it gets instead.
async fn request<'r>(stream: &TcpStream, router: &'r Router<Handler>, mut buffer: Vec<u8>) -> io::Result<Result<Read<'r>, Answer>> {
    let refused = |response| Ok(Err(Answer { response, head: false, keep: false }));
    let (request, used) = loop {
        match parse(&buffer) {
            Ok(Parsed::Done(request, used)) => break (request, used),
            Ok(Parsed::Incomplete) => {}
            Err(why) => return refused(refusal(why)),
        }
        if !more(stream, &mut buffer).await? {
            return refused(Response::text(400, "the request ended early"));
        }
    };
    let mut buffer = buffer.split_off(used);
    let (found, params) = match route(router, &request) {
        Ok(found) => found,
        Err(answer) => return Ok(Err(answer)),
    };
    if continues(&request, &buffer) {
        stream.write_all(CONTINUE).await?;
    }
    let body = match request.framing().expect("parse checked it") {
        Framing::Length(length) => {
            while buffer.len() < length {
                if !more(stream, &mut buffer).await? {
                    return refused(Response::text(400, "the body ended early"));
                }
            }
            // What follows is a second request, which this server does not read.
            buffer.truncate(length);
            buffer
        }
        Framing::Chunked => {
            let mut decoder = chunked_body();
            loop {
                match decoder.feed(&buffer) {
                    Ok(used) => drop(buffer.drain(..used)),
                    Err(error) => return refused(chunk_refusal(error)),
                }
                if decoder.is_done() {
                    break decoder.into_body();
                }
                if !more(stream, &mut buffer).await? {
                    return refused(Response::text(400, "the body ended early"));
                }
            }
        }
    };
    Ok(Ok(Read { found, request, params, body }))
}

/// Adds what has come in to `buffer`, waiting until something has. False at
/// the end of the stream.
async fn more(stream: &TcpStream, buffer: &mut Vec<u8>) -> io::Result<bool> {
    let mut chunk = [0u8; 4096];
    let n = stream.read(&mut chunk).await?;
    buffer.extend_from_slice(&chunk[..n]);
    Ok(n > 0)
}

/// The bytes of a connection's one answer: with `Connection: close`, and a
/// 501 in place of what this server cannot send yet. A `101` hands over a
/// blocking socket, and a streamed body is pulled with blocking calls.
fn reply(answer: Answer) -> Vec<u8> {
    let response = match answer.response {
        response if response.is_switching() => Response::text(501, "this server cannot switch protocols yet"),
        response if response.is_streamed() => Response::text(501, "this server cannot stream a body yet"),
        response => response,
    };
    let response = closing(response);
    if answer.head { response.to_head_bytes() } else { response.to_bytes() }
}
