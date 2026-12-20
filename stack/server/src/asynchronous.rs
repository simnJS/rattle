//! `serve_async`: the server on the one thread of `runtime::block_on`, with
//! a task for each connection instead of a thread. See issue #270 (part of
//! #69).
//!
//! Owns: reading requests off a non-blocking socket and writing their
//! answers, each within `TIMEOUT`, keeping the connection between them, the
//! count of open connections, and polling a handler's future (`Respond`,
//! `AsyncHandler`). What a request means is `serve`'s own code, in `lib.rs`,
//! over the `http` crate: the head (`parse`), its route and the answers it
//! gets at once (`route`: 413, 404, 405), `100 Continue` (`continues`), a
//! chunked body (`chunked_body`, `chunk_refusal`), and what a handler's
//! response or panic makes of the answer and the connection (`answered`).
//! Never absorbs, yet: streamed bodies, a `101` and a clean stop. A handler
//! that answers with a stream or a `101` gets a 501 sent in its place, which
//! closes the connection, since both are served with blocking calls that
//! would hold every connection of the thread.
//!
//! The properties, tested over loopback in `tests/asynchronous.rs`: a
//! connection that stalls in its head, in its body or before its first byte
//! holds up no other, nor does a handler whose future waits on a timer or a
//! socket, and every handler runs on the one thread; a request gets the same
//! refusals as with `serve`, and never reaches a handler then; a connection
//! carries up to `MAX_REQUESTS` requests, answers pipelined ones in order,
//! and closes, with `Connection: close` in its last answer, where `serve`
//! closes (`Connection: close`, HTTP/1.0, a refused request, a 404 or 405
//! whose body was not read, a panic, the last allowed request) and after a
//! 501 in place of a stream or a `101`; `HEAD` gets the head only; past
//! `MAX_CONNECTIONS` a new connection gets 503 at once, a kept connection
//! holds its place between requests, and a closed one gives it back; a
//! client that sends nothing for `TIMEOUT`, before its first request or
//! between two, is closed without an answer; one that takes over `TIMEOUT`
//! to send a request (from its first byte) or to take an answer is cut off,
//! however slowly it keeps going, on any request of the connection; a
//! handler that panics, in its call or in its future, gets a 500 and its
//! connection closes.

use crate::{answered, chunk_refusal, chunked_body, closing, continues, refusal, route, Answer, Call, Handler, CONTINUE, MAX_CONNECTIONS, MAX_REQUESTS, TIMEOUT};
use http::request::{parse, Framing, Parsed, Request};
use http::response::Response;
use http::router::Router;
use runtime::net::{TcpListener, TcpStream};
use runtime::{spawn, timeout, Elapsed};
use std::cell::Cell;
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::{pin, Pin};
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

/// A future on the heap that may borrow for `'a` and stays on its thread:
/// the `LocalBoxFuture` of the `futures` crate.
pub type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// A handler that waits: it is given the call and gives a future of its
/// response, which `serve_async` polls on the runtime's thread beside the
/// other connections. While it waits on a `runtime` timer or socket, they go
/// on. The future may borrow the call. Make one with `async_handler`.
pub type AsyncHandler = Box<dyn for<'a> Fn(Call<'a>) -> LocalBoxFuture<'a, Response>>;

/// The `AsyncHandler` that runs `f`, which gives its future as
/// `Box::pin(async move { .. })`. Passing the closure here, rather than
/// boxing it by hand, lets Rust see that its future borrows the call.
pub fn async_handler<F>(f: F) -> AsyncHandler
where
    F: for<'a> Fn(Call<'a>) -> LocalBoxFuture<'a, Response> + 'static,
{
    Box::new(f)
}

/// What `serve_async` runs for a route: a `Handler`, which answers at once,
/// or an `AsyncHandler`, whose future may wait.
pub trait Respond {
    /// The response to `call`, as a future that `serve_async` polls on the
    /// runtime's thread. A panic, in this call or in a poll, is a 500.
    fn respond<'a>(&'a self, call: Call<'a>) -> LocalBoxFuture<'a, Response>;
}

impl Respond for Handler {
    /// Runs the handler to its end now, holding the thread while it runs.
    fn respond<'a>(&'a self, call: Call<'a>) -> LocalBoxFuture<'a, Response> {
        let response = self(&call);
        Box::pin(std::future::ready(response))
    }
}

impl Respond for AsyncHandler {
    fn respond<'a>(&'a self, call: Call<'a>) -> LocalBoxFuture<'a, Response> {
        self(call)
    }
}

/// Serves `router` on `listener` until accepting fails, and gives that
/// error. Run it in `runtime::block_on`: each connection is a task on that
/// thread, and the handlers run there too. A `Handler` holds every
/// connection until it returns; an `AsyncHandler` holds none while it waits.
pub async fn serve_async<H: Respond + 'static>(listener: TcpListener, router: Router<H>) -> io::Result<()> {
    serve_with(listener, router, TIMEOUT).await
}

/// `serve_async` with `limit` for `TIMEOUT`, for tests.
pub(crate) async fn serve_with<H: Respond + 'static>(listener: TcpListener, router: Router<H>, limit: Duration) -> io::Result<()> {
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

/// Answers the requests that a connection carries, one after the other,
/// until one of them closes it or the client stops. The connection is
/// closed when this returns.
async fn connection<H: Respond>(stream: &TcpStream, router: &Router<H>, peer: SocketAddr, limit: Duration) -> io::Result<()> {
    // Bytes read past the end of the last request: the start of the next.
    let mut buffer = Vec::new();
    for served in 1..=MAX_REQUESTS {
        let Some(answer) = answer(stream, router, &mut buffer, peer, limit).await? else { return Ok(()) };
        let (bytes, keep) = reply(answer, served < MAX_REQUESTS);
        within(limit, stream.write_all(&bytes)).await?;
        if !keep {
            return Ok(());
        }
    }
    Ok(())
}

/// What `future` gives, or `TimedOut` once `limit` has passed; then the
/// read or write it waits on is dropped.
async fn within<T>(limit: Duration, future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(limit, future).await.unwrap_or_else(|Elapsed| Err(ErrorKind::TimedOut.into()))
}

/// Reads the next request, leaving what follows it in `buffer`, and gives
/// its answer. None when the client left, or sent nothing within `limit`,
/// before a request began.
async fn answer<H: Respond>(stream: &TcpStream, router: &Router<H>, buffer: &mut Vec<u8>, peer: SocketAddr, limit: Duration) -> io::Result<Option<Answer>> {
    if buffer.is_empty() {
        // Before the first request, or between two: `limit` for a first byte.
        let mut chunk = [0u8; 4096];
        let n = match timeout(limit, stream.read(&mut chunk)).await {
            Ok(read) => read?,
            Err(Elapsed) => return Ok(None),
        };
        if n == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
    // From its first byte, or from now when it came behind the last one,
    // the whole request has `limit` to come in.
    let read = within(limit, request(stream, router, buffer)).await?;
    Ok(Some(match read {
        Ok(Read { found, request, params, body }) => respond(found, &request, params, &body, peer).await,
        Err(answer) => answer,
    }))
}

/// A request read in full, and the handler of its route.
struct Read<'r, H> {
    found: &'r H,
    request: Request,
    params: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Reads the rest of a request that begins in `buffer`: its head, then the
/// body its framing says, or gives the answer it gets instead. What follows
/// it stays in `buffer`.
async fn request<'r, H>(stream: &TcpStream, router: &'r Router<H>, buffer: &mut Vec<u8>) -> io::Result<Result<Read<'r, H>, Answer>> {
    let refused = |response| Ok(Err(Answer { response, head: false, keep: false }));
    let (request, used) = loop {
        match parse(buffer) {
            Ok(Parsed::Done(request, used)) => break (request, used),
            Ok(Parsed::Incomplete) => {}
            Err(why) => return refused(refusal(why)),
        }
        if !more(stream, buffer).await? {
            return refused(Response::text(400, "the request ended early"));
        }
    };
    buffer.drain(..used);
    let (found, params) = match route(router, &request) {
        Ok(found) => found,
        Err(answer) => return Ok(Err(answer)),
    };
    if continues(&request, buffer) {
        stream.write_all(CONTINUE).await?;
    }
    let body = match request.framing().expect("parse checked it") {
        Framing::Length(length) => {
            while buffer.len() < length {
                if !more(stream, buffer).await? {
                    return refused(Response::text(400, "the body ended early"));
                }
            }
            // What follows the body is the start of the next request.
            let next = buffer.split_off(length);
            std::mem::replace(buffer, next)
        }
        Framing::Chunked => {
            let mut decoder = chunked_body();
            loop {
                match decoder.feed(buffer) {
                    Ok(used) => drop(buffer.drain(..used)),
                    Err(error) => return refused(chunk_refusal(error)),
                }
                if decoder.is_done() {
                    break decoder.into_body();
                }
                if !more(stream, buffer).await? {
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

/// Calls the handler and waits for its response, on this thread. The
/// handler may give a future that waits; the other connections go on
/// meanwhile. A panic, in the call or in any poll of the future, is a 500.
async fn respond<H: Respond>(found: &H, request: &Request, params: Vec<(String, String)>, body: &[u8], peer: SocketAddr) -> Answer {
    let call = Call { request, params, body, peer: Some(peer) };
    let response = caught(async move { found.respond(call).await }).await;
    answered(request, response)
}

/// What `future` gives, or None when a poll of it panics; then it is
/// dropped, never polled again.
async fn caught<T>(future: impl Future<Output = T>) -> Option<T> {
    let mut future = pin!(future);
    std::future::poll_fn(move |cx| match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
        Ok(Poll::Ready(output)) => Poll::Ready(Some(output)),
        Ok(Poll::Pending) => Poll::Pending,
        Err(_) => Poll::Ready(None),
    })
    .await
}

/// The bytes of an answer, and whether the connection is kept after it:
/// when the request allows it (`Answer::keep`) and `room` says another may
/// follow. A 501 goes in place of what this server cannot send yet, and
/// closes the connection: a `101` hands over a blocking socket, and a
/// streamed body is pulled with blocking calls. The last answer of a
/// connection says `Connection: close`.
fn reply(answer: Answer, room: bool) -> (Vec<u8>, bool) {
    let cannot = match &answer.response {
        response if response.is_switching() => Some("this server cannot switch protocols yet"),
        response if response.is_streamed() => Some("this server cannot stream a body yet"),
        _ => None,
    };
    let (response, keep) = match cannot {
        Some(why) => (Response::text(501, why), false),
        None => (answer.response, answer.keep && room),
    };
    let response = if keep { response } else { closing(response) };
    (if answer.head { response.to_head_bytes() } else { response.to_bytes() }, keep)
}
