//! HTTP entry for the Growler protocol.
//!
//! This module serves `POST /growler` and, when mounted, the playground.
//! It does not know an API key. An application supplies the schema, the
//! execute function, the authenticator, and the notifier.

mod auth;
mod playground;

use std::{
    collections::HashMap,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::Html,
    routing::{get, post},
    Router,
};
use crate::exec::{Identity, Notify};
use crate::schema::{Limits, Schema};
use crate::wire::{
    CheckedSelection, Codec, ErrorCode, Request, Response, SelectionChecker, Status, WireValue,
};
use http_body::{Body as HttpBody, Frame};
use tokio::sync::mpsc;

const LIVE_PER_CALLER: u32 = 32;
const LIVE_GLOBAL: u32 = 256;

pub use auth::{Authenticate, Bearer, CookieOrigin};
pub use crate::exec::{Budget, ErrorCode as ExecCode, ExecError, Identity as CallerIdentity};
pub use playground::{
    page as playground_page, page_with_key as playground_page_with_key, request_from_json,
    response_json,
};

/// Runs one call. Async so a resolver can await a database.
pub trait Execute: Send + Sync + 'static {
    fn deadline(&self) -> Duration {
        Duration::from_secs(5)
    }

    /// Resolver invocations for one unary call and for each live snapshot.
    /// The server builds the scan budget from this instead of a hard-coded cap.
    fn max_invocations(&self) -> u32 {
        1_000
    }

    /// `GET /ready`. False when the embedder's store is down. Default is up.
    fn ready(&self) -> bool {
        true
    }

    #[allow(clippy::type_complexity)]
    fn call<'a>(
        &'a self,
        request: &'a Request,
        checked: &'a CheckedSelection,
        identity: &'a Identity,
        budget: &'a std::sync::Arc<Budget>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = (Response, Vec<Vec<u8>>)> + Send + 'a>>;
}

/// Loopback is the only bind. In-memory idempotency and notify cannot leave the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindMode {
    /// Refuse any address that is not loopback.
    Loopback,
}

pub struct Listen {
    addr: SocketAddr,
    mode: BindMode,
}

impl Listen {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            mode: BindMode::Loopback,
        }
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn mode(&self) -> BindMode {
        self.mode
    }
}

pub struct App<F, A, N> {
    schema: Schema,
    execute: F,
    authenticate: A,
    notifier: N,
    codec: Codec,
    live_posts: Arc<Mutex<HashMap<String, u32>>>,
    stopped: Arc<AtomicBool>,
}

impl<F, A, N> App<F, A, N>
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    pub fn invocation_budget(&self) -> u32 {
        self.execute.max_invocations()
    }

    pub fn new(schema: Schema, execute: F, authenticate: A, notifier: N) -> Self {
        let codec = Codec::new(schema.limits().clone());
        Self {
            schema,
            execute,
            authenticate,
            notifier,
            codec,
            live_posts: Arc::new(Mutex::new(HashMap::new())),
            stopped: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Clone this before moving the app into a router. Store `true` so open live posts end.
    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stopped)
    }
}

pub fn prepare(listen: &Listen) -> anyhow::Result<()> {
    if !listen.addr.ip().is_loopback() {
        anyhow::bail!(
            "refusing non-loopback bind {} while idempotency and notify are in-memory",
            listen.addr
        );
    }
    Ok(())
}

pub fn router<F, A, N>(app: App<F, A, N>) -> Router
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    router_with(app, false)
}

/// `playground` mounts `GET /playground`. It is off unless the embedder asks.
pub fn router_with<F, A, N>(app: App<F, A, N>, playground: bool) -> Router
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let mut router = Router::new()
        .route("/growler", post(handle::<F, A, N>))
        .route("/ready", get(ready::<F, A, N>));
    if playground {
        router = router
            .route("/playground", get(playground_get))
            .route("/playground-client.js", get(playground_client));
    }
    router
        .layer(DefaultBodyLimit::disable())
        .with_state(Arc::new(app))
}

pub async fn serve<F, A, N>(listen: Listen, app: App<F, A, N>) -> anyhow::Result<()>
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let handle = bind(listen, app).await?;
    eprintln!("growler listening http://{}", handle.address());
    let _ = tokio::signal::ctrl_c().await;
    handle.shutdown().await;
    Ok(())
}

/// Stops accept and drops open connections, which cancels live posts.
pub struct ServerHandle {
    addr: SocketAddr,
    shutdown: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    stopped: Arc<AtomicBool>,
}

impl ServerHandle {
    pub fn address(&self) -> SocketAddr {
        self.addr
    }

    pub async fn shutdown(self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
    }
}

pub async fn bind<F, A, N>(listen: Listen, app: App<F, A, N>) -> anyhow::Result<ServerHandle>
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    prepare(&listen)?;
    let listener = tokio::net::TcpListener::bind(listen.addr).await?;
    let bound = listener.local_addr()?;
    let stopped = app.stop_flag();
    let router = router(app);
    let (shutdown, mut flag) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = flag.changed().await;
        });
        if let Err(error) = serve.await {
            eprintln!("growler server stopped: {error}");
        }
    });
    Ok(ServerHandle {
        addr: bound,
        shutdown,
        task,
        stopped,
    })
}

async fn ready<F, A, N>(State(app): State<Arc<App<F, A, N>>>) -> StatusCode
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    if app.execute.ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn playground_get() -> Html<String> {
    Html(playground::page("/growler"))
}

async fn playground_client() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "text/javascript")],
        include_str!("../../../../packages/growler/src/client.js"),
    )
}

async fn handle<F, A, N>(
    State(app): State<Arc<App<F, A, N>>>,
    request: axum::extract::Request,
) -> axum::response::Response
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    let (parts, body) = request.into_parts();
    let started = Instant::now();
    let json = wants_json(&parts.headers);
    if let Err(error) = require_cbor(&parts.headers) {
        return app.reply(
            Response::failure("0", error.code(), error.to_string()),
            started,
            json,
            None,
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE),
        );
    }
    let identity = match app.authenticate.authenticate(&parts.headers) {
        Ok(identity) => identity,
        Err(error) => {
            return app.reply(
                Response::failure("0", error.code(), error.message()),
                started,
                json,
                None,
                None,
            );
        }
    };
    let limit = app.schema.limits().request_bytes;
    let body = match axum::body::to_bytes(body, limit).await {
        Ok(body) => body,
        Err(_) => {
            return app.reply(
                Response::failure("0", ErrorCode::TooLarge, "request is too large"),
                started,
                json,
                None,
                None,
            );
        }
    };
    let body = match decode_body(&parts.headers, &body, limit) {
        Ok(body) => body,
        Err(error) => {
            return app.reply(
                Response::failure("0", error.code(), error.to_string()),
                started,
                json,
                None,
                None,
            );
        }
    };
    app.respond(identity, &parts.headers, &body, started).await
}

impl<F, A, N> App<F, A, N>
where
    F: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    async fn respond(
        self: &Arc<Self>,
        identity: Identity,
        headers: &HeaderMap,
        body: &[u8],
        started: Instant,
    ) -> axum::response::Response {
        let json = wants_json(headers);
        let request = match self.codec.decode_request(body) {
            Ok(request) => request,
            Err(error) => {
                return self.reply(
                    Response::failure("0", error.code(), error.to_string()),
                    started,
                    json,
                    None,
                    None,
                );
            }
        };
        if request.is_introspection() {
            return self.reply(
                Response::introspection(request.id(), &self.schema.print()),
                started,
                json,
                None,
                None,
            );
        }
        let checked = match SelectionChecker::new(&self.schema).check(&request) {
            Ok(checked) => checked,
            Err(error) => {
                return self.reply(
                    Response::failure(request.id(), error.code(), error.to_string()),
                    started,
                    json,
                    None,
                    None,
                );
            }
        };
        if checked.is_live() {
            return self.open_live(identity, request, checked, started);
        }
        let budget = Budget::new(self.execute.max_invocations());
        let call = self.execute.call(&request, &checked, &identity, &budget);
        let (response, _) = match deadline_call(self.execute.deadline(), &budget, call).await {
            Ok(pair) => pair,
            Err(()) => (
                Response::failure(request.id(), ErrorCode::Timeout, "deadline"),
                Vec::new(),
            ),
        };
        self.reply(response, started, json, Some(headers), None)
    }

    fn reply(
        &self,
        response: Response,
        started: Instant,
        json: bool,
        headers: Option<&HeaderMap>,
        status: Option<StatusCode>,
    ) -> axum::response::Response {
        log_response(&response, started);
        let forced = status;
        if json {
            let status = forced.unwrap_or_else(|| http_status(&response));
            let limit = self.schema.limits().response_bytes;
            let bytes = match capped_debug_json(&response, limit) {
                Ok(bytes) => bytes,
                Err(()) => {
                    let failure = Response::failure(
                        response.id(),
                        ErrorCode::TooLarge,
                        "response is too large",
                    );
                    return unary(
                        http_status(&failure),
                        "application/json",
                        too_large_json(failure.id()),
                        None,
                    );
                }
            };
            return unary(status, "application/json", bytes, None);
        }
        let (encoded, encoded_status) = self.encode_parts(&response);
        let status = if encoded_status == StatusCode::PAYLOAD_TOO_LARGE {
            encoded_status
        } else {
            forced.unwrap_or(encoded_status)
        };
        let (bytes, encoding) = match headers {
            Some(headers) => compress_response(headers, encoded),
            None => (encoded, None),
        };
        unary(status, "application/cbor", bytes, encoding)
    }

    fn open_live(
        self: &Arc<Self>,
        identity: Identity,
        request: Request,
        checked: CheckedSelection,
        started: Instant,
    ) -> axum::response::Response {
        let caller = identity
            .caller()
            .map(|caller| caller.id().to_owned())
            .unwrap_or_else(|| "anonymous".to_owned());
        {
            let mut posts = self
                .live_posts
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let total = posts.values().copied().sum::<u32>();
            let count = posts.entry(caller.clone()).or_insert(0);
            if *count >= LIVE_PER_CALLER || total >= LIVE_GLOBAL {
                log_call(
                    request.id(),
                    "error",
                    Some(ErrorCode::RateLimited.as_str()),
                    started,
                );
                let failure =
                    Response::failure(request.id(), ErrorCode::RateLimited, "too many live posts");
                return unary(
                    http_status(&failure),
                    "application/cbor",
                    self.encode(&failure),
                    None,
                );
            }
            *count += 1;
        }
        let lease = LiveLease {
            posts: Arc::clone(&self.live_posts),
            caller: caller.clone(),
        };
        let (tx, rx) = mpsc::channel(8);
        let app = Arc::clone(self);
        let id = request.id().to_owned();
        let budget = Budget::new(self.execute.max_invocations());
        let cancel = Arc::clone(&budget);
        let terminal = Arc::new(Mutex::new(None));
        let terminal_task = Arc::clone(&terminal);
        tokio::spawn(async move {
            let _lease = lease;
            app.stream_live(identity, request, checked, tx, budget, Some(terminal_task))
                .await;
        });
        log_call(&id, "live", None, started);
        axum::response::Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/cbor-seq")
            .header(header::CACHE_CONTROL, "no-cache")
            .header("x-accel-buffering", "no")
            .body(Body::new(ChanBody {
                rx,
                cancel,
                terminal,
                sent_terminal: false,
            }))
            .unwrap_or_else(|_| axum::response::Response::new(Body::empty()))
    }

    pub async fn stream_live(
        &self,
        identity: Identity,
        request: Request,
        checked: CheckedSelection,
        tx: mpsc::Sender<Vec<u8>>,
        budget: std::sync::Arc<Budget>,
        terminal: Option<Arc<Mutex<Option<Vec<u8>>>>>,
    ) {
        let mut seq = 1u64;
        let mut skipped = false;
        loop {
            let before = self.notifier.generation();
            let started = Instant::now();
            if budget.cancelled() || self.stopped.load(Ordering::SeqCst) {
                break;
            }
            let snapshot_budget = budget.fresh();
            let call = self
                .execute
                .call(&request, &checked, &identity, &snapshot_budget);
            let (response, topics) =
                match deadline_call(self.execute.deadline(), &snapshot_budget, call).await {
                    Ok(pair) => pair,
                    Err(()) => {
                        let failure =
                            Response::failure(request.id(), ErrorCode::Timeout, "deadline")
                                .with_seq(seq);
                        log_response(&failure, started);
                        let _ = tx.try_send(self.encode(&failure));
                        break;
                    }
                };
            log_response(&response, started);
            let mut response = response.with_seq(seq);
            let bytes = match self.codec.encode_response(&response) {
                Ok(bytes) => bytes,
                Err(error) => {
                    response =
                        Response::failure(request.id(), error.code(), "response is too large")
                            .with_seq(seq);
                    self.encode(&response)
                }
            };
            let ended = response.status() == Status::Error;
            seq = seq.saturating_add(1);
            if !push_live(
                &tx,
                &terminal,
                bytes,
                &mut skipped,
                self.encode(&Response::failure(
                    request.id(),
                    ErrorCode::Unavailable,
                    "slow client",
                )),
            ) {
                break;
            }
            if ended || topics.is_empty() {
                break;
            }
            let mut subscription = self.notifier.open(&topics);
            if self.notifier.generation() != before {
                continue;
            }
            if !self
                .wait_live(&mut subscription, &budget, &request, &tx)
                .await
            {
                break;
            }
        }
    }

    async fn wait_live(
        &self,
        subscription: &mut Box<dyn crate::exec::LiveWait>,
        budget: &Budget,
        request: &Request,
        tx: &mpsc::Sender<Vec<u8>>,
    ) -> bool {
        let slice = Duration::from_millis(250);
        let mut idle = Duration::ZERO;
        loop {
            if budget.cancelled() || self.stopped.load(Ordering::SeqCst) {
                return false;
            }
            match subscription.wait(slice).await {
                crate::exec::Wait::Notify => return true,
                crate::exec::Wait::Closed => return false,
                crate::exec::Wait::Timeout => {
                    idle += slice;
                    if idle < Duration::from_secs(30) {
                        continue;
                    }
                    idle = Duration::ZERO;
                    let ping = self.codec.encode_value(&WireValue::Map(vec![
                        ("v".into(), WireValue::Int(1)),
                        ("id".into(), WireValue::Text(request.id().to_owned())),
                        ("kind".into(), WireValue::Text("ping".into())),
                    ]));
                    let Ok(ping) = ping else {
                        return false;
                    };
                    if !send_or_drop(tx, ping) {
                        return false;
                    }
                }
            }
        }
    }

    fn encode(&self, response: &Response) -> Vec<u8> {
        self.encode_parts(response).0
    }

    fn encode_parts(&self, response: &Response) -> (Vec<u8>, StatusCode) {
        match self.codec.encode_response(response) {
            Ok(bytes) => (bytes, http_status(response)),
            Err(error) => {
                let failure =
                    Response::failure(response.id(), error.code(), "response is too large");
                let status = http_status(&failure);
                let loose = Codec::new(Limits {
                    response_bytes: usize::MAX,
                    ..self.schema.limits().clone()
                });
                (loose.encode_response(&failure).unwrap_or_default(), status)
            }
        }
    }
}

struct LiveLease {
    posts: Arc<Mutex<HashMap<String, u32>>>,
    caller: String,
}

impl Drop for LiveLease {
    fn drop(&mut self) {
        let mut posts = self
            .posts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(count) = posts.get_mut(&self.caller) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                posts.remove(&self.caller);
            }
        }
    }
}

async fn deadline_call<T>(
    deadline: Duration,
    budget: &Budget,
    call: impl std::future::Future<Output = T>,
) -> Result<T, ()> {
    tokio::pin!(call);
    tokio::select! {
        biased;
        value = &mut call => Ok(value),
        _ = tokio::time::sleep(deadline) => {
            // Set cancel before this function drops `call`, so Flight sees it.
            budget.cancel();
            Err(())
        }
    }
}

fn unary(
    status: StatusCode,
    content_type: &'static str,
    body: Vec<u8>,
    encoding: Option<&'static str>,
) -> axum::response::Response {
    let mut builder = axum::response::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(encoding) = encoding {
        builder = builder.header(header::CONTENT_ENCODING, encoding);
    }
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| axum::response::Response::new(Body::empty()))
}

fn decode_body(
    headers: &HeaderMap,
    body: &[u8],
    limit: usize,
) -> Result<Vec<u8>, crate::wire::WireError> {
    let encoding = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let plain = match encoding {
        "" | "identity" => body.to_vec(),
        "gzip" => inflate_gzip(body, limit)?,
        "zstd" => inflate_zstd(body, limit)?,
        _ => {
            return Err(crate::wire::WireError::envelope(
                ErrorCode::BadRequest,
                "unsupported content encoding",
            ));
        }
    };
    if plain.len() > limit {
        return Err(crate::wire::WireError::envelope(
            ErrorCode::TooLarge,
            "request is too large",
        ));
    }
    Ok(plain)
}

fn inflate_gzip(input: &[u8], limit: usize) -> Result<Vec<u8>, crate::wire::WireError> {
    let mut decoder = flate2::read::GzDecoder::new(input);
    read_capped(&mut decoder, limit)
}

fn inflate_zstd(input: &[u8], limit: usize) -> Result<Vec<u8>, crate::wire::WireError> {
    let mut decoder = zstd::stream::read::Decoder::new(input).map_err(|_| {
        crate::wire::WireError::envelope(ErrorCode::BadRequest, "bad content encoding")
    })?;
    read_capped(&mut decoder, limit)
}

fn read_capped(
    reader: &mut impl std::io::Read,
    limit: usize,
) -> Result<Vec<u8>, crate::wire::WireError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = reader.read(&mut buf).map_err(|_| {
            crate::wire::WireError::envelope(ErrorCode::BadRequest, "bad content encoding")
        })?;
        if read == 0 {
            break;
        }
        if out.len().saturating_add(read) > limit {
            return Err(crate::wire::WireError::envelope(
                ErrorCode::TooLarge,
                "request is too large",
            ));
        }
        out.extend_from_slice(&buf[..read]);
    }
    Ok(out)
}

fn compress_response(headers: &HeaderMap, bytes: Vec<u8>) -> (Vec<u8>, Option<&'static str>) {
    let accept = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if coding_q(accept, "zstd") > 0.0 {
        if let Ok(compressed) = zstd::encode_all(bytes.as_slice(), 0) {
            return (compressed, Some("zstd"));
        }
    }
    if coding_q(accept, "gzip") > 0.0 {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        if encoder.write_all(&bytes).is_ok() {
            if let Ok(compressed) = encoder.finish() {
                return (compressed, Some("gzip"));
            }
        }
    }
    (bytes, None)
}

fn coding_q(header: &str, coding: &str) -> f32 {
    header
        .split(',')
        .filter_map(|item| {
            let mut parts = item.trim().split(';');
            let name = parts.next()?.trim();
            if !name.eq_ignore_ascii_case(coding) {
                return None;
            }
            let q = parts.find_map(|part| {
                let part = part.trim();
                let value = part.strip_prefix("q=")?;
                value.parse::<f32>().ok()
            });
            Some(q.unwrap_or(1.0))
        })
        .fold(0.0, f32::max)
}

fn wants_json(headers: &HeaderMap) -> bool {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if accept.is_empty() || accept == "*/*" {
        return false;
    }
    coding_q(accept, "application/json") > coding_q(accept, "application/cbor")
        && coding_q(accept, "application/json") > 0.0
        && coding_q(accept, "application/cbor") == 0.0
}

fn require_cbor(headers: &HeaderMap) -> Result<(), crate::wire::WireError> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let media = content_type.split(';').next().unwrap_or("").trim();
    if media.eq_ignore_ascii_case("application/cbor") {
        Ok(())
    } else {
        Err(crate::wire::WireError::envelope(
            ErrorCode::BadRequest,
            "content-type must be application/cbor",
        ))
    }
}

fn http_status(response: &Response) -> StatusCode {
    if response.status() != Status::Error {
        return StatusCode::OK;
    }
    let code = response
        .error()
        .map(|error| error.code())
        .unwrap_or(ErrorCode::Internal);
    StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn push_live(
    tx: &mpsc::Sender<Vec<u8>>,
    terminal: &Option<Arc<Mutex<Option<Vec<u8>>>>>,
    bytes: Vec<u8>,
    skipped: &mut bool,
    slow_error: Vec<u8>,
) -> bool {
    match tx.try_send(bytes) {
        Ok(()) => {
            *skipped = false;
            true
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
        Err(mpsc::error::TrySendError::Full(_)) => {
            if *skipped {
                if let Some(slot) = terminal {
                    *slot.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(slow_error);
                }
                return false;
            }
            *skipped = true;
            true
        }
    }
}

fn capped_debug_json(response: &Response, limit: usize) -> Result<Vec<u8>, ()> {
    let mut writer = CappedWriter {
        out: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut writer, &debug_json_value(response)).map_err(|_| ())?;
    Ok(writer.out)
}

fn debug_json_value(response: &Response) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("v".into(), serde_json::json!(1));
    map.insert(
        "id".into(),
        serde_json::Value::String(response.id().to_owned()),
    );
    map.insert(
        "status".into(),
        serde_json::Value::String(response.status().as_str().to_owned()),
    );
    if let Some(seq) = response.seq() {
        map.insert("seq".into(), serde_json::json!(seq));
    }
    if let Some(data) = response.data() {
        map.insert("data".into(), debug_json(data));
    }
    if let Some(error) = response.error() {
        map.insert(
            "error".into(),
            serde_json::json!({
                "code": error.code().as_str(),
                "message": error.message(),
            }),
        );
    }
    serde_json::Value::Object(map)
}

fn too_large_json(id: &str) -> Vec<u8> {
    let id: String = id.chars().take(64).collect();
    serde_json::json!({
        "v": 1,
        "id": id,
        "status": "error",
        "error": { "code": "too_large", "message": "response is too large" }
    })
    .to_string()
    .into_bytes()
}

struct CappedWriter {
    out: Vec<u8>,
    limit: usize,
}

impl std::io::Write for CappedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.out.len().saturating_add(buf.len()) > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "response is too large",
            ));
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `false` only when the client is gone. A full channel drops the ping; the
/// snapshot path owns the slow-client terminal error.
fn send_or_drop(tx: &mpsc::Sender<Vec<u8>>, bytes: Vec<u8>) -> bool {
    match tx.try_send(bytes) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Closed(_)) => false,
        Err(mpsc::error::TrySendError::Full(_)) => true,
    }
}

fn debug_json(value: &WireValue) -> serde_json::Value {
    const SAFE: i64 = 9_007_199_254_740_991;
    match value {
        WireValue::Null => serde_json::Value::Null,
        WireValue::Bool(value) => serde_json::Value::Bool(*value),
        WireValue::Int(value) if (-SAFE..=SAFE).contains(value) => serde_json::json!(value),
        WireValue::Int(value) => serde_json::json!({ "$int": value.to_string() }),
        WireValue::Float(value) => serde_json::json!(value),
        WireValue::Text(value) => serde_json::Value::String(value.clone()),
        WireValue::Bytes(value) => serde_json::json!({ "$bytes": base64url(value) }),
        WireValue::Array(items) => serde_json::Value::Array(items.iter().map(debug_json).collect()),
        WireValue::Map(entries) => {
            let mut map = serde_json::Map::new();
            for (key, value) in entries {
                map.insert(key.clone(), debug_json(value));
            }
            serde_json::Value::Object(map)
        }
    }
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let chunk = u32::from(bytes[index]) << 16
            | u32::from(bytes[index + 1]) << 8
            | u32::from(bytes[index + 2]);
        out.push(TABLE[((chunk >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((chunk >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((chunk >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(chunk & 0x3f) as usize] as char);
        index += 3;
    }
    let rest = bytes.len() - index;
    if rest == 1 {
        let chunk = u32::from(bytes[index]) << 16;
        out.push(TABLE[((chunk >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((chunk >> 12) & 0x3f) as usize] as char);
    } else if rest == 2 {
        let chunk = u32::from(bytes[index]) << 16 | u32::from(bytes[index + 1]) << 8;
        out.push(TABLE[((chunk >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((chunk >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((chunk >> 6) & 0x3f) as usize] as char);
    }
    out
}

fn log_response(response: &Response, started: Instant) {
    let code = response.error().map(|error| error.code().as_str());
    log_call(response.id(), response.status().as_str(), code, started);
    if let Some(data) = response.data() {
        log_slots(response.id(), "", data);
    }
}

fn log_call(id: &str, status: &str, code: Option<&str>, started: Instant) {
    let id = log_token(id);
    let ms = started.elapsed().as_millis();
    match code {
        Some(code) => {
            eprintln!("growler id={id} status={status} code={code} duration_ms={ms}");
        }
        None => eprintln!("growler id={id} status={status} duration_ms={ms}"),
    }
}

fn log_token(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect()
}

fn log_slots(id: &str, path: &str, value: &WireValue) {
    let WireValue::Map(entries) = value else {
        if let WireValue::Array(items) = value {
            for (index, item) in items.iter().enumerate() {
                log_slots(id, &format!("{path}[{index}]"), item);
            }
        }
        return;
    };
    if let Some((_, WireValue::Map(body))) = entries.iter().find(|(key, _)| key == "$error") {
        let code = body
            .iter()
            .find(|(key, _)| key == "code")
            .and_then(|(_, value)| value.as_text())
            .unwrap_or("error");
        let id = log_token(id);
        eprintln!("growler id={id} path={path} code={code}");
        return;
    }
    for (key, value) in entries {
        if key.starts_with('$') {
            continue;
        }
        let next = if path.is_empty() {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        log_slots(id, &next, value);
    }
}

struct ChanBody {
    rx: mpsc::Receiver<Vec<u8>>,
    cancel: std::sync::Arc<Budget>,
    terminal: Arc<Mutex<Option<Vec<u8>>>>,
    sent_terminal: bool,
}

impl Drop for ChanBody {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl HttpBody for ChanBody {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let body = self.get_mut();
        if body.sent_terminal {
            return Poll::Ready(None);
        }
        if let Some(bytes) = body
            .terminal
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            body.sent_terminal = true;
            return Poll::Ready(Some(Ok(Frame::data(axum::body::Bytes::from(bytes)))));
        }
        match body.rx.poll_recv(cx) {
            Poll::Ready(Some(bytes)) => {
                Poll::Ready(Some(Ok(Frame::data(axum::body::Bytes::from(bytes)))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_round_trip_respects_the_cap() {
        let plain = b"growler".to_vec();
        let compressed = {
            use std::io::Write;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(&plain).unwrap();
            encoder.finish().unwrap()
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        let decoded = decode_body(&headers, &compressed, 64).unwrap();
        assert_eq!(decoded, plain);
        assert!(decode_body(&headers, &compressed, 3).is_err());
    }

    #[test]
    fn json_debug_respects_the_response_cap() {
        let response = Response::ok("id", WireValue::Text("x".repeat(80)));
        assert!(capped_debug_json(&response, 32).is_err());
        let bytes = capped_debug_json(&response, 8 * 1024).unwrap();
        assert!(bytes.len() <= 8 * 1024);
        assert!(std::str::from_utf8(&bytes).unwrap().contains('x'));
    }

    #[test]
    fn a_full_live_channel_does_not_end_on_ping() {
        let (tx, _rx) = mpsc::channel(1);
        tx.try_send(vec![1]).unwrap();
        assert!(send_or_drop(&tx, vec![2]));
        drop(_rx);
        assert!(!send_or_drop(&tx, vec![3]));
    }

    #[test]
    fn json_debug_wraps_bytes_and_unsafe_ints() {
        let value = WireValue::Map(vec![
            ("raw".into(), WireValue::Bytes(vec![0xff, 0x00])),
            ("big".into(), WireValue::Int(9_007_199_254_740_992)),
            ("small".into(), WireValue::Int(1)),
        ]);
        let json = debug_json(&value).to_string();
        assert!(json.contains("\"$bytes\":\"_wA\""), "{json}");
        assert!(json.contains("\"$int\":\"9007199254740992\""), "{json}");
        assert!(json.contains("\"small\":1"), "{json}");
    }

    #[test]
    fn loopback_is_the_default() {
        let loopback = Listen::new("127.0.0.1:1".parse().unwrap());
        assert!(prepare(&loopback).is_ok());
        let public = "0.0.0.0:1".parse().unwrap();
        assert!(prepare(&Listen::new(public)).is_err());
    }

    #[test]
    fn bearer_and_cookie_are_hooks() {
        let headers = HeaderMap::new();
        assert!(Bearer::new([("t", "ada")]).authenticate(&headers).is_err());
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer t".parse().unwrap());
        let identity = Bearer::new([("t", "ada")]).authenticate(&headers).unwrap();
        assert_eq!(identity.caller().unwrap().id(), "ada");
        let mut headers = HeaderMap::new();
        headers.insert("origin", "https://app.example".parse().unwrap());
        headers.insert("cookie", "sid=abc".parse().unwrap());
        let identity = CookieOrigin::new("sid", ["https://app.example"], [("abc", "ada")])
            .authenticate(&headers)
            .unwrap();
        assert_eq!(identity.caller().unwrap().id(), "ada");
        headers.insert("origin", "https://evil.example".parse().unwrap());
        assert!(
            CookieOrigin::new("sid", ["https://app.example"], [("abc", "ada")])
                .authenticate(&headers)
                .is_err()
        );
    }

    struct Deny;

    impl Authenticate for Deny {
        fn authenticate(&self, _headers: &HeaderMap) -> Result<Identity, crate::exec::ExecError> {
            Err(crate::exec::ExecError::new(
                ErrorCode::Unauthorized,
                "missing caller",
            ))
        }
    }

    struct Down;

    impl Execute for Down {
        fn ready(&self) -> bool {
            false
        }

        fn call<'a>(
            &'a self,
            request: &'a crate::wire::Request,
            _checked: &'a crate::wire::CheckedSelection,
            _identity: &'a Identity,
            _budget: &'a std::sync::Arc<Budget>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = (Response, Vec<Vec<u8>>)> + Send + 'a>,
        > {
            Box::pin(async move {
                (
                    Response::failure(request.id(), ErrorCode::Internal, "unused"),
                    Vec::new(),
                )
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ready_is_503_when_the_embedder_is_down() {
        let schema =
            crate::schema::Schema::parse("$root { ping() -> bool }\n", &Limits::new()).unwrap();
        let app = App::new(schema, Down, Deny, crate::exec::MemoryNotifier::new());
        let handle = bind(Listen::new("127.0.0.1:0".parse().unwrap()), app)
            .await
            .unwrap();
        let mut stream = std::net::TcpStream::connect(handle.address()).unwrap();
        use std::io::{Read, Write};
        stream
            .write_all(b"GET /ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf);
        assert!(text.contains("503"), "{text}");
        handle.shutdown().await;
    }
}
