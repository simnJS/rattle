# server

The I/O half of the Rattle back end: a `std::net` server that reads requests from a connection, routes each one with [`http`](../http/README.md), calls your handler and writes the answer. Every decision lives in the pure `http` crate. What remains here is a small amount of trusted I/O. Tracking: [#69](https://github.com/openrattleorg/rattle/issues/69).

```rust
use http::{response::Response, router::Router};
use server::{serve, Call, Handler};

let router = Router::new().route("GET", "/hello/:name", Box::new(|call: &Call| {
    Response::text(200, &format!("hello, {}", call.param("name").unwrap()))
}) as Handler);
serve(std::net::TcpListener::bind("127.0.0.1:8080")?, router)?;
```

A handler gets a `Call`: the parsed `request`, the route's decoded `params`, the whole `body`, and `peer`, the client's address (`None` through `handle` on a stream that is not a socket). Behind a proxy `peer` is the proxy; read the client from a header the proxy sets only when you trust it.

| Case | Answer |
|---|---|
| Malformed head (this includes an HTTP/1.1 request with no `Host`, with two, or with an invalid one) / head over 16 KiB / a coding other than `chunked` / HTTP 2+ | 400 / 431 / 501 / 505, and the handler never runs |
| Malformed chunked body / chunk lines or trailers too long / `Content-Length` and `Transfer-Encoding` together | 400 / 431 / 400 |
| Body over 1 MiB | 413, sent before the body is read (a chunked body, as soon as its sizes pass the limit) |
| Unknown path / known path, other method | 404 / 405 with `Allow` |
| Handler panics | 500, and the server keeps serving |
| More than 256 connections open that are not switched (see "Switching protocols") | 503 straight away |
| Client that takes over 10 s to send one request (from its first byte), or to take one response (or one piece of a streamed one), however slowly it keeps going; or idle for 10 s between requests | Connection closed |
| `Expect: 100-continue` (HTTP/1.1) with a body | `100 Continue` before the body is read, unless the request gets its final answer at once (413, 404, 405) or some of the body has come already (RFC 9110 section 10.1.1) |
| `HEAD` | Answered as `GET`, without the body |
| Handler returns `Response::streaming(..)` | Pieces written as they come: chunked for HTTP/1.1, until the connection closes for HTTP/1.0, nothing for `HEAD`, 204 and 304. If a piece fails, no end is written and the connection closes |
| Handler returns `Response::streaming_sized(.., length, ..)` | Pieces written as they are, with `Content-Length`. Pieces that end short of `length`, or would pass it, cut the body and close the connection, so the client sees a short body, never a wrong one that looks whole |

An HTTP/1.1 connection is kept for up to 100 requests, and pipelined requests are answered in order. It is closed, with `Connection: close` in the last answer, after `Connection: close` (in any case, in any field, among other items), after any HTTP/1.0 request, after a streamed answer whose body ends with the connection (`Response::until_close`, which rpc's downloads and event streams use), after a refused request, after a 404 or 405 for a request that has a body, after a panic, and after the 100th request. A body (chunked ones too, decoded, trailers dropped) is always read in full before the handler runs, so none of it can be taken for the next request. The next request is read only after a streamed answer is written.

## Switching protocols

A handler that answers `101` with `Response::switching(then)` (a WebSocket handshake, say) gets the socket: the server writes the head, then calls `then(stream, early)` on the connection's thread, where `early` are the bytes the client sent after its request. The connection is closed when `then` returns, and a panic in it is caught. The read timeout is taken off (the new protocol keeps its own), the write timeout stays. A switch is refused, with `Connection: close`, when it cannot be served: `501` from `handle` (no socket to give), `503` when the connection is closing anyway (`Connection: close`, HTTP/1.0, the 100th request, a stop) or for `HEAD`. A switched connection does not count in the 256 of `MAX_CONNECTIONS`, which are for requests: it counts in `MAX_UPGRADED` (256), and past that a switch is refused with a `503`. A stop cuts switched connections at its deadline, like any other.

## Stopping cleanly

```rust
let server = server::Server::new(listener)?;
let stopper = server.stopper();          // Clone, Send, Sync: hand it to any thread
std::thread::spawn(move || {
    // when your program decides to stop:
    let report = stopper.stop(std::time::Duration::from_secs(10));
    eprintln!("{} connection(s) cut off", report.cut_off);
});
server.serve(router)?;                   // returns once the stop is done
```

`serve(listener, router)` is the same server that nobody can stop.

| At the stop | What happens |
|---|---|
| New connection | Refused: the listener is closed, the system turns it away |
| Connection waiting for a request | Closed within 50 ms (it checks the flag; waking a blocked read from another thread does not work on Windows) |
| Request being read or answered | Finished; the answer says `Connection: close`. Requests pipelined behind it are not started |
| Still open at the deadline | Cut off, and counted in `Report::cut_off`. A handler may keep running; exit the program after `serve` returns |

`accept` is woken by a connection to the listener's own address, so there is no busy waiting. For a listener on `0.0.0.0` or `::` that is loopback; if nothing can connect there, `Report::woken` is false and the loop ends at the next connection from anyone. A full connection limit does not block it. A request still in transit at the very moment of the stop may be dropped.

SIGTERM doesn't stop it yet: std can't catch a signal, and `stack/` allows neither `unsafe` nor crates. So your program decides when to call `stop`, and one that can catch signals calls it from there.

## Many connections on one thread (Unix)

`serve` gives each connection a thread. `serve_async` serves them all on the one thread of [`runtime`](../runtime/README.md)'s `block_on`, a task for each connection, waiting on its non-blocking sockets ([#270](https://github.com/openrattleorg/rattle/issues/270)):

```rust
let listener = runtime::net::TcpListener::bind("127.0.0.1:8080")?;
runtime::block_on(server::serve_async(listener, router))?;
```

It takes the same `Router<Handler>` and reads requests with the same code as `serve`: the heads, routes, bodies (chunked ones too), `Expect: 100-continue`, `HEAD`, `MAX_BODY`, `MAX_CONNECTIONS` and `TIMEOUT` of the tables above, with the same answers, and a handler that panics gets 500. It keeps a connection as `serve` does: up to 100 requests, pipelined ones answered in order, closed with `Connection: close` in the last answer after the same requests (`Connection: close`, HTTP/1.0, a refused request, a 404 or 405 for a request that has a body, a panic, a body that ends with the connection, the 100th request), after a streamed body cut short, and after 10 s of silence between two. Every request of a kept connection has the limits and timeouts of the first, and a kept connection holds its place in `MAX_CONNECTIONS` between requests. A connection that stalls in its head, in its body or before its first byte holds up no other.

### Handlers that wait

A `Handler` runs to its end on the runtime's thread, so one that blocks (a sleep, a database call) holds every connection until it returns. An `AsyncHandler` gives a future instead, and holds none while it waits on a `runtime` timer or socket:

```rust
use server::async_handler;

let router = Router::new().route("GET", "/hello/:name", async_handler(|call| Box::pin(async move {
    runtime::sleep(std::time::Duration::from_millis(100)).await;
    Response::text(200, &format!("hello, {}", call.param("name").unwrap()))
})));
runtime::block_on(server::serve_async(listener, router))?;
```

- The future gets the `Call` and may borrow it. Pass the closure to `async_handler`, which lets Rust see that borrow.
- It is polled on the runtime's thread, so neither it nor the handler needs to be `Send`. Make such a router on the thread that serves it.
- A panic, in the call or in the future, is a 500 that closes the connection.
- A future has no deadline of its own, as a `Handler` has none: wrap a wait that could be long in `runtime::timeout`.
- A router holds one kind of handler: `serve_async` takes any `Router<H>` where `H: Respond`, which both are. A plain function goes in a router of `AsyncHandler`s as `async_handler(|call| { let response = f(&call); Box::pin(std::future::ready(response)) })`.

### Streamed answers

`Response::streaming(..)` and `streaming_sized(..)` are written with the code `serve` writes them with, so the bytes and the cuts are the same: chunked for HTTP/1.1, until the connection closes for HTTP/1.0, nothing for `HEAD`, 204 and 304, exactly the promised length, a clean 500 when the first piece fails, and no end when a later one does. The socket waits, the thread does not:

- A piece is pulled only once the last one is written, so a client that reads slowly slows the source, and one piece at a time is held.
- Each piece must be taken within `TIMEOUT`. A client that stops reading is cut off then, and gives its place back.
- The other connections go on between two pieces. The pieces come from an iterator, pulled on the runtime's thread: a source that blocks (a file read, a sleep) holds every connection for the time of one piece.

### Switching protocols

A takeover of `Response::switching` is given a blocking `std::net::TcpStream`, on a thread of its own; `serve_async` has neither. Give it `switching_async(response, then)` instead: `then` gets the socket, an `Upgraded`, and the bytes the client sent after its request, and its future runs as the connection's task, beside the other connections.

```rust
use server::{switching_async, Upgraded};

let router = Router::new().route("GET", "/echo", Box::new(|_: &Call| {
    let response = Response::new(101).header("Upgrade", "echo").unwrap();
    switching_async(response, |socket: Upgraded, early: Vec<u8>| async move {
        let _ = socket.write_all(&early).await;
        let mut buffer = [0u8; 4096];
        while let Ok(n @ 1..) = socket.read(&mut buffer).await {
            if socket.write_all(&buffer[..n]).await.is_err() {
                break;
            }
        }
    })
}) as Handler);
```

- Call it in a handler that `serve_async` runs, in a `Handler` or in an `AsyncHandler`'s future. Anywhere else nobody would take the socket, and it gives a 501.
- A switch is refused as `serve` refuses it, with `Connection: close` and no `101`: 503 for `HEAD`, on a connection that closes anyway (`Connection: close`, HTTP/1.0, the 100th request) and past `MAX_UPGRADED` switched connections, and 501 for a takeover of `Response::switching`, which would block the thread.
- A switched connection gives its place among the `MAX_CONNECTIONS` back. It holds one of the `MAX_UPGRADED` until its `Upgraded` is dropped, wherever the future moves it, and dropping it closes the connection.
- `Upgraded::read` waits as long as the new protocol likes: wrap it in `runtime::timeout`. Each `Upgraded::write_all` must be taken whole within `TIMEOUT`, so a client that stops reading cannot hold the connection (the write timeout that `serve` leaves on its socket counts each wait instead). Write what is large in parts.
- A panic in the future ends its connection only.
- A WebSocket: `ws::blocking::Socket` needs a blocking stream, so over `Upgraded` drive `ws::connection::Connection` (bytes in, events and frames out) yourself. An async socket for it, in `ws`, is still to come.

### What `serve_async` does not do yet

| `serve_async` | What happens |
|---|---|
| A handler that answers with `Response::switching(..)` | 501, with `Connection: close`: its takeover blocks, and would hold every connection of the thread. Use `switching_async` |
| A `Handler` that blocks | Holds every connection until it returns. Write what waits as an `AsyncHandler` |
| A streamed body whose pieces wait (on an event, a database) | Not there: the pieces come from an iterator pulled on the runtime's thread, and one that blocks holds every connection for that piece |
| A WebSocket over `Upgraded` | No async socket for it yet (`ws` has a blocking one): drive `ws::connection::Connection` over `Upgraded` |
| A clean stop | None yet, and no `Stopper`. `serve_async` returns only when accepting fails; when `block_on` returns, the connections still open are dropped |
| Windows | Not there: `runtime` has no sockets on Windows yet |

## HTTPS

There is no TLS here yet ([the plan](../../rfcs/0000-https.md), [#271](https://github.com/openrattleorg/rattle/issues/271)). Until there is, put a reverse proxy in front that ends TLS: Caddy, nginx, or the load balancer of your cloud provider.

- **Bind to an address that only the proxy can reach**: `127.0.0.1`, or a private network. Never a public address. Whoever reaches this server directly sends passwords and cookies in the clear.
- **Let the proxy redirect `http://` to `https://`, and turn on HSTS there** (`Strict-Transport-Security`), so that a browser doesn't try plain HTTP again.
- **The peer's address is the proxy's.** A client can send `X-Forwarded-For` too, so believe such a header only if your proxy overwrites it.
- **Don't write TLS, key exchange or signatures in an app.**

With [Caddy](https://github.com/caddyserver/caddy), which gets and renews the certificate by itself, the whole configuration is:

```
app.example.com {
	header Strict-Transport-Security "max-age=31536000"
	reverse_proxy 127.0.0.1:8080
}
```

## Tests

Each case in the table above has a test, run over an in-memory pipe (a byte at a time and all at once) and over a real loopback socket. `serve_async` has its own, over loopback, in `src/tests/asynchronous.rs`: three stalled connections and an ordinary request with a body answered beside them, every handler on the one thread; two and three requests on one connection, pipelined ones (cut anywhere), the requests after which it closes and the 100th; the refusals, on a first request and on a later one; the connection limit, with a kept connection holding its place; a client that sends nothing (before its first request or between two), trickles a request or does not read an answer; and `AsyncHandler`s, one waiting on a timer and one on a socket while other connections are answered, one that uses its call after a wait, and one that panics. `src/tests/asynchronous/streamed.rs` has the streamed answers of `serve`'s tests again over `serve_async`, a 64 MiB body that the client stops reading and then reads slowly while other connections are answered (the source is never far ahead of the reader), a slow source that holds the others for one piece, and a client that stops reading, cut at the timeout, whose place comes back. `src/tests/asynchronous/switch.rs` has a WebSocket echo written by hand from RFC 6455 (its first frame sent with the handshake, an ordinary request answered while it waits, then the closing handshake and the end of the connection), the place of a switched connection and its limit, the switches that are refused, a write on a switched socket cut at the timeout, a takeover that panics, and the takeovers that must not run.

```sh
stack/test.sh server
```
