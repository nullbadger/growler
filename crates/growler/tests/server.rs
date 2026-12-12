//! The HTTP server, over real sockets.

#![cfg(feature = "server")]

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use growler::exec::idempotency;
use growler::exec::{self, AllowAll, Budget, Caller, Engine, FieldCall, Identity, Output, Resolve};
use growler::schema::{Limits, Schema};
use growler::server;
use growler::server::log;
use growler::server::{bind, App, Bearer, CallFuture, Execute};
use growler::wire::selection;
use growler::wire::{Codec, ErrorCode, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Handler = Arc<dyn Fn(&FieldCall) -> Result<Output, exec::Error> + Send + Sync>;

/// A hand-written resolver. Its futures are `Send`, so the server can run it.
#[derive(Clone)]
struct Api {
    handler: Handler,
    delay: Duration,
    calls: Arc<AtomicU32>,
}

impl Resolve for Api {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        (self.handler)(call)
    }
}

/// The glue an application writes to serve a hand-written resolver.
struct Runner {
    schema: Schema,
    api: Api,
    idempotency: idempotency::Memory,
    config: exec::Config,
}

impl Execute for Runner {
    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn config(&self) -> exec::Config {
        self.config
    }

    fn call<'a>(
        &'a self,
        checked: &'a selection::Checked,
        identity: &'a Identity,
        budget: &'a Arc<Budget>,
    ) -> CallFuture<'a> {
        Box::pin(async move {
            let mut engine = Engine::new(
                self.api.clone(),
                AllowAll,
                self.idempotency.clone(),
                self.config,
            );
            let response = engine.execute(checked, identity, budget).await;
            (response, engine.topics().to_vec())
        })
    }
}

fn runner(
    source: &str,
    handler: impl Fn(&FieldCall) -> Result<Output, exec::Error> + Send + Sync + 'static,
) -> Runner {
    Runner {
        schema: Schema::parse(source, &Limits::new()).expect("schema"),
        api: Api {
            handler: Arc::new(handler),
            delay: Duration::ZERO,
            calls: Arc::new(AtomicU32::new(0)),
        },
        idempotency: idempotency::Memory::default(),
        config: exec::Config::default(),
    }
}

fn ada(_headers: &http::HeaderMap) -> Result<Identity, exec::Error> {
    Ok(Identity::Caller(Caller::new("ada")?))
}

fn nobody(_headers: &http::HeaderMap) -> Result<Identity, exec::Error> {
    Ok(Identity::Anonymous)
}

fn json(source: &str) -> Value {
    fn convert(value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(value) => Value::Int(value.as_i64().unwrap()),
            serde_json::Value::String(value) => Value::Text(value.clone()),
            serde_json::Value::Array(items) => Value::Array(items.iter().map(convert).collect()),
            serde_json::Value::Object(map) => Value::Map(
                map.iter()
                    .map(|(key, value)| (key.clone(), convert(value)))
                    .collect(),
            ),
        }
    }
    convert(&serde_json::from_str(source).expect("json"))
}

fn codec() -> Codec {
    Codec::new(Limits::new())
}

fn envelope(root: &str) -> Vec<u8> {
    codec()
        .encode_value(&json(&format!(r#"{{"v":1,"id":"t","$root":{root}}}"#)))
        .unwrap()
}

fn live_envelope(root: &str) -> Vec<u8> {
    codec()
        .encode_value(&json(&format!(
            r#"{{"v":1,"id":"t","live":true,"$root":{root}}}"#
        )))
        .unwrap()
}

struct Reply {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Reply {
    fn value(&self) -> Value {
        codec()
            .decode_value(&self.body)
            .unwrap_or_else(|error| panic!("{} bytes, not cbor: {error}", self.body.len()))
    }

    fn at(&self, path: &[&str]) -> Value {
        let mut value = self.value();
        for step in path {
            value = value
                .map_get(step)
                .unwrap_or_else(|| panic!("no `{step}` in {value:?}"))
                .clone();
        }
        value
    }

    fn text(&self, path: &[&str]) -> String {
        match self.at(path) {
            Value::Text(text) => text,
            other => panic!("{path:?} is {other:?}"),
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

const CBOR: (&str, &str) = ("content-type", "application/cbor");

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .expect("the server answers")
        .unwrap();
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a response head");
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("a status line");
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Reply {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

async fn post(addr: SocketAddr, headers: &[(&str, &str)], body: &[u8]) -> Reply {
    send(addr, "POST", "/growler", headers, body).await
}

async fn serve<E: Execute>(
    execute: E,
    authenticate: impl growler::server::Authenticate + 'static,
) -> server::Handle {
    let app = App::new(execute, authenticate, exec::live::Memory::new()).with_log(|_| {});
    bind("127.0.0.1:0".parse().unwrap(), app).await.unwrap()
}

fn yes(_call: &FieldCall) -> Result<Output, exec::Error> {
    Ok(Output::Scalar(Value::Bool(true)))
}

/// H4. An anonymous request is refused before its body is looked at, and
/// introspection is not a way around that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anonymous_is_refused_before_the_body_and_before_introspection() {
    let source = "$root { secretAdminPing() -> bool }\n";
    let handle = serve(runner(source, yes), nobody).await;
    let addr = handle.address();
    let call = post(addr, &[CBOR], &envelope(r#"{"secretAdminPing":true}"#)).await;
    assert_eq!(call.status, 401);
    assert_eq!(call.text(&["error", "code"]), "unauthorized");
    let schema = post(addr, &[CBOR], &envelope(r#"{"__schema":true}"#)).await;
    assert_eq!(schema.status, 401);
    assert!(!format!("{:?}", schema.value()).contains("secretAdminPing"));
    // Not 415 and not 400: the body and its type are not inspected.
    let garbage = post(addr, &[("content-type", "text/plain")], &[0xff; 64]).await;
    assert_eq!(garbage.status, 401);
    handle.shutdown().await.unwrap();

    // With anonymous enabled the same requests are answered.
    let mut open = runner(source, yes);
    open.config.allow_anonymous = true;
    let handle = serve(open, nobody).await;
    let schema = post(handle.address(), &[CBOR], &envelope(r#"{"__schema":true}"#)).await;
    assert_eq!(schema.status, 200);
    assert!(schema
        .text(&["data", "__schema"])
        .contains("secretAdminPing"));
    handle.shutdown().await.unwrap();
}

/// H2. A panic is an `internal` slot or an `internal` envelope. The connection is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_is_answered_as_internal() {
    let handle = serve(
        runner("$root { ping() -> bool boom() -> bool }\n", |call| {
            if call.field_name() == "boom" {
                panic!("resolver bug with a secret in the message");
            }
            yes(call)
        }),
        ada,
    )
    .await;
    let reply = post(
        handle.address(),
        &[CBOR],
        &envelope(r#"{"boom":true,"ping":true}"#),
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.text(&["status"]), "partial");
    assert_eq!(
        reply.text(&["data", "$root", "boom", "$error", "code"]),
        "internal"
    );
    assert_eq!(reply.at(&["data", "$root", "ping"]), Value::Bool(true));
    assert!(!format!("{:?}", reply.value()).contains("secret"));
    handle.shutdown().await.unwrap();

    // A panic in the authenticator is a 500 with an envelope, not a dropped connection.
    let handle = serve(
        runner("$root { ping() -> bool }\n", yes),
        |_headers: &http::HeaderMap| -> Result<Identity, exec::Error> {
            panic!("session store bug")
        },
    )
    .await;
    let reply = post(handle.address(), &[CBOR], &envelope(r#"{"ping":true}"#)).await;
    assert_eq!(reply.status, 500);
    assert_eq!(reply.text(&["error", "code"]), "internal");
    assert_eq!(reply.text(&["error", "message"]), "internal");
    // The server is still up.
    let again = post(handle.address(), &[CBOR], &envelope(r#"{"ping":true}"#)).await;
    assert_eq!(again.status, 500);
    handle.shutdown().await.unwrap();
}

/// M5, and the order of the cheap checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_say_how_they_may_be_handled() {
    let handle = serve(
        runner("$root { ping() -> bool }\n", yes),
        Bearer::new([("secret", "ada")]),
    )
    .await;
    let addr = handle.address();
    let auth = ("authorization", "bearer secret");

    let ok = post(addr, &[CBOR, auth], &envelope(r#"{"ping":true}"#)).await;
    assert_eq!(ok.status, 200);
    assert_eq!(ok.header("cache-control"), Some("no-store"));
    assert_eq!(ok.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(ok.header("vary"), Some("accept, accept-encoding"));
    assert_eq!(ok.header("content-type"), Some("application/cbor"));

    let denied = post(addr, &[CBOR], &envelope(r#"{"ping":true}"#)).await;
    assert_eq!(denied.status, 401);
    assert_eq!(denied.header("www-authenticate"), Some("Bearer"));
    assert_eq!(denied.header("cache-control"), Some("no-store"));

    // The content type is checked once the caller is known.
    let wrong_type = post(addr, &[("content-type", "text/plain"), auth], b"{}").await;
    assert_eq!(wrong_type.status, 415);
    let wrong_type = post(addr, &[("content-type", "text/plain")], b"{}").await;
    assert_eq!(wrong_type.status, 401);

    // An envelope message does not repeat its code.
    let bad = post(addr, &[CBOR, auth], &[0xff]).await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.text(&["error", "code"]), "bad_request");
    assert!(!bad.text(&["error", "message"]).contains("bad_request"));

    let get = send(addr, "GET", "/growler", &[auth], b"").await;
    assert_eq!(get.status, 405);
    let ready = send(addr, "GET", "/ready", &[], b"").await;
    assert_eq!(ready.status, 200);
    handle.shutdown().await.unwrap();
}

/// A refusal reaches the client even while the client is still sending.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_is_not_lost_to_an_unread_body() {
    let handle = serve(
        runner("$root { ping() -> bool }\n", yes),
        Bearer::new([("secret", "ada")]),
    )
    .await;
    let addr = handle.address();
    // Over the request limit: the answer is 413, not a reset connection. The
    // server takes one more limit's worth of the excess off the socket.
    let auth = ("authorization", "Bearer secret");
    let large = post(addr, &[CBOR, auth], &vec![0u8; 320 * 1024]).await;
    assert_eq!(large.status, 413);
    assert_eq!(large.text(&["error", "code"]), "too_large");
    // Unauthenticated with a body that arrives late: still a 401 with its envelope.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let body = envelope(r#"{"ping":true}"#);
    let head = format!(
        "POST /growler HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/cbor\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    stream.write_all(&body).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    assert!(
        raw.starts_with(b"HTTP/1.1 401"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
    // A client that asks before sending is answered at once, and is not asked for the body.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = "POST /growler HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/cbor\r\nContent-Length: 64\r\nExpect: 100-continue\r\n\r\n";
    let started = std::time::Instant::now();
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw))
        .await
        .expect("an answer without the body")
        .unwrap();
    assert!(
        raw.starts_with(b"HTTP/1.1 401"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    handle.shutdown().await.unwrap();
}

/// B3. A client that leaves while its keyed write is in flight has the call
/// dropped. Its retry does not run the write a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_leaves_mid_write_does_not_get_a_second_write() {
    let mut execute = runner("$root { charge(cents: int) -> int @mutate }\n", |_call| {
        Ok(Output::Scalar(Value::Int(1)))
    });
    // Long enough that the write is still running when the client is gone.
    execute.api.delay = Duration::from_secs(3);
    let started = Arc::clone(&execute.api.calls);
    let handle = serve(execute, ada).await;
    let addr = handle.address();
    let body = codec()
        .encode_value(&json(
            r#"{"v":1,"id":"t","idempotency":"pay-1","$root":{"charge":{"$args":{"cents":500}}}}"#,
        ))
        .unwrap();
    {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let head = format!(
            "POST /growler HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/cbor\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        // The write has started. The client gives up and closes the connection.
        while started.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    // While the server still holds the call, the key is in flight: 409.
    let mut retry = post(addr, &[CBOR], &body).await;
    for _ in 0..200 {
        if retry.status != 409 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        retry = post(addr, &[CBOR], &body).await;
    }
    assert_eq!(retry.status, 200);
    assert_eq!(retry.text(&["status"]), "partial");
    assert_eq!(
        retry.text(&["data", "$root", "charge", "$error", "code"]),
        "conflict"
    );
    assert_eq!(started.load(Ordering::SeqCst), 1);
    handle.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bodies_are_inflated_and_compressed_on_request() {
    let handle = serve(
        runner("$root { text() -> string }\n", |_call| {
            Ok(Output::Scalar(Value::Text("growl ".repeat(200))))
        }),
        ada,
    )
    .await;
    let addr = handle.address();
    let plain = envelope(r#"{"text":true}"#);
    let zipped = {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&plain).unwrap();
        encoder.finish().unwrap()
    };
    let reply = post(
        addr,
        &[
            CBOR,
            ("content-encoding", "gzip"),
            ("accept-encoding", "gzip"),
        ],
        &zipped,
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-encoding"), Some("gzip"));
    let mut inflated = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(reply.body.as_slice()),
        &mut inflated,
    )
    .unwrap();
    assert!(inflated.len() > reply.body.len());
    let value = codec().decode_value(&inflated).unwrap();
    assert!(format!("{value:?}").contains("growl growl"));

    let squeezed = zstd::encode_all(plain.as_slice(), 0).unwrap();
    let reply = post(
        addr,
        &[
            CBOR,
            ("content-encoding", "zstd"),
            ("accept-encoding", "zstd"),
        ],
        &squeezed,
    )
    .await;
    assert_eq!(reply.header("content-encoding"), Some("zstd"));
    let inflated = zstd::decode_all(reply.body.as_slice()).unwrap();
    assert!(format!("{:?}", codec().decode_value(&inflated).unwrap()).contains("growl growl"));

    // A bomb is cut off at the request limit.
    let bomb = {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(&vec![0u8; 8 * 1024 * 1024]).unwrap();
        encoder.finish().unwrap()
    };
    let reply = post(addr, &[CBOR, ("content-encoding", "gzip")], &bomb).await;
    assert_eq!(reply.status, 413);

    // JSON is a debug view of the same response.
    let reply = post(addr, &[CBOR, ("accept", "application/json")], &plain).await;
    assert_eq!(reply.header("content-type"), Some("application/json"));
    let debug: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(debug["status"], "ok");
    handle.shutdown().await.unwrap();
}

fn describe(entry: &log::Entry<'_>) -> String {
    let slots = entry
        .slots
        .iter()
        .map(|slot| format!("{}={}", slot.path, slot.code))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "id={} caller={:?} status={} code={:?} live={} errors={} [{slots}]",
        entry.id,
        entry.caller,
        entry.status.as_str(),
        entry.code.map(ErrorCode::as_str),
        entry.live,
        entry.slot_errors,
    )
}

/// M3. The log hook gets the path and code of every slot error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slot_error_paths_reach_the_log() {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let execute = runner(
        "object Item { id: int @key name: string }\n$root { item() -> Item ping() -> bool }\n",
        |call| match call.field_name() {
            "item" => Ok(Output::Object {
                key: Some(Value::Int(1)),
                filled: vec![(
                    "name".into(),
                    Output::Error(exec::Error::new(ErrorCode::Forbidden, "hidden detail")),
                )],
            }),
            _ => yes(call),
        },
    );
    let app = App::new(execute, ada, exec::live::Memory::new())
        .with_log(move |entry| sink.lock().unwrap().push(describe(entry)));
    let handle = bind("127.0.0.1:0".parse().unwrap(), app).await.unwrap();
    let reply = post(
        handle.address(),
        &[CBOR],
        &envelope(r#"{"item":{"name":true},"ping":true,"nope":true}"#),
    )
    .await;
    assert_eq!(reply.status, 200);
    let denied = post(handle.address(), &[("content-type", "text/plain")], b"x").await;
    assert_eq!(denied.status, 415);
    handle.shutdown().await.unwrap();
    let lines = lines.lock().unwrap().clone();
    assert_eq!(
        lines,
        [
            "id=t caller=Some(\"ada\") status=partial code=None live=false errors=2 [$root.item.name=forbidden,$root.nope=bad_selection]",
            "id=0 caller=Some(\"ada\") status=error code=Some(\"bad_request\") live=false errors=0 []",
        ]
    );
}

/// One item of an `application/cbor-seq` body, read off a chunked HTTP/1.1 response.
struct LiveStream {
    stream: tokio::net::TcpStream,
    raw: Vec<u8>,
    body: Vec<u8>,
    status: u16,
}

impl LiveStream {
    async fn open(addr: SocketAddr, headers: &[(&str, &str)], body: &[u8]) -> Self {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut head = format!(
            "POST /growler HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body).await.unwrap();
        let mut raw = Vec::new();
        let split = loop {
            if let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                break split;
            }
            let mut chunk = [0u8; 4096];
            let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
                .await
                .expect("a response head")
                .unwrap();
            assert!(read > 0, "connection closed before the head");
            raw.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("a status line");
        assert!(
            status != 200 || head.to_ascii_lowercase().contains("application/cbor-seq"),
            "{head}"
        );
        Self {
            stream,
            raw: raw[split + 4..].to_vec(),
            body: Vec::new(),
            status,
        }
    }

    /// Move complete chunks from `raw` to `body`. True at the final chunk.
    fn unchunk(&mut self) -> bool {
        loop {
            let Some(line) = self.raw.windows(2).position(|window| window == b"\r\n") else {
                return false;
            };
            let size = usize::from_str_radix(String::from_utf8_lossy(&self.raw[..line]).trim(), 16)
                .expect("a chunk size");
            if size == 0 {
                return true;
            }
            if self.raw.len() < line + 2 + size + 2 {
                return false;
            }
            self.body
                .extend_from_slice(&self.raw[line + 2..line + 2 + size]);
            self.raw.drain(..line + 2 + size + 2);
        }
    }

    /// The next item, or `None` when the stream ended or nothing came within `wait`.
    async fn next(&mut self, wait: Duration) -> Option<Value> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let ended = self.unchunk();
            if !self.body.is_empty() {
                if let Ok((value, used)) = codec().decode_one(&self.body) {
                    self.body.drain(..used);
                    return Some(value);
                }
            }
            if ended {
                return None;
            }
            let mut chunk = [0u8; 4096];
            match tokio::time::timeout_at(deadline, self.stream.read(&mut chunk)).await {
                Ok(Ok(read)) if read > 0 => self.raw.extend_from_slice(&chunk[..read]),
                _ => return None,
            }
        }
    }
}

fn int(value: &Value, key: &str) -> Option<i64> {
    value.map_get(key).and_then(Value::as_int)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .map_get(key)
        .and_then(Value::as_text)
        .map(str::to_owned)
}

fn counter(
    runs: &Arc<AtomicU32>,
) -> impl Fn(&FieldCall) -> Result<Output, exec::Error> + Send + Sync {
    let runs = Arc::clone(runs);
    move |call: &FieldCall| {
        call.ctx().watch(b"mine");
        Ok(Output::Scalar(Value::Int(i64::from(
            runs.fetch_add(1, Ordering::SeqCst) + 1,
        ))))
    }
}

/// H3. A notify for a topic this call does not watch does not re-execute it.
/// M2. `seq` counts up by one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_call_follows_its_own_topics_only() {
    let runs = Arc::new(AtomicU32::new(0));
    let mut execute = runner("$root { count() -> int }\n", counter(&runs));
    // Slow enough that a notify lands while every snapshot executes.
    execute.api.delay = Duration::from_millis(20);
    let notifier = exec::live::Memory::new();
    let app = App::new(execute, ada, notifier.clone()).with_log(|_| {});
    let handle = bind("127.0.0.1:0".parse().unwrap(), app).await.unwrap();
    let noise = {
        let notifier = notifier.clone();
        tokio::spawn(async move {
            loop {
                notifier.notify(b"other");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
    };
    let mut live = LiveStream::open(
        handle.address(),
        &[CBOR],
        &live_envelope(r#"{"count":true}"#),
    )
    .await;
    assert_eq!(live.status, 200);
    // The topics of a call are not known while its first snapshot runs, so a
    // notify in that time runs it once more. That is all the busy bus can do.
    let mut seq = 0;
    while let Some(item) = live.next(Duration::from_millis(400)).await {
        seq += 1;
        assert_eq!(int(&item, "seq"), Some(seq));
    }
    assert!((1..=2).contains(&seq), "{seq} snapshots at the start");
    // Hundreds of notifies on another topic, and not one more snapshot.
    let settled = runs.load(Ordering::SeqCst);
    assert!(live.next(Duration::from_millis(400)).await.is_none());
    assert_eq!(runs.load(Ordering::SeqCst), settled);
    // One notify on its own topic is one snapshot, although the bus stays busy.
    for _ in 0..3 {
        notifier.notify(b"mine");
        seq += 1;
        let item = live.next(Duration::from_secs(5)).await.expect("a snapshot");
        assert_eq!(int(&item, "seq"), Some(seq));
        assert_eq!(text(&item, "status").as_deref(), Some("ok"));
        assert!(live.next(Duration::from_millis(100)).await.is_none());
    }
    assert_eq!(runs.load(Ordering::SeqCst), settled + 3);
    noise.abort();
    // Shutdown ends the stream with a last item that says why.
    let shutdown = tokio::spawn(handle.shutdown());
    let last = live
        .next(Duration::from_secs(5))
        .await
        .expect("a last item");
    assert_eq!(text(&last, "status").as_deref(), Some("error"));
    assert_eq!(int(&last, "seq"), Some(seq + 1));
    let code = last.map_get("error").and_then(|error| text(error, "code"));
    assert_eq!(code.as_deref(), Some("unavailable"));
    assert!(live.next(Duration::from_secs(5)).await.is_none());
    shutdown.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_limits_and_the_ping_interval_are_configurable() {
    let runs = Arc::new(AtomicU32::new(0));
    let app = App::new(
        runner("$root { count() -> int }\n", counter(&runs)),
        ada,
        exec::live::Memory::new(),
    )
    .with_log(|_| {})
    .with_live_limits(server::live::Limits {
        per_caller: 1,
        ping: Duration::from_millis(50),
        ..server::live::Limits::default()
    });
    let handle = bind("127.0.0.1:0".parse().unwrap(), app).await.unwrap();
    let body = live_envelope(r#"{"count":true}"#);
    let mut first = LiveStream::open(handle.address(), &[CBOR], &body).await;
    assert_eq!(
        int(&first.next(Duration::from_secs(5)).await.unwrap(), "seq"),
        Some(1)
    );
    let ping = first.next(Duration::from_secs(5)).await.expect("a ping");
    assert_eq!(text(&ping, "kind").as_deref(), Some("ping"));
    // The second live POST of the same caller is over the cap.
    let refused = post(handle.address(), &[CBOR], &body).await;
    assert_eq!(refused.status, 429);
    assert_eq!(refused.text(&["error", "code"]), "rate_limited");
    // Closing the first one frees the slot.
    drop(first);
    let mut reopened = None;
    for _ in 0..50 {
        let stream = LiveStream::open(handle.address(), &[CBOR], &body).await;
        if stream.status == 200 {
            reopened = Some(stream);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(reopened.is_some(), "the slot was not freed");
    handle.shutdown().await.unwrap();
}

/// A live call can be read without HTTP.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_call_can_be_read_without_http() {
    let runs = Arc::new(AtomicU32::new(0));
    let notifier = exec::live::Memory::new();
    let app = Arc::new(
        App::new(
            runner("$root { count() -> int }\n", counter(&runs)),
            ada,
            notifier.clone(),
        )
        .with_log(|_| {}),
    );
    let request = codec()
        .decode_request(&live_envelope(r#"{"count":true}"#))
        .unwrap();
    let checked = selection::Checker::new(app.schema())
        .check(&request)
        .unwrap();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let mut frames = app.live(identity, checked).expect("live");
    let first = codec().decode_value(&frames.next().await.unwrap()).unwrap();
    assert_eq!(int(&first, "seq"), Some(1));
    notifier.notify(b"mine");
    let second = codec().decode_value(&frames.next().await.unwrap()).unwrap();
    assert_eq!(int(&second, "seq"), Some(2));
    assert_eq!(
        second
            .map_get("data")
            .and_then(|data| data.map_get("$root"))
            .and_then(|root| int(root, "count")),
        Some(2)
    );
    // A panic in a snapshot ends the stream with an item, not silence.
    drop(frames);
    let app = Arc::new(
        App::new(
            runner("$root { count() -> int }\n", |call: &FieldCall| {
                call.ctx().watch(b"mine");
                panic!("snapshot bug")
            }),
            ada,
            exec::live::Memory::new(),
        )
        .with_log(|_| {}),
    );
    let request = codec()
        .decode_request(&live_envelope(r#"{"count":true}"#))
        .unwrap();
    let checked = selection::Checker::new(app.schema())
        .check(&request)
        .unwrap();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let mut frames = app.live(identity, checked).expect("live");
    let only = codec().decode_value(&frames.next().await.unwrap()).unwrap();
    // The resolver panic is a slot, and a live call that watched nothing cannot continue.
    assert_eq!(text(&only, "status").as_deref(), Some("error"));
    assert!(frames.next().await.is_none());
}

#[cfg(feature = "macros")]
mod code_first {
    use super::*;
    use growler::server::Service;
    use growler::{object, Ctx, GrowlType};

    struct Greeting(String);

    #[derive(GrowlType)]
    #[growl(object)]
    struct Root;

    #[object(root)]
    impl Root {
        #[growl(mutate)]
        async fn save(&self, _ctx: &Ctx<'_>) -> bool {
            true
        }

        async fn hello(&self, ctx: &Ctx<'_>, name: String) -> Result<String, exec::Error> {
            let greeting = ctx.data::<Greeting>()?;
            Ok(format!(
                "{}, {name}! You are {}.",
                greeting.0,
                ctx.caller_id()
            ))
        }
    }

    #[tokio::test]
    async fn a_registered_service_uses_its_supplied_store() {
        struct Busy;
        impl idempotency::Store for Busy {
            fn claim(&self, _: &idempotency::Key) -> idempotency::Lookup {
                idempotency::Lookup::Unavailable
            }
        }
        let service = Service::registered(&Limits::new())
            .unwrap()
            .with_store(Busy)
            .with_authorizer(AllowAll);
        let req = growler::wire::Request::from_value(json(
            r#"{"v":1,"id":"s","idempotency":"k","$root":{"save":true}}"#,
        ))
        .unwrap();
        let checked = selection::Checker::new(service.schema())
            .check(&req)
            .unwrap();
        let caller = Identity::Caller(Caller::new("ada").unwrap());
        let (response, _) = service.call(&checked, &caller, &Budget::new(1)).await;
        assert_eq!(response.error().unwrap().code(), ErrorCode::Unavailable);
    }

    /// The whole of serving a code-first API: a service, an authenticator, a notifier.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_service_serves_the_registered_api() {
        let service = Service::registered(&Limits::new())
            .unwrap()
            .with_data(Arc::new(Greeting("Hello".into())));
        let handle = serve(service, Bearer::new([("secret", "ada")])).await;
        let reply = post(
            handle.address(),
            &[CBOR, ("authorization", "Bearer secret")],
            &envelope(r#"{"hello":{"$args":{"name":"Grace"}}}"#),
        )
        .await;
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.text(&["data", "$root", "hello"]),
            "Hello, Grace! You are ada."
        );
        handle.shutdown().await.unwrap();
    }
}
