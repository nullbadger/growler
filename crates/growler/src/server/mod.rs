//! HTTP entry for the Growler protocol.
//!
//! [`App`] serves `POST /growler` and `GET /ready`. The application gives it
//! three things: what runs a call ([`Execute`]; [`Service`] for a code-first
//! API), who is calling ([`Authenticate`]), and what wakes live calls (a
//! [`Notify`]). The server names no header and no token format.
//!
//! # Order of a request
//!
//! 1. `authenticate(headers)`. A rejection, or an anonymous request when the
//!    executor does not allow one, is `unauthorized`. The body is not
//!    buffered, inflated, or decoded for it.
//! 2. `Content-Type` must be `application/cbor`, or the answer is 415.
//! 3. The body is read and inflated under the request byte limit.
//! 4. The envelope is decoded and the selection is checked.
//! 5. The call runs. A panic anywhere in it is `internal`, not a dropped connection.
//!
//! # Browsers
//!
//! The router has no CORS layer: a page on another origin cannot call it, and
//! `OPTIONS` is 405. To allow one, wrap the router in a CORS layer that names
//! the origins, the request headers your authenticator reads, and
//! `content-type`. Over plain HTTP/1.1 a browser opens about six connections
//! per origin and every live call holds one; serve HTTP/2 for more.
//!
//! # Binding
//!
//! [`bind`] and [`serve`] listen on a loopback address and refuse any other.
//! The idempotency store and the notifier of this package live in one
//! process, and a loopback listener is one process. [`router`] returns the
//! routes for a listener the application owns. Nothing is checked there:
//! keeping it to one process is then the application's job.

mod auth;
mod body;
pub mod live;
pub mod log;
#[cfg(feature = "playground")]
pub mod playground;
mod service;

use std::{
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    routing::{get, post},
    Router,
};
use http_body::{Body as HttpBody, Frame};

use crate::exec::{self, guarded, live::Notify, Budget, Identity};
use crate::schema::{Limits, Schema};
use crate::wire::selection;
use crate::wire::{self, Codec, ErrorCode, Response, Status};

pub use auth::{constant_time_eq, Authenticate, Bearer, CookieOrigin};
pub use service::Service;

/// The JavaScript client: one ES module with no dependencies, for the browser
/// and Node. Serve it next to the API, or copy it into the application.
pub const CLIENT_JS: &str = include_str!("../../js/client.js");

/// How long past the call deadline the server waits for an executor to
/// return before it answers `timeout` itself.
const GRACE: Duration = Duration::from_secs(2);

/// What [`Execute::call`] returns: the response, and the topics a live call watched.
pub type CallFuture<'a> = Pin<Box<dyn Future<Output = (Response, Vec<Vec<u8>>)> + Send + 'a>>;

/// Runs one checked call.
///
/// [`Service`] implements this for code-first APIs. Implement it yourself to
/// run a hand-written [`crate::exec::Resolve`]: build an
/// [`Engine`](crate::exec::Engine) with [`Execute::config`], execute, and
/// return the response with `engine.topics()`.
///
/// The future must be `Send`. A resolver that holds an `Rc` or a `RefCell`
/// across an await cannot be served.
pub trait Execute: Send + Sync + 'static {
    /// The schema requests are checked against. A checked selection carries
    /// it, so the engine in `call` runs this schema and no other.
    fn schema(&self) -> &Schema;

    /// The deadline, the invocation cap, and whether anonymous requests are
    /// let in. `call` must give the engine the same value.
    fn config(&self) -> exec::Config {
        exec::Config::default()
    }

    /// `GET /ready`. False when a store the resolvers need is down.
    fn ready(&self) -> bool {
        true
    }

    /// Run one checked call and return the response with the topics it watched.
    /// `budget` carries the invocation budget and the cancel flag; pass it to the engine.
    fn call<'a>(
        &'a self,
        checked: &'a selection::Checked,
        identity: &'a Identity,
        budget: &'a Arc<Budget>,
    ) -> CallFuture<'a>;
}

/// Ends the open live calls of an [`App`]. Get it from [`App::stop`] before
/// the app moves into a router.
#[derive(Clone)]
pub struct Stop(Arc<tokio::sync::watch::Sender<bool>>);

impl Stop {
    fn new() -> Self {
        Self(Arc::new(tokio::sync::watch::channel(false).0))
    }

    /// Every open live call sends a last `unavailable` item and ends. New
    /// live calls are refused. Unary calls are not affected.
    pub fn stop(&self) {
        self.0.send_replace(true);
    }

    /// True once [`Stop::stop`] was called.
    pub fn is_stopped(&self) -> bool {
        *self.0.borrow()
    }

    async fn stopped(&self) {
        let mut flag = self.0.subscribe();
        let _ = flag.wait_for(|stopped| *stopped).await;
    }
}

type Routes = Box<dyn FnOnce(Router) -> Router + Send + Sync>;

/// The protocol endpoint: an executor, an authenticator, and a notifier.
pub struct App<E, A, N> {
    execute: E,
    authenticate: A,
    notifier: N,
    codec: Codec,
    schema_text: String,
    log: log::Hook,
    live_limits: live::Limits,
    posts: live::Posts,
    stop: Stop,
    routes: Option<Routes>,
}

impl<E, A, N> App<E, A, N>
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    /// An endpoint for `execute`, with the default log and live limits.
    pub fn new(execute: E, authenticate: A, notifier: N) -> Self {
        let codec = Codec::new(execute.schema().limits().clone());
        let schema_text = execute.schema().print();
        Self {
            execute,
            authenticate,
            notifier,
            codec,
            schema_text,
            log: Arc::new(|entry| eprint!("{entry}")),
            live_limits: live::Limits::default(),
            posts: live::Posts::default(),
            stop: Stop::new(),
            routes: None,
        }
    }

    /// Where call entries go: one per call and per live snapshot. The default
    /// prints each entry to standard error. `|_| {}` drops them.
    ///
    /// The hook runs on the request task. Hand the entry to your logger and
    /// return; do not block.
    pub fn with_log(mut self, log: impl Fn(&log::Entry<'_>) + Send + Sync + 'static) -> Self {
        self.log = Arc::new(log);
        self
    }

    /// Caps on open live POSTs, and the ping interval.
    pub fn with_live_limits(mut self, limits: live::Limits) -> Self {
        self.live_limits = limits.checked();
        self
    }

    /// More routes next to `/growler`: a page, the playground, a metrics endpoint.
    /// The closure gets the protocol router and returns the one to serve.
    pub fn with_routes(
        mut self,
        routes: impl FnOnce(Router) -> Router + Send + Sync + 'static,
    ) -> Self {
        self.routes = Some(match self.routes.take() {
            Some(first) => Box::new(move |router| routes(first(router))),
            None => Box::new(routes),
        });
        self
    }

    /// The handle that ends open live calls. [`Handle::shutdown`] uses it.
    pub fn stop(&self) -> Stop {
        self.stop.clone()
    }

    /// The schema requests are checked against.
    pub fn schema(&self) -> &Schema {
        self.execute.schema()
    }

    fn limits(&self) -> &Limits {
        self.execute.schema().limits()
    }

    /// Answer one POST. The body stays in `body` until the request has
    /// earned the read: a refusal before that leaves it for the caller to discard.
    async fn respond(
        self: &Arc<Self>,
        headers: &HeaderMap,
        body: &mut Option<Body>,
        started: Instant,
        json: bool,
    ) -> axum::response::Response {
        let mut at = Exchange {
            started,
            json,
            headers,
            caller: None,
        };
        let refuse =
            |error: wire::Error| Response::failure("0", error.code(), error.message().to_owned());
        // Who is calling. The body is not looked at before this is settled.
        let identity = match self.authenticate.authenticate(headers) {
            Ok(identity) => identity,
            Err(error) => {
                let message = match error.code() {
                    ErrorCode::Internal => "internal",
                    _ => error.message(),
                };
                return self.reply(Response::failure("0", error.code(), message), &at, None);
            }
        };
        let config = self.execute.config();
        at.caller = identity.caller().map(|caller| caller.id());
        if at.caller.is_none() && !config.allow_anonymous {
            let failure = Response::failure("0", ErrorCode::Unauthorized, "missing caller");
            return self.reply(failure, &at, None);
        }
        if !body::is_cbor(headers) {
            let failure = Response::failure(
                "0",
                ErrorCode::BadRequest,
                "content-type must be application/cbor",
            );
            return self.reply(failure, &at, Some(StatusCode::UNSUPPORTED_MEDIA_TYPE));
        }
        let limit = self.limits().request_bytes;
        let raw = match body::read(body.take().unwrap_or_default(), limit).await {
            Ok(raw) => raw,
            Err(error) => return self.reply(refuse(error), &at, None),
        };
        let plain = match body::decode_body(headers, raw, limit) {
            Ok(plain) => plain,
            Err(error) => return self.reply(refuse(error), &at, None),
        };
        let request = match self.codec.decode_request(&plain) {
            Ok(request) => request,
            Err(error) => return self.reply(refuse(error), &at, None),
        };
        drop(plain);
        if request.is_introspection() {
            let schema = Response::introspection(request.id(), &self.schema_text);
            return self.reply(schema, &at, None);
        }
        let checked = match selection::Checker::new(self.execute.schema()).check(&request) {
            Ok(checked) => checked,
            Err(error) => {
                let failure = Response::failure(request.id(), error.code(), error.message());
                return self.reply(failure, &at, None);
            }
        };
        drop(request);
        if checked.is_live() {
            return match self.live(identity.clone(), checked) {
                Ok(frames) => live_response(frames),
                Err(failure) => self.reply(failure, &at, None),
            };
        }
        let budget = Budget::new(config.max_invocations);
        let response = match self.run(&checked, &identity, &budget, config).await {
            Ok((response, _)) => response,
            Err(failure) => failure,
        };
        self.reply(response, &at, None)
    }

    /// Run the executor. A panic in it is `internal`. An executor that does
    /// not come back after its own deadline is `timeout`.
    async fn run(
        &self,
        checked: &selection::Checked,
        identity: &Identity,
        budget: &Arc<Budget>,
        config: exec::Config,
    ) -> Result<(Response, Vec<Vec<u8>>), Response> {
        let call = guarded(async { self.execute.call(checked, identity, budget).await });
        tokio::pin!(call);
        tokio::select! {
            biased;
            outcome = &mut call => outcome.map_err(|_| {
                Response::failure(checked.id(), ErrorCode::Internal, "internal")
            }),
            () = tokio::time::sleep(config.deadline.saturating_add(GRACE)) => {
                // Cancel before the call is dropped, so resolvers that poll it see why.
                budget.cancel();
                Err(Response::failure(checked.id(), ErrorCode::Timeout, "deadline"))
            }
        }
    }

    /// Log the response and turn it into HTTP.
    fn reply(
        &self,
        response: Response,
        at: &Exchange<'_>,
        forced: Option<StatusCode>,
    ) -> axum::response::Response {
        // A call that ran and does not fit the limit keeps none of its data.
        // A failure envelope is small and is sent whatever the limit is.
        let limit = self.limits().response_bytes;
        let ran = response.status() != Status::Error;
        let mut response = if ran && response.encoded_len() > limit {
            Response::too_large(response.id())
        } else {
            response
        };
        let (bytes, content_type) = if at.json {
            let mut bytes = body::debug_json(&response);
            // The debug encoding is longer than CBOR. It is held to the same limit.
            if ran && bytes.len() > limit {
                response = Response::too_large(response.id());
                bytes = body::debug_json(&response);
            }
            (bytes, "application/json")
        } else {
            (response.encode(), "application/cbor")
        };
        log::report(&self.log, &response, at.caller, at.started.elapsed(), false);
        let status = forced.unwrap_or_else(|| {
            StatusCode::from_u16(response.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        });
        let (bytes, encoding) = body::compress_response(at.headers, bytes);
        let mut builder = protocol_headers(axum::response::Response::builder().status(status))
            .header(header::CONTENT_TYPE, content_type)
            .header(header::VARY, "accept, accept-encoding");
        if let Some(encoding) = encoding {
            builder = builder.header(header::CONTENT_ENCODING, encoding);
        }
        if status == StatusCode::UNAUTHORIZED {
            let challenge = self
                .authenticate
                .challenge()
                .and_then(|value| HeaderValue::from_str(value).ok());
            if let Some(challenge) = challenge {
                builder = builder.header(header::WWW_AUTHENTICATE, challenge);
            }
        }
        builder
            .body(Body::from(bytes))
            .unwrap_or_else(|_| axum::response::Response::new(Body::empty()))
    }
}

/// What a reply needs to know about the request it answers.
struct Exchange<'a> {
    started: Instant,
    json: bool,
    headers: &'a HeaderMap,
    caller: Option<&'a str>,
}

/// A response to this endpoint depends on the caller. It is never stored and never sniffed.
fn protocol_headers(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
}

fn live_response(frames: live::Frames) -> axum::response::Response {
    protocol_headers(axum::response::Response::builder().status(StatusCode::OK))
        .header(header::CONTENT_TYPE, "application/cbor-seq")
        .header("x-accel-buffering", "no")
        .body(Body::new(LiveBody(frames)))
        .unwrap_or_else(|_| axum::response::Response::new(Body::empty()))
}

struct LiveBody(live::Frames);

impl HttpBody for LiveBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        self.get_mut()
            .0
            .poll_next(cx)
            .map(|item| item.map(|bytes| Ok(Frame::data(Bytes::from(bytes)))))
    }
}

/// The routes of `app`: `POST /growler`, `GET /ready`, and what
/// [`App::with_routes`] added. For a listener the application owns. Unlike
/// [`bind`], it does not look at the address.
pub fn router<E, A, N>(mut app: App<E, A, N>) -> Router
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let routes = app.routes.take();
    let router = Router::new()
        .route("/growler", post(handle::<E, A, N>))
        .route("/ready", get(ready::<E, A, N>))
        // The handler reads the body itself, under the request byte limit.
        .layer(DefaultBodyLimit::disable())
        .with_state(Arc::new(app));
    match routes {
        Some(extend) => extend(router),
        None => router,
    }
}

/// Bind a loopback address, serve, and stop on Ctrl-C.
pub async fn serve<E, A, N>(addr: SocketAddr, app: App<E, A, N>) -> std::io::Result<()>
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let handle = bind(addr, app).await?;
    let _ = tokio::signal::ctrl_c().await;
    handle.shutdown().await
}

/// A running server.
pub struct Handle {
    addr: SocketAddr,
    shutdown: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    stop: Stop,
}

impl Handle {
    /// The bound address, with the real port when the request was for port 0.
    pub fn address(&self) -> SocketAddr {
        self.addr
    }

    /// Stop accepting, end the open live calls, and wait for requests in flight.
    pub async fn shutdown(self) -> std::io::Result<()> {
        self.stop.stop();
        let _ = self.shutdown.send(true);
        match self.task.await {
            Ok(served) => served,
            Err(error) => Err(std::io::Error::other(error)),
        }
    }
}

/// Bind a loopback address and serve `app` on the current Tokio runtime.
///
/// Any other address is refused. To serve one, put [`router`] on a listener
/// of your own.
pub async fn bind<E, A, N>(addr: SocketAddr, app: App<E, A, N>) -> std::io::Result<Handle>
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    if !addr.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing to bind {addr}: not a loopback address"),
        ));
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let stop = app.stop();
    let router = router(app);
    let (shutdown, mut flag) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = flag.changed().await;
            })
            .await
    });
    Ok(Handle {
        addr,
        shutdown,
        task,
        stop,
    })
}

async fn ready<E, A, N>(State(app): State<Arc<App<E, A, N>>>) -> axum::response::Response
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let ready = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.execute.ready()))
        .unwrap_or(false);
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    axum::response::Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::empty())
        .unwrap_or_else(|_| axum::response::Response::new(Body::empty()))
}

async fn handle<E, A, N>(
    State(app): State<Arc<App<E, A, N>>>,
    request: axum::extract::Request,
) -> axum::response::Response
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let json = body::wants_json(&parts.headers);
    let mut body = Some(body);
    let response = match guarded(app.respond(&parts.headers, &mut body, started, json)).await {
        Ok(response) => response,
        // A panic outside a resolver: in the authenticator, the log hook, or here.
        Err(_) => {
            let at = Exchange {
                started,
                json,
                headers: &parts.headers,
                caller: None,
            };
            let failure = Response::failure("0", ErrorCode::Internal, "internal");
            app.reply(failure, &at, None)
        }
    };
    // A refused request may still be sending its body. A client that asked
    // first (`Expect: 100-continue`) has not sent it, and is not asked to.
    if let Some(unread) = body.filter(|_| !body::expects_continue(&parts.headers)) {
        body::discard(unread, app.limits().request_bytes).await;
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Caller;
    use crate::wire::Value;

    /// An executor that never honors its deadline, or that panics.
    struct Stuck {
        schema: Schema,
        panic: bool,
    }

    impl Execute for Stuck {
        fn schema(&self) -> &Schema {
            &self.schema
        }

        fn call<'a>(
            &'a self,
            checked: &'a selection::Checked,
            _identity: &'a Identity,
            _budget: &'a Arc<Budget>,
        ) -> CallFuture<'a> {
            Box::pin(async move {
                if self.panic {
                    panic!("executor bug");
                }
                tokio::time::sleep(Duration::from_secs(3600)).await;
                (
                    Response::failure(checked.id(), ErrorCode::Internal, "unused"),
                    Vec::new(),
                )
            })
        }
    }

    fn deny(_headers: &HeaderMap) -> Result<Identity, crate::exec::Error> {
        Err(crate::exec::Error::new(
            ErrorCode::Unauthorized,
            "missing caller",
        ))
    }

    type Deny = fn(&HeaderMap) -> Result<Identity, crate::exec::Error>;

    fn stuck(panic: bool, limits: Limits) -> App<Stuck, Deny, exec::live::Memory> {
        let schema = Schema::parse("$root { ping() -> bool }\n", &limits).unwrap();
        App::new(
            Stuck { schema, panic },
            deny as Deny,
            exec::live::Memory::new(),
        )
        .with_log(|_| {})
    }

    async fn run_stuck(panic: bool) -> (Result<(Response, Vec<Vec<u8>>), Response>, Arc<Budget>) {
        let app = stuck(panic, Limits::new());
        let ping = Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text("req".into())),
            (
                "$root".into(),
                Value::Map(vec![("ping".into(), Value::Bool(true))]),
            ),
        ]);
        let request = app.codec.decode_request(&ping.encode()).unwrap();
        let checked = selection::Checker::new(app.schema())
            .check(&request)
            .unwrap();
        let identity = Identity::Caller(Caller::new("ada").unwrap());
        let budget = Budget::new(10);
        let config = app.execute.config();
        let outcome = app.run(&checked, &identity, &budget, config).await;
        (outcome, budget)
    }

    #[tokio::test(start_paused = true)]
    async fn an_executor_that_does_not_return_is_a_timeout() {
        let started = tokio::time::Instant::now();
        let (outcome, budget) = run_stuck(false).await;
        let failure = outcome.unwrap_err();
        assert_eq!(failure.error().unwrap().code(), ErrorCode::Timeout);
        assert_eq!(failure.id(), "req");
        // The call is told it was cancelled, and the wait is the deadline plus the grace.
        assert!(budget.cancelled());
        assert_eq!(started.elapsed(), exec::Config::default().deadline + GRACE);
    }

    #[tokio::test]
    async fn an_executor_that_panics_is_internal() {
        let (outcome, _) = run_stuck(true).await;
        let failure = outcome.unwrap_err();
        assert_eq!(failure.error().unwrap().code(), ErrorCode::Internal);
        assert_eq!(failure.error().unwrap().message(), "internal");
    }

    #[test]
    fn stop_is_seen_by_waiters_that_start_later() {
        let stop = Stop::new();
        assert!(!stop.is_stopped());
        stop.stop();
        assert!(stop.is_stopped());
        // A waiter that subscribes after the fact does not hang.
        crate::exec::drive(stop.stopped());
    }

    #[test]
    fn a_failure_goes_out_whatever_the_limit_and_oversize_data_is_dropped() {
        let app = stuck(
            false,
            Limits {
                response_bytes: 8,
                ..Limits::new()
            },
        );
        let headers = HeaderMap::new();
        let at = Exchange {
            started: Instant::now(),
            json: false,
            headers: &headers,
            caller: None,
        };
        let failure = Response::failure("req", ErrorCode::Unauthorized, "missing caller");
        let reply = app.reply(failure, &at, None);
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
        // The call ran, so the answer is still data: `$root` is `too_large`.
        let big = Response::ok("req", Value::Text("x".repeat(64)));
        let reply = app.reply(big, &at, None);
        assert_eq!(reply.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn only_a_loopback_address_is_bound() {
        let refused = bind("0.0.0.0:0".parse().unwrap(), stuck(false, Limits::new())).await;
        let Err(error) = refused else {
            panic!("bound a public address");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        let handle = bind("127.0.0.1:0".parse().unwrap(), stuck(false, Limits::new()))
            .await
            .unwrap();
        assert!(handle.address().ip().is_loopback());
        handle.shutdown().await.unwrap();
    }
}
