//! `serve_async`: the server on the one thread of `runtime::block_on`, with
//! a task for each connection instead of a thread. See issue #270 (part of
//! #69).
//!
//! Owns: reading requests off a non-blocking socket and writing their
//! answers, a streamed one piece by piece, each within `TIMEOUT`, keeping
//! the connection between them, handing it over after a `101`
//! (`switching_async`, `Upgraded`), the counts of open and switched
//! connections, and polling a handler's future (`Respond`, `AsyncHandler`).
//! What a request means is `serve`'s own code, in `lib.rs`, over the `http`
//! crate: the head (`parse`), its route and the answers it gets at once
//! (`route`: 413, 404, 405), `100 Continue` (`continues`), a chunked body
//! (`chunked_body`, `chunk_refusal`), what a handler's response or panic
//! makes of the answer and the connection (`answered`, `ends_at_close`),
//! and what a streamed body writes, step by step (`Streamed`). Never
//! absorbs, yet: a clean stop.
//!
//! The properties, tested over loopback in `tests/asynchronous.rs`: a
//! connection that stalls in its head, in its body or before its first byte
//! holds up no other, nor does a handler whose future waits on a timer or a
//! socket, nor a streamed answer to a client that reads slowly or not at
//! all, nor a source of pieces that is slow, for more than one piece; every
//! handler runs on the one thread; a request gets the same refusals as with
//! `serve`, and never reaches a handler then; a connection carries up to
//! `MAX_REQUESTS` requests, answers pipelined ones in order, and closes,
//! with `Connection: close` in its last answer, where `serve` closes
//! (`Connection: close`, HTTP/1.0, a refused request, a 404 or 405 whose
//! body was not read, a panic, a body that ends with the connection, a
//! streamed body cut short, the last allowed request); `HEAD` gets the head
//! only; a streamed body is chunked, or as long as promised, as with
//! `serve`, and the next piece is pulled only once the last is written; past
//! `MAX_CONNECTIONS` a new connection gets 503 at once, a kept connection
//! holds its place between requests, and a closed one gives it back; a
//! client that sends nothing for `TIMEOUT`, before its first request or
//! between two, is closed without an answer; one that takes over `TIMEOUT`
//! to send a request (from its first byte) or to take an answer, or one
//! piece of a streamed one, is cut off, however slowly it keeps going, on
//! any request of the connection, and gives its place back; a handler that
//! panics, in its call or in its future, gets a 500 and its connection
//! closes. A `101` from `switching_async` hands the socket over, with the
//! bytes read past the request, to a future that runs as the connection's
//! task, only when `serve` would switch (not for `HEAD`, nor on a
//! connection that closes), and within `MAX_UPGRADED`; the connection then
//! gives its place among the `MAX_CONNECTIONS` back; a write on it must be
//! taken within `TIMEOUT`, a read waits as long as the new protocol likes; a
//! panic in that future ends its connection only. A `101` of `switching`,
//! whose takeover blocks, gets a 501 in its place, which closes the
//! connection.

use crate::{answered, chunk_refusal, chunked_body, closing, continues, ends_at_close, refusal, route, Answer, Call, Handler, Streamed, CONTINUE, MAX_CONNECTIONS, MAX_REQUESTS, MAX_UPGRADED, TIMEOUT};
use http::request::{parse, Framing, Parsed, Request};
use http::response::Response;
use http::router::Router;
use runtime::net::{TcpListener, TcpStream};
use runtime::{spawn, timeout, yield_now, Elapsed};
use std::cell::{Cell, RefCell};
use std::io::{self, ErrorKind};
use std::net::{Shutdown, SocketAddr};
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

/// What serves a connection that `serve_async` handed over: given the
/// socket and the bytes read past the request, the future it runs.
type AsyncTakeover = Box<dyn FnOnce(Upgraded, Vec<u8>) -> LocalBoxFuture<'static, ()>>;

/// A takeover that `switching_async` gave, under the key of its response:
/// a `101` that shares its takeover and has nothing else.
type Given = (Response, AsyncTakeover);

thread_local! {
    /// The takeovers given by the handler that `serve_async` is polling now;
    /// None when no handler of it is being polled.
    static GIVEN: RefCell<Option<Vec<Given>>> = const { RefCell::new(None) };
}

/// `response`, a `101`, with `then` to serve its connection once the head
/// is written: `serve_async` runs the future of `then(socket, early)` as the
/// connection's task, where `early` are the bytes the client sent after its
/// request. The connection is closed when that future ends and the socket
/// is dropped; a panic in it ends this connection only.
///
/// Call it in a handler that `serve_async` runs, in the call or in its
/// future. Anywhere else (under `serve`, in another task) nobody can take
/// `then`, and this gives a 501 instead. Like `Response::switching`, a
/// status other than 101 keeps no takeover. The `101` goes out only when
/// the connection can switch; see `serve_async`.
pub fn switching_async<F, T>(response: Response, then: F) -> Response
where
    F: FnOnce(Upgraded, Vec<u8>) -> T + 'static,
    T: Future<Output = ()> + 'static,
{
    if response.status != 101 {
        return response;
    }
    // This takeover marks the response as switching and gives it the key
    // that `then` waits under; `serve_async` never runs it.
    let response = response.switching(|_, _| {});
    let key = Response::new(101).with_takeover_of(&response);
    let then: AsyncTakeover = Box::new(move |socket, early| Box::pin(then(socket, early)));
    let kept = GIVEN.with_borrow_mut(|given| given.as_mut().map(|given| given.push((key, then))).is_some());
    if kept { response } else { Response::text(501, "switching_async outside a handler of serve_async") }
}

/// The socket that a `101` handed over in `serve_async`. A read waits as
/// long as it takes: the new protocol keeps its own clock (wrap a read in
/// `runtime::timeout`). Each `write_all` must be taken whole within
/// `TIMEOUT`, so a client that stops reading cannot hold it; `serve` leaves
/// a write timeout on its socket for the same reason, though one that counts
/// each wait. Write what is large in parts. It holds one of the
/// `MAX_UPGRADED` places until it is dropped, which closes the connection.
pub struct Upgraded {
    stream: TcpStream,
    limit: Duration,
    _place: Place,
}

impl Upgraded {
    /// Reads what has come, waiting until something has; `Ok(0)` at the end
    /// of the stream.
    pub async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buffer).await
    }

    /// Writes all of `bytes`, or fails with `TimedOut` when the client has
    /// not taken them within `TIMEOUT`.
    pub async fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        within(self.limit, self.stream.write_all(bytes)).await
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.stream.peer_addr()
    }

    /// Shuts down reading, writing or both; does not block.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        self.stream.shutdown(how)
    }
}

/// What `serve_async` allows. Tests make each smaller.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// How long a request may take to come and an answer (or one piece of
    /// a streamed one) to be taken: `TIMEOUT`.
    pub(crate) timeout: Duration,
    /// How many connections may be open, not counting switched ones:
    /// `MAX_CONNECTIONS`.
    pub(crate) connections: usize,
    /// How many switched connections may be open: `MAX_UPGRADED`.
    pub(crate) upgraded: usize,
}

/// The limits of `serve_async`.
pub(crate) const LIMITS: Limits = Limits { timeout: TIMEOUT, connections: MAX_CONNECTIONS, upgraded: MAX_UPGRADED };

/// Serves `router` on `listener` until accepting fails, and gives that
/// error. Run it in `runtime::block_on`: each connection is a task on that
/// thread, and the handlers run there too. A `Handler` holds every
/// connection until it returns; an `AsyncHandler` holds none while it waits.
pub async fn serve_async<H: Respond + 'static>(listener: TcpListener, router: Router<H>) -> io::Result<()> {
    serve_with(listener, router, LIMITS).await
}

/// `serve_async` within `limits`, for tests.
pub(crate) async fn serve_with<H: Respond + 'static>(listener: TcpListener, router: Router<H>, limits: Limits) -> io::Result<()> {
    let router = Rc::new(router);
    let open = Rc::new(Cell::new(0));
    let upgraded = Rc::new(Cell::new(0));
    loop {
        let (stream, peer) = listener.accept().await?;
        if open.get() >= limits.connections {
            // One try, and no wait: an answer this short fits in the empty
            // buffer of a new connection.
            let busy = closing(Response::text(503, "busy")).to_bytes();
            let _ = timeout(Duration::ZERO, stream.write_all(&busy)).await;
            continue;
        }
        let place = Place::take(&open);
        let router = Rc::clone(&router);
        let upgraded = Rc::clone(&upgraded);
        spawn(async move {
            // A client that hangs up early, or is too slow, is its own problem.
            let handed = connection(&stream, &router, peer, limits, &upgraded).await;
            if let Ok(Some((then, early, switched))) = handed {
                // From here it counts among the switched connections, not
                // among those `MAX_CONNECTIONS` keeps room for.
                drop(place);
                let socket = Upgraded { stream, limit: limits.timeout, _place: switched };
                // A panic in it fails this task only, as any task's does.
                then(socket, early).await;
            }
        });
    }
}

/// One of the places of a count, given back when it is dropped, however
/// its task ends.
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

/// A connection that a `101` hands over: what serves it, the bytes read
/// past the request, and its place among the switched connections.
type Switch = (AsyncTakeover, Vec<u8>, Place);

/// Answers the requests that a connection carries, one after the other,
/// until one of them closes it, switches it, or the client stops. The
/// connection is closed when this returns, unless it gives a `Switch`.
async fn connection<H: Respond>(stream: &TcpStream, router: &Router<H>, peer: SocketAddr, limits: Limits, upgraded: &Rc<Cell<usize>>) -> io::Result<Option<Switch>> {
    // Bytes read past the end of the last request: the start of the next.
    let mut buffer = Vec::new();
    for served in 1..=MAX_REQUESTS {
        let Some((answer, then)) = answer(stream, router, &mut buffer, peer, limits.timeout).await? else { return Ok(None) };
        // Kept as `serve` keeps it (`run`): when the request allows it, another
        // may follow, and the body does not end with the connection.
        let keep = answer.keep && served < MAX_REQUESTS && !ends_at_close(&answer.response, answer.head);
        if answer.response.is_switching() {
            return switch(stream, answer, then, keep, std::mem::take(&mut buffer), limits, upgraded).await;
        }
        // The last answer of a connection says `Connection: close`.
        let response = if keep { answer.response } else { closing(answer.response) };
        let whole = if response.is_streamed() {
            send_streamed(stream, &response, answer.head, limits.timeout).await?
        } else {
            let bytes = if answer.head { response.to_head_bytes() } else { response.to_bytes() };
            within(limits.timeout, stream.write_all(&bytes)).await?;
            true
        };
        // A body cut short leaves the client nothing that says where the
        // next answer starts.
        if !whole || !keep {
            return Ok(None);
        }
    }
    Ok(None)
}

/// Answers a `101`: writes its head and gives the connection's `Switch`
/// when it can be switched, as `serve` does (`run`): only for a request
/// that ended cleanly and keeps the connection, not `HEAD`, and within
/// `limits.upgraded`. Otherwise its refusal, which closes the connection
/// and writes no `101`: 503 when it cannot switch now, and 501 for a
/// takeover of `switching`, which would block the thread.
async fn switch(stream: &TcpStream, answer: Answer, then: Option<AsyncTakeover>, keep: bool, early: Vec<u8>, limits: Limits, upgraded: &Rc<Cell<usize>>) -> io::Result<Option<Switch>> {
    let refusal = match then {
        None => Response::text(501, "this server hands its socket over only to switching_async"),
        Some(_) if !keep || answer.head => Response::text(503, "cannot switch protocols now"),
        Some(_) if upgraded.get() >= limits.upgraded => Response::text(503, "too many switched connections"),
        Some(then) => {
            let place = Place::take(upgraded);
            within(limits.timeout, stream.write_all(&answer.response.to_head_bytes())).await?;
            return Ok(Some((then, early, place)));
        }
    };
    within(limits.timeout, stream.write_all(&closing(refusal).to_bytes())).await?;
    Ok(None)
}

/// Writes a streamed response, step by step as `Streamed` gives them, each
/// within `limit`. False when it was cut short or refused. Between two
/// steps the other connections go on, so neither a client that takes the
/// pieces as fast as they come nor a slow source holds them for more than
/// one piece.
async fn send_streamed(stream: &TcpStream, response: &Response, head: bool, limit: Duration) -> io::Result<bool> {
    let mut streamed = Streamed::new(response, head);
    loop {
        let (out, end) = streamed.step().split();
        if !out.is_empty() {
            within(limit, stream.write_all(&out)).await?;
        }
        if let Some(whole) = end {
            return Ok(whole);
        }
        yield_now().await;
    }
}

/// What `future` gives, or `TimedOut` once `limit` has passed; then the
/// read or write it waits on is dropped.
async fn within<T>(limit: Duration, future: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(limit, future).await.unwrap_or_else(|Elapsed| Err(ErrorKind::TimedOut.into()))
}

/// Reads the next request, leaving what follows it in `buffer`, and gives
/// its answer, with the takeover of a `101` from `switching_async`. None
/// when the client left, or sent nothing within `limit`, before a request
/// began.
async fn answer<H: Respond>(stream: &TcpStream, router: &Router<H>, buffer: &mut Vec<u8>, peer: SocketAddr, limit: Duration) -> io::Result<Option<(Answer, Option<AsyncTakeover>)>> {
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
        Err(answer) => (answer, None),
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
/// With the answer, the takeover of a `101` that `switching_async` gave:
/// the one under its response's key, and no other.
async fn respond<H: Respond>(found: &H, request: &Request, params: Vec<(String, String)>, body: &[u8], peer: SocketAddr) -> (Answer, Option<AsyncTakeover>) {
    let call = Call { request, params, body, peer: Some(peer) };
    let (response, given) = called(async move { found.respond(call).await }).await;
    let answer = answered(request, response);
    let key = Response::new(101).with_takeover_of(&answer.response);
    let then = given.into_iter().find(|(given, _)| *given == key).map(|(_, then)| then);
    (answer, then)
}

/// Polls a handler's `future` to its end: what it gives, or None when a
/// poll of it panics (then it is dropped, never polled again); and the
/// takeovers it gave with `switching_async`, which are kept for it while it
/// is polled, and dropped with the call when they are not used.
async fn called<T>(future: impl Future<Output = T>) -> (Option<T>, Vec<Given>) {
    let mut future = pin!(future);
    let mut given = Vec::new();
    std::future::poll_fn(move |cx| {
        let outside = GIVEN.replace(Some(std::mem::take(&mut given)));
        let polled = catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx)));
        given = GIVEN.replace(outside).unwrap_or_default();
        match polled {
            Ok(Poll::Ready(output)) => Poll::Ready((Some(output), std::mem::take(&mut given))),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready((None, Vec::new())),
        }
    })
    .await
}
