//! `server`: the I/O half of the Rattle back end. See issue #69 (B1).
//!
//! Owns: the socket. It reads a request, routes it with `http::router`,
//! calls the handler and writes the response, and does so again while the
//! connection may be kept (RFC 9112 section 9.3). What HTTP decides is in
//! the pure `http` crate; what stays here is trusted I/O, kept small so it
//! is easy to read.
//!
//! The properties it keeps, tested in `tests.rs`: a refused head gets its
//! status (400, 431, 501, 505) and the handler never runs; a body larger
//! than `MAX_BODY` gets 413 before it is read (a chunked one, as soon as it
//! passes it), and a chunked body is decoded in full, with its trailers
//! dropped, before the handler runs; an unknown path gets 404 and
//! a known path with another method gets 405 with `Allow`; a handler that
//! panics gets 500 and the server keeps serving; past `MAX_CONNECTIONS`
//! open at once (not counting the switched ones, which have `MAX_UPGRADED` of
//! their own), a new connection gets 503 at once; an HTTP/1.1 connection
//! serves up to `MAX_REQUESTS` requests, one after the other, and answers
//! pipelined ones in order; it closes, and says `Connection: close`, after
//! `Connection: close` or HTTP/1.0, after a body that ends with the
//! connection (`Response::until_close`), after a refused request, a request
//! whose body was not read in full, a panic, the last allowed request or
//! `TIMEOUT` of silence, so no body is ever parsed as the next request;
//! a request (head and body) that is not read in full within `TIMEOUT` of its
//! first byte, and a response (or one piece of a streamed one) that is not
//! written in full within `TIMEOUT`, close the connection too, however
//! slowly the client keeps sending or reading: the timeout of a socket
//! counts each wait, not the whole operation, so the deadline is kept here;
//! `HEAD` is answered as `GET` without the body. An HTTP/1.1 request with
//! `Expect: 100-continue` gets `100 Continue` before its body is read, unless
//! it is answered at once with its final status (413, 404, 405) or some of
//! its body has come already, so a client that waits for the 100 never
//! waits out `TIMEOUT` (RFC 9110 section 10.1.1). A streamed response
//! (`Response::streaming`) is written piece by piece, chunked for HTTP/1.1
//! and until the connection closes for HTTP/1.0, with no body for `HEAD`,
//! 204 and 304; if a piece fails (an error or a panic) no end is written and
//! the connection closes, so the body is cut, never complete. A streamed
//! response of known length (`Response::streaming_sized`) is written as it
//! is, and exactly that long: pieces that end short of the length, or would
//! run past it, cut the body and close the connection, so the client sees
//! a short body (or none) against its `Content-Length`, never a wrong one.
//!
//! `Server` adds a clean stop (issue #279). `Stopper::stop(deadline)`, from
//! any thread, refuses new connections from then on (the listener is
//! closed), closes a connection that is waiting for a request within
//! `IDLE_TICK`, finishes a request in hand and answers it with
//! `Connection: close` (pipelined requests behind it are not started), and
//! cuts off what is still open at `deadline`, saying how many in its
//! `Report`. `serve` returns after that. How it wakes `accept`: a connection
//! to the listener's own address (loopback for 0.0.0.0 and ::). That fails
//! only when nothing can connect there, and `Report::woken` says so. A full
//! connection limit does not matter, the stop is checked before the limit.
//! One case is lost on purpose: a request still in transit at the very
//! moment of the stop may be dropped, as if it had come a moment later.
//!
//! `serve_async` (Unix, in `asynchronous.rs`, issue #270) serves on the one
//! thread of `runtime::block_on`, a task for each connection, through the
//! same reading of heads, routes, bodies and handlers as here, the same
//! rules for keeping a connection, and the same steps for a streamed body
//! (`Streamed`). Its routes may also have an `AsyncHandler`, whose future
//! waits beside the other connections. A `101` hands its socket over to a
//! future (`switching_async`); a takeover of `switching`, which blocks, gets
//! a 501 there.

use http::chunked::{self, Decoder};
use http::request::{parse, Framing, Parsed, Refused, Request};
use http::response::{Response, Takeover, LAST_CHUNK};
use http::router::{Found, Router};
use std::cell::Cell;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown as How, SocketAddr, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(unix)]
mod asynchronous;
#[cfg(unix)]
pub use asynchronous::{async_handler, serve_async, switching_async, AsyncHandler, LocalBoxFuture, Respond, Upgraded};

/// The largest body a request may carry.
pub const MAX_BODY: usize = 1024 * 1024;
/// How many connections may be open at once.
pub const MAX_CONNECTIONS: usize = 256;
/// How many connections that a `101` handed over may be open at once. They
/// do not count in `MAX_CONNECTIONS`, so that connections that stay open for
/// hours cannot use up the room for plain requests; past this a switch is
/// refused with a 503.
pub const MAX_UPGRADED: usize = 256;
/// How many requests one connection may carry before it is closed.
pub const MAX_REQUESTS: usize = 100;
/// How long a slow client may take to send one request or to read one
/// response (one piece of a streamed one), each as a whole, and how long a
/// kept connection may sit idle between requests.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// What a handler is given.
pub struct Call<'a> {
    pub request: &'a Request,
    /// The `:name` parts of the route, decoded.
    pub params: Vec<(String, String)>,
    pub body: &'a [u8],
    /// The client's address, when the stream is a socket (`serve`), and
    /// `None` for `handle` on a stream of another kind.
    pub peer: Option<SocketAddr>,
}

impl Call<'_> {
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

pub type Handler = Box<dyn Fn(&Call) -> Response + Send + Sync>;

/// How often a connection that waits for a new request looks at whether the
/// server is stopping. This is the longest an idle connection outlives a stop.
const IDLE_TICK: Duration = Duration::from_millis(50);
/// How long `Stopper::stop` tries to reach the listener, and how long it then
/// waits for the accept loop to end if it could not.
const WAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// What `Stopper::stop` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// Connections that were still open at the deadline and were cut off.
    pub cut_off: usize,
    /// The accept loop ended. False only when `stop` could not connect to the
    /// listener, so the loop waits for the next connection from anyone.
    pub woken: bool,
}

struct State {
    /// Connections open now. Those that are not switched are what
    /// `MAX_CONNECTIONS` limits.
    open: usize,
    /// Of `open`, the ones that a `101` handed over (or is about to): what
    /// `MAX_UPGRADED` limits.
    switched: usize,
    /// The accept loop still owns the listener.
    accepting: bool,
    next: u64,
    /// Each open connection, shared with its thread, to cut it off at a
    /// deadline. One socket, so no second file descriptor per connection.
    conns: Vec<(u64, Arc<TcpStream>)>,
    /// Set when `stop` is done, which is when `serve` may return.
    report: Option<Report>,
}

struct Shared {
    stopping: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
    /// Where `stop` connects to wake `accept`.
    wake: Vec<SocketAddr>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

/// A listener ready to serve. Take a `Stopper` from it before `serve`, and
/// give that to whatever decides when to stop (a signal thread, a test).
pub struct Server {
    listener: TcpListener,
    shared: Arc<Shared>,
}

/// Asks a running `Server` to stop. Clone it and use it from any thread.
#[derive(Clone)]
pub struct Stopper(Arc<Shared>);

impl Server {
    pub fn new(listener: TcpListener) -> io::Result<Server> {
        let local = listener.local_addr()?;
        // A listener on 0.0.0.0 or :: has no address to connect to; its own
        // machine is reached by loopback.
        let wake = match local.ip() {
            ip if !ip.is_unspecified() => vec![local],
            IpAddr::V4(_) => vec![SocketAddr::new(Ipv4Addr::LOCALHOST.into(), local.port())],
            IpAddr::V6(_) => vec![
                SocketAddr::new(Ipv6Addr::LOCALHOST.into(), local.port()),
                SocketAddr::new(Ipv4Addr::LOCALHOST.into(), local.port()),
            ],
        };
        let state = State { open: 0, switched: 0, accepting: true, next: 0, conns: Vec::new(), report: None };
        let shared = Shared { stopping: AtomicBool::new(false), state: Mutex::new(state), changed: Condvar::new(), wake };
        Ok(Server { listener, shared: Arc::new(shared) })
    }

    pub fn stopper(&self) -> Stopper {
        Stopper(Arc::clone(&self.shared))
    }

    /// Serves `router` until accepting fails (that error is returned at
    /// once), or until `Stopper::stop` has finished (then `Ok`). One thread
    /// per connection.
    pub fn serve(self, router: Router<Handler>) -> io::Result<()> {
        let Server { listener, shared } = self;
        let router = Arc::new(router);
        let result = accept_loop(&listener, &router, &shared);
        // Close the listener before telling anyone: from here on a new
        // connection is refused by the system, not left in its queue.
        drop(listener);
        shared.state().accepting = false;
        shared.changed.notify_all();
        result?;
        let mut state = shared.state();
        while state.report.is_none() {
            state = shared.changed.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        Ok(())
    }
}

fn accept_loop(listener: &TcpListener, router: &Arc<Router<Handler>>, shared: &Arc<Shared>) -> io::Result<()> {
    for stream in listener.incoming() {
        let mut stream = stream?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        // Counted under the lock that `stop` also takes, after it has set the
        // flag: a connection is either refused here or counted before `stop`
        // looks, never missed in between.
        let mut state = shared.state();
        if shared.stopping() {
            drop(state);
            // This is `stop`'s own wake-up, or a client that came too late.
            // (These two short answers fit in the empty buffer of a new
            // connection, so they cannot wait for a slow reader.)
            let _ = stream.write_all(&closing(Response::text(503, "shutting down")).to_bytes());
            return Ok(());
        }
        if state.open.saturating_sub(state.switched) >= MAX_CONNECTIONS {
            drop(state);
            let _ = stream.write_all(&closing(Response::text(503, "busy")).to_bytes());
            continue;
        }
        let stream = Arc::new(stream);
        let cut = Arc::clone(&stream);
        let id = state.next;
        state.next += 1;
        state.open += 1;
        state.conns.push((id, cut));
        drop(state);
        let (router, shared) = (Arc::clone(router), Arc::clone(shared));
        std::thread::spawn(move || {
            let set_timeout = |wait| {
                let _ = stream.set_read_timeout(Some(wait));
            };
            let set_write_timeout = |wait| {
                let _ = stream.set_write_timeout(Some(wait));
            };
            // Whether this connection took one of the places of `MAX_UPGRADED`.
            let reserved = Cell::new(false);
            let reserve = || {
                let mut state = shared.state();
                let free = state.switched < MAX_UPGRADED;
                if free {
                    state.switched += 1;
                    reserved.set(true);
                }
                free
            };
            // A client that hangs up early is its own problem, not ours.
            let life = Life {
                stopping: &shared.stopping,
                set_timeout: Some(&set_timeout),
                set_write_timeout: Some(&set_write_timeout),
                timeout: TIMEOUT,
                peer: stream.peer_addr().ok(),
                can_switch: true,
                reserve: Some(&reserve),
            };
            if let Ok(Some((then, early))) = run(&mut &*stream, &router, &life) {
                // The new protocol waits as long as it likes for the peer;
                // a write still may not hang. `stop` cuts it at its deadline.
                let _ = stream.set_read_timeout(None);
                let _ = stream.set_write_timeout(Some(TIMEOUT));
                if let Ok(owned) = stream.try_clone() {
                    // A panic there ends this connection, not the count of
                    // open ones, which `stop` waits on.
                    let _ = catch_unwind(AssertUnwindSafe(move || then(owned, early)));
                }
            }
            let mut state = shared.state();
            state.open -= 1;
            if reserved.get() {
                state.switched -= 1;
            }
            state.conns.retain(|(n, _)| *n != id);
            drop(state);
            shared.changed.notify_all();
        });
    }
    Ok(())
}

impl Stopper {
    /// True once `stop` was called. A handler may look at it, for instance to
    /// fail a readiness check.
    pub fn is_stopping(&self) -> bool {
        self.0.stopping()
    }

    /// Stops the server and waits up to `deadline` for it to finish.
    ///
    /// New connections are refused from now on. A connection waiting for its
    /// next request is closed within `IDLE_TICK`: it looks at the flag, since
    /// Windows can't wake a blocked read from another thread. A request being
    /// read or answered is finished, and its answer says `Connection: close`.
    /// A connection handed over by a `101` (a WebSocket) is not looked at:
    /// it is cut at `deadline` like the rest, unless it ends first.
    /// What is still open when `deadline` ends is cut off, and counted. The
    /// handlers of cut-off connections may still run to their end: when the
    /// program must not wait for them, it exits after `serve` returns.
    ///
    /// Calling it again, from any thread, is harmless.
    pub fn stop(&self, deadline: Duration) -> Report {
        let shared = &*self.0;
        // A deadline past what the clock can hold is none.
        let until = Instant::now().checked_add(deadline);
        // The flag first, then the wake-up: the connection that wakes
        // `accept` must find the flag set.
        shared.stopping.store(true, Ordering::SeqCst);
        let accepting = shared.state().accepting;
        let reached = accepting && shared.wake.iter().any(|address| TcpStream::connect_timeout(address, WAKE_TIMEOUT).is_ok());
        // Not reached can also mean that a client came first: it ended the
        // loop, and the listener is closed. The loop says so in a moment.
        let patience = Instant::now() + WAKE_TIMEOUT;
        let mut state = shared.state();
        while state.accepting || state.open > 0 {
            let now = Instant::now();
            let mut left = until.map_or(Duration::from_secs(3600), |until| until.saturating_duration_since(now));
            if state.open == 0 && !reached {
                left = left.min(patience.saturating_duration_since(now));
            }
            if left.is_zero() {
                break;
            }
            state = shared.changed.wait_timeout(state, left).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
        let woken = reached || !state.accepting;
        let cut_off = state.open;
        for (_, stream) in &state.conns {
            let _ = stream.shutdown(How::Both);
        }
        let report = *state.report.get_or_insert(Report { cut_off, woken });
        drop(state);
        shared.changed.notify_all();
        report
    }
}

/// Serves `router` on `listener` until accepting fails, one thread per
/// connection. A program that wants to stop it cleanly uses `Server`.
pub fn serve(listener: TcpListener, router: Router<Handler>) -> io::Result<()> {
    Server::new(listener)?.serve(router)
}

/// What a connection needs to know about the server around it.
struct Life<'a> {
    stopping: &'a AtomicBool,
    /// Sets the read timeout of the socket. None for a stream that is not
    /// one, or whose owner set its own timeout: then there is no ticking.
    set_timeout: Option<&'a dyn Fn(Duration)>,
    /// The same for writes.
    set_write_timeout: Option<&'a dyn Fn(Duration)>,
    /// How long one request may take to arrive and one response (or piece)
    /// to leave, as a whole. `TIMEOUT` but in tests.
    timeout: Duration,
    /// The client's address, for `Call::peer`.
    peer: Option<SocketAddr>,
    /// The connection is a socket that a `101` can hand over.
    can_switch: bool,
    /// Asked before a `101` is written: whether there is a place for one more
    /// switched connection, which this call then holds. None: no limit.
    reserve: Option<&'a dyn Fn() -> bool>,
}

/// The most that one `write` is given. The timeout of a socket is meant for
/// one wait, and on macOS it counts each wait for room in the buffer, not
/// the whole call: one large `write` to a slow reader would never time out.
const WRITE_SLICE: usize = 64 * 1024;

/// The interim answer to a request that says `Expect: 100-continue`.
const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";

/// Makes the next read wait at most until `deadline`: sets the socket's
/// timeout to what is left, or fails with `TimedOut` when nothing is. The
/// socket's own timeout counts each wait, so a client that sends a byte every
/// few seconds would never trip it; this is called before every read of a
/// request.
fn before_read(life: &Life, deadline: Option<Instant>) -> io::Result<()> {
    let Some(deadline) = deadline else { return Ok(()) };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(ErrorKind::TimedOut.into());
    }
    if let Some(set) = life.set_timeout {
        set(left);
    }
    Ok(())
}

/// Writes all of `bytes` within `life.timeout` of now, in slices, setting the
/// socket's timeout to what is left before each. Fails with `TimedOut` when
/// the client has not taken it all by then.
fn put(stream: &mut impl Write, life: &Life, mut bytes: &[u8]) -> io::Result<()> {
    let deadline = Instant::now().checked_add(life.timeout);
    while !bytes.is_empty() {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            if let Some(set) = life.set_write_timeout {
                set(left);
            }
        }
        match stream.write(&bytes[..bytes.len().min(WRITE_SLICE)]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => {} // by a signal: try again
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Answers the requests on `stream`, one after the other, until one of them
/// closes the connection or the client stops.
pub fn handle(stream: &mut (impl Read + Write), router: &Router<Handler>) -> io::Result<()> {
    let never = AtomicBool::new(false);
    let life = Life { stopping: &never, set_timeout: None, set_write_timeout: None, timeout: TIMEOUT, peer: None, can_switch: false, reserve: None };
    run(stream, router, &life).map(drop)
}

/// A connection handed over by a `101`: what serves it, and the bytes read
/// past the request.
type Switch = (Takeover, Vec<u8>);

fn run(stream: &mut (impl Read + Write), router: &Router<Handler>, life: &Life) -> io::Result<Option<Switch>> {
    // Bytes read past the end of the last request: the start of the next.
    let mut buffer = Vec::new();
    for served in 1..=MAX_REQUESTS {
        let Some(answer) = answer(stream, router, &mut buffer, life)? else { return Ok(None) };
        // A stop closes the connection after the request in hand; pipelined
        // requests behind it are not answered (RFC 9112 section 9.3.2: the
        // client may send them again).
        let keep = answer.keep && served < MAX_REQUESTS && !life.stopping.load(Ordering::SeqCst);
        // A body that ends with the connection (`until_close`, HTTP/1.0) has
        // nothing else to tell the client where it ends (RFC 9112 section
        // 6.3), so the connection must close after it.
        let keep = keep && !ends_at_close(&answer.response, answer.head);
        if answer.response.is_switching() {
            // Only a request that ended cleanly, on a socket, while the
            // server runs, is switched: otherwise the bytes that follow are
            // not the new protocol's, or nobody could serve them.
            let refusal = match () {
                _ if !life.can_switch => Response::text(501, "this connection cannot switch protocols"),
                _ if !keep || answer.head => Response::text(503, "cannot switch protocols now"),
                _ if life.reserve.is_some_and(|reserve| !reserve()) => Response::text(503, "too many switched connections"),
                _ => {
                    put(stream, life, &answer.response.to_head_bytes())?;
                    stream.flush()?;
                    return Ok(answer.response.take_over().map(|then| (then, buffer)));
                }
            };
            put(stream, life, &closing(refusal).to_bytes())?;
            stream.flush()?;
            return Ok(None);
        }
        let response = if keep { answer.response } else { closing(answer.response) };
        if response.is_streamed() {
            // Cut short: the client has what it has, and no more may follow it.
            if !send_streamed(stream, life, &response, answer.head)? || !keep {
                return Ok(None);
            }
            continue;
        }
        put(stream, life, &if answer.head { response.to_head_bytes() } else { response.to_bytes() })?;
        stream.flush()?;
        if !keep {
            return Ok(None);
        }
    }
    Ok(None)
}

struct Answer {
    response: Response,
    /// The request was `HEAD`: send the head only.
    head: bool,
    /// The request ended exactly where `buffer` now starts, and nobody asked
    /// to close: the connection may carry another.
    keep: bool,
}

/// Reads one request, leaving what follows it in `buffer`. None when the
/// client left, or sat idle, between requests.
fn answer(stream: &mut (impl Read + Write), router: &Router<Handler>, buffer: &mut Vec<u8>, life: &Life) -> io::Result<Option<Answer>> {
    let end = |response| Ok(Some(Answer { response, head: false, keep: false }));
    let mut chunk = [0u8; 4096];
    // Waiting for the first byte of a request: look up every `IDLE_TICK`.
    let idle_since = Instant::now();
    let mut ticking = buffer.is_empty() && life.set_timeout.is_some();
    // When the request must be in: `timeout` after its first byte, or from
    // now when the start of it is in `buffer` already.
    let mut deadline = if buffer.is_empty() { None } else { Instant::now().checked_add(life.timeout) };
    if let (true, Some(set)) = (ticking, life.set_timeout) {
        set(IDLE_TICK);
    }
    let (request, used) = loop {
        match parse(buffer) {
            Ok(Parsed::Done(request, used)) => break (request, used),
            Ok(Parsed::Incomplete) => {}
            Err(refused) => return end(refusal(refused)),
        }
        before_read(life, deadline)?;
        let n = match stream.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if buffer.is_empty() && matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                if ticking && !life.stopping.load(Ordering::SeqCst) && idle_since.elapsed() < TIMEOUT {
                    continue;
                }
                0
            }
            Err(e) => return Err(e),
        };
        if n == 0 && buffer.is_empty() {
            return Ok(None);
        }
        if n == 0 {
            return end(Response::text(400, "the request ended early"));
        }
        if buffer.is_empty() {
            // A request has begun: the slow-client timeout applies, and a stop
            // waits for it.
            deadline = Instant::now().checked_add(life.timeout);
        }
        buffer.extend_from_slice(&chunk[..n]);
        ticking = false;
    };
    *buffer = buffer.split_off(used);
    let (found, params) = match route(router, &request) {
        Ok(found) => found,
        Err(answer) => return Ok(Some(answer)),
    };
    if continues(&request, buffer) {
        put(stream, life, CONTINUE)?;
        stream.flush()?;
    }
    let framing = request.framing().expect("parse checked it");
    let length = if let Framing::Length(n) = framing { n } else { 0 };
    let body = if framing == Framing::Chunked {
        match read_chunked(stream, buffer, life, deadline)? {
            Ok(body) => body,
            Err(response) => return end(response),
        }
    } else {
        let mut body = std::mem::take(buffer);
        *buffer = if body.len() > length { body.split_off(length) } else { Vec::new() };
        while body.len() < length {
            before_read(life, deadline)?;
            let n = stream.read(&mut chunk[..(length - body.len()).min(4096)])?;
            if n == 0 {
                return end(Response::text(400, "the body ended early"));
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body
    };
    Ok(Some(call(found, &request, params, &body, life.peer)))
}

/// The handler of a request's route, and the route's params, decoded.
type Matched<'r, H> = (&'r H, Vec<(String, String)>);

/// Where a request goes once its head is read: its route's handler, or the
/// answer it gets at once, before any of its body is read (413, 404, 405).
/// Both servers ask this, `serve` and `serve_async`.
fn route<'r, H>(router: &'r Router<H>, request: &Request) -> Result<Matched<'r, H>, Answer> {
    let framing = request.framing().expect("parse checked it");
    let length = if let Framing::Length(n) = framing { n } else { 0 };
    // Past this line the body counts as unread, so each early answer below
    // keeps the connection only when there is no body to leave behind.
    let keep = framing == Framing::Length(0) && !request.wants_close();
    let head = request.method == "HEAD";
    let answer = |response| Err(Answer { response, head, keep });
    if length > MAX_BODY {
        return Err(Answer { response: Response::text(413, "body too large"), head, keep: false });
    }
    let method = if head { "GET" } else { request.method.as_str() };
    match router.find(method, &request.path) {
        Found::Route(handler, params) => Ok((handler, params)),
        Found::NotFound => answer(Response::text(404, "not found")),
        Found::NotAllowed(methods) => {
            let allow = methods.join(", ");
            answer(Response::text(405, "method not allowed").header("Allow", &allow).expect("tokens"))
        }
    }
}

/// Whether a request that `route` let through gets `100 Continue` now,
/// before its body is read: it waits for one, it has a body, and none of
/// the body is here yet (RFC 9110 section 10.1.1). The early answers of
/// `route` are the final status such a client may get instead.
fn continues(request: &Request, buffer: &[u8]) -> bool {
    let has_body = request.framing().expect("parse checked it") != Framing::Length(0);
    has_body && buffer.is_empty() && request.expects_continue()
}

/// Calls the handler with the request and its whole body. A panic is a 500,
/// and closes the connection.
fn call(found: &Handler, request: &Request, params: Vec<(String, String)>, body: &[u8], peer: Option<SocketAddr>) -> Answer {
    let call = Call { request, params, body, peer };
    answered(request, catch_unwind(AssertUnwindSafe(|| found(&call))).ok())
}

/// The answer to `request` once its handler has given `response`, or None
/// when it panicked: then a 500, which closes the connection. Both servers
/// end a call here, `serve` and `serve_async`.
fn answered(request: &Request, response: Option<Response>) -> Answer {
    let Some(response) = response else {
        return Answer { response: Response::text(500, "internal server error"), head: false, keep: false };
    };
    // HTTP/1.0 has no chunks: a streamed body there ends with the connection.
    let response = if request.version == (1, 0) { response.until_close() } else { response };
    Answer { response, head: request.method == "HEAD", keep: !request.wants_close() }
}

/// What decodes a chunked request body, within `MAX_BODY`.
fn chunked_body() -> Decoder {
    Decoder::new(chunked::Limits::new(MAX_BODY))
}

/// The answer to a chunked body that the decoder refused.
fn chunk_refusal(error: chunked::Error) -> Response {
    match error {
        chunked::Error::Malformed => Response::text(400, "bad chunked body"),
        chunked::Error::BodyTooLarge => Response::text(413, "body too large"),
        chunked::Error::LineTooLong => Response::text(431, "chunk line or trailers too large"),
    }
}

/// Reads a chunked body, leaving what follows it in `buffer`. The answer to
/// send instead when it is refused, too large or ends early.
fn read_chunked(stream: &mut impl Read, buffer: &mut Vec<u8>, life: &Life, deadline: Option<Instant>) -> io::Result<Result<Vec<u8>, Response>> {
    let mut decoder = chunked_body();
    let mut chunk = [0u8; 4096];
    loop {
        match decoder.feed(buffer) {
            Ok(used) => buffer.drain(..used),
            Err(error) => return Ok(Err(chunk_refusal(error))),
        };
        if decoder.is_done() {
            return Ok(Ok(decoder.into_body()));
        }
        before_read(life, deadline)?;
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(Err(Response::text(400, "the body ended early")));
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

/// The next piece of a streamed body; a panic in the producer is an error.
fn pull(response: &Response) -> Option<io::Result<Vec<u8>>> {
    catch_unwind(AssertUnwindSafe(|| response.next_piece())).unwrap_or_else(|_| Some(Err(io::Error::other("a piece panicked"))))
}

/// A streamed response as the bytes to write, one step at a time: the head,
/// each piece (as a chunk, or as it is within a promised length), then the
/// end. The next piece is pulled only when the last one is written, so a
/// slow reader slows the source and one piece at a time is held. Both
/// servers write a streamed answer with it, `serve` and `serve_async`.
struct Streamed<'r> {
    response: &'r Response,
    /// The request was `HEAD`: no piece is read.
    head: bool,
    /// The head is written (or refused).
    started: bool,
    /// A piece pulled already: the first, pulled before the head.
    next: Option<Option<io::Result<Vec<u8>>>>,
    /// The bytes of the body given out so far.
    sent: u64,
}

/// What a streamed response writes next.
enum Step {
    /// These bytes (maybe none), and more after them.
    More(Vec<u8>),
    /// These bytes (maybe none), and the answer is whole.
    Whole(Vec<u8>),
    /// These bytes (maybe none), and no more: the body is cut short or
    /// refused, and the connection must close.
    Cut(Vec<u8>),
}

impl<'r> Streamed<'r> {
    fn new(response: &'r Response, head: bool) -> Streamed<'r> {
        Streamed { response, head, started: false, next: None, sent: 0 }
    }

    /// The next step. The first piece is read before the head is written,
    /// so that its failure is a clean 500, not a 200 that stops.
    fn step(&mut self) -> Step {
        let response = self.response;
        if !self.started {
            self.started = true;
            let has_body = !self.head && response.has_body();
            if !has_body {
                return Step::Whole(response.to_head_bytes());
            }
            let first = pull(response);
            if let Some(Err(_)) = first {
                return Step::Cut(closing(Response::text(500, "internal server error")).to_bytes());
            }
            self.next = Some(first);
            return Step::More(response.to_head_bytes());
        }
        let promised = response.promised_length();
        match self.next.take().unwrap_or_else(|| pull(response)) {
            Some(Ok(piece)) => {
                self.sent += piece.len() as u64;
                let sent = self.sent;
                if promised.is_some_and(|promised| sent > promised) {
                    return Step::Cut(Vec::new());
                }
                Step::More(if response.is_chunked() { http::response::chunk(&piece) } else { piece })
            }
            None => {
                let sent = self.sent;
                if promised.is_some_and(|promised| sent < promised) {
                    return Step::Cut(Vec::new());
                }
                Step::Whole(if response.is_chunked() { LAST_CHUNK.to_vec() } else { Vec::new() })
            }
            Some(Err(_)) => Step::Cut(Vec::new()),
        }
    }
}

impl Step {
    /// The bytes to write, and then: None for more, or whether the answer
    /// is whole.
    fn split(self) -> (Vec<u8>, Option<bool>) {
        match self {
            Step::More(bytes) => (bytes, None),
            Step::Whole(bytes) => (bytes, Some(true)),
            Step::Cut(bytes) => (bytes, Some(false)),
        }
    }
}

/// Writes a streamed response. False when it was cut short or refused.
fn send_streamed(stream: &mut impl Write, life: &Life, response: &Response, head: bool) -> io::Result<bool> {
    let mut streamed = Streamed::new(response, head);
    loop {
        let (bytes, end) = streamed.step().split();
        if !bytes.is_empty() {
            put(stream, life, &bytes)?;
            stream.flush()?;
        }
        if let Some(whole) = end {
            return Ok(whole);
        }
    }
}

fn refusal(refused: Refused) -> Response {
    match refused {
        Refused::Malformed => Response::text(400, "bad request"),
        Refused::TooLarge => Response::text(431, "request head too large"),
        Refused::Unsupported => Response::text(501, "that transfer coding is not supported"),
        Refused::Version => Response::text(505, "use HTTP/1.1"),
    }
}

/// Whether the body of `response`, as sent, ends only where the connection
/// does: streamed with no chunks and no promised length. A `HEAD` answer, a
/// 204 or a 304 sends no body, so nothing ends there.
fn ends_at_close(response: &Response, head: bool) -> bool {
    response.is_streamed() && !response.is_chunked() && response.promised_length().is_none() && !head && response.has_body()
}

fn closing(response: Response) -> Response {
    response.header("Connection", "close").expect("valid header")
}

#[cfg(test)]
mod tests;
