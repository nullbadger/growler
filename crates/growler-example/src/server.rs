use std::{net::SocketAddr, sync::Arc};

use axum::{
    http::{header, HeaderMap},
    response::IntoResponse,
};
use growler::exec::{Caller, ErrorCode, ExecError, Identity};
use growler::server::{App, Execute, Listen};

use crate::tower::Tower;

struct Runner(Arc<Tower>);

impl Execute for Runner {
    fn max_invocations(&self) -> u32 {
        self.0.max_invocations()
    }

    fn call<'a>(
        &'a self,
        request: &'a growler::wire::Request,
        checked: &'a growler::wire::CheckedSelection,
        identity: &'a Identity,
        budget: &'a std::sync::Arc<growler::exec::Budget>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = (growler::wire::Response, Vec<Vec<u8>>)> + Send + 'a>,
    > {
        Box::pin(self.0.run(request, checked, identity, budget))
    }
}

/// Loopback HTTP server for the code-first flight board and its browser UI.
pub struct Server {
    addr: SocketAddr,
    shutdown: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Server {
    /// Bind and start the example on the current Tokio runtime.
    pub async fn bind(addr: SocketAddr, api_key: String) -> anyhow::Result<Self> {
        let listen = Listen::new(addr);
        growler::server::prepare(&listen)?;
        let listener = tokio::net::TcpListener::bind(listen.addr()).await?;
        let bound = listener.local_addr()?;
        let store = Arc::new(Tower::sample());
        let jitter = Arc::clone(&store);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(desk_pause()).await;
                jitter.nudge().await;
            }
        });
        let notifier = store.notifier();
        let ticking = notifier.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                interval.tick().await;
                ticking.notify(b"ramp-pulse");
            }
        });
        let page_key = api_key.clone();
        let playground_key = api_key.clone();
        let protocol = App::new(
            store.schema().clone(),
            Runner(store),
            ApiKey { key: api_key },
            notifier,
        );
        let stopped = protocol.stop_flag();
        let router = growler::server::router_with(protocol, false)
            .route(
                "/playground",
                axum::routing::get(move || {
                    let playground_key = playground_key.clone();
                    async move { playground_page(&playground_key) }
                }),
            )
            .route("/playground-client.js", axum::routing::get(client_js))
            .route("/client.js", axum::routing::get(client_js))
            .route(
                "/",
                axum::routing::get(move || {
                    let page_key = page_key.clone();
                    async move { tower_page(&page_key) }
                }),
            );
        let (shutdown, mut flag) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = flag.changed().await;
            });
            if let Err(error) = serve.await {
                eprintln!("server stopped: {error}");
            }
        });
        Ok(Self {
            addr: bound,
            shutdown,
            task,
            stopped,
        })
    }

    /// The bound address, including the selected port when binding port zero.
    pub fn address(&self) -> SocketAddr {
        self.addr
    }

    /// Run the example until the owning runtime stops.
    pub async fn serve(addr: SocketAddr, api_key: String) -> anyhow::Result<()> {
        let server = Self::bind(addr, api_key).await?;
        println!("listening http://{}", server.address());
        println!("playground http://{}/playground", server.address());
        let _ = tokio::signal::ctrl_c().await;
        server.shutdown().await;
        Ok(())
    }

    pub async fn shutdown(self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
    }
}

fn desk_pause() -> std::time::Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    std::time::Duration::from_millis(4_000 + u64::from(nanos % 9_000))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    let len = left.len().max(right.len());
    for index in 0..len {
        let l = left.get(index).copied().unwrap_or(0);
        let r = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(l ^ r);
    }
    diff == 0
}

struct ApiKey {
    key: String,
}

impl growler::server::Authenticate for ApiKey {
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, ExecError> {
        match headers
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
        {
            Some(key) if constant_time_eq(key.as_bytes(), self.key.as_bytes()) => {
                Ok(Identity::Caller(Caller::new("example")?))
            }
            _ => Err(ExecError::new(
                ErrorCode::Unauthorized,
                "missing or wrong x-api-key",
            )),
        }
    }
}

fn playground_page(api_key: &str) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        growler::server::playground_page_with_key("/growler", api_key),
    )
}

fn tower_page(api_key: &str) -> impl IntoResponse {
    let key = js_string(api_key);
    let body = include_str!("tower.html").replace("__API_KEY__", &key);
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body)
}

fn js_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

async fn client_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript")],
        include_str!("../../../packages/growler/src/client.js"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use growler::schema::Limits;
    use growler::wire::{Codec, SelectionChecker, WireValue};
    use tokio::sync::mpsc;

    #[test]
    fn memory_stores_refuse_a_public_bind() {
        let public = Listen::new("0.0.0.0:7878".parse().unwrap());
        assert!(growler::server::prepare(&public).is_err());
        assert!(growler::server::prepare(&Listen::new("127.0.0.1:7878".parse().unwrap())).is_ok());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_post_sends_a_second_snapshot_after_notify() {
        let store = Arc::new(Tower::sample());
        let codec = Codec::new(Limits::new());
        let request_value = WireValue::Map(vec![
            ("v".into(), WireValue::Int(1)),
            ("id".into(), WireValue::Text("live-1".into())),
            ("live".into(), WireValue::Bool(true)),
            (
                "$root".into(),
                WireValue::Map(vec![(
                    "desk".into(),
                    WireValue::Map(vec![("pulse".into(), WireValue::Bool(true))]),
                )]),
            ),
        ]);
        let bytes = codec.encode_value(&request_value).unwrap();
        let request = codec.decode_request(&bytes).unwrap();
        let checked = SelectionChecker::new(store.schema())
            .check(&request)
            .unwrap();
        assert!(checked.is_live());
        let app = App::new(
            store.schema().clone(),
            Runner(Arc::clone(&store)),
            ApiKey {
                key: "example".into(),
            },
            store.notifier(),
        );
        let identity = Identity::Caller(Caller::new("example").unwrap());
        let budget = growler::exec::Budget::new(app.invocation_budget());
        let (tx, mut rx) = mpsc::channel(4);
        tokio::spawn(async move {
            app.stream_live(identity, request, checked, tx, budget, None)
                .await;
        });
        let first = rx.recv().await.expect("first snapshot");
        let (first_value, _) = codec.decode_one(&first).unwrap();
        let rendered = format!("{first_value:?}");
        assert!(
            rendered.contains("pulse") || rendered.contains("Int(1)"),
            "{rendered}"
        );
        assert!(rendered.contains("seq"), "{rendered}");
        store.notifier().notify(b"ramp-pulse");
        let second = rx
            .recv()
            .await
            .unwrap_or_else(|| panic!("second snapshot missing after {rendered}"));
        let (second_value, _) = codec.decode_one(&second).unwrap();
        let rendered = format!("{second_value:?}");
        assert!(rendered.contains("Int(2)"), "{rendered}");
        drop(rx);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tape_lines_update_on_the_open_post() {
        let store = Arc::new(crate::tower::Tower::sample());
        let codec = Codec::new(Limits::new());
        let request_value = WireValue::Map(vec![
            ("v".into(), WireValue::Int(1)),
            ("id".into(), WireValue::Text("tape-live".into())),
            ("live".into(), WireValue::Bool(true)),
            (
                "$root".into(),
                WireValue::Map(vec![(
                    "tape".into(),
                    WireValue::Map(vec![(
                        "lines".into(),
                        WireValue::Map(vec![
                            (
                                "$slice".into(),
                                WireValue::Array(vec![WireValue::Int(0), WireValue::Int(3)]),
                            ),
                            ("text".into(), WireValue::Bool(true)),
                        ]),
                    )]),
                )]),
            ),
        ]);
        let bytes = codec.encode_value(&request_value).unwrap();
        let request = codec.decode_request(&bytes).unwrap();
        let checked = SelectionChecker::new(store.schema())
            .check(&request)
            .unwrap();
        assert!(checked.is_live());
        let app = App::new(
            store.schema().clone(),
            Runner(Arc::clone(&store)),
            ApiKey {
                key: "example".into(),
            },
            store.notifier(),
        );
        let identity = Identity::Caller(Caller::new("example").unwrap());
        let budget = growler::exec::Budget::new(app.invocation_budget());
        let (tx, mut rx) = mpsc::channel(4);
        let nudged = Arc::clone(&store);
        tokio::spawn(async move {
            app.stream_live(identity, request, checked, tx, budget, None)
                .await;
        });
        let first = rx.recv().await.expect("first tape snapshot");
        let (first_value, _) = codec.decode_one(&first).unwrap();
        let rendered = format!("{first_value:?}");
        assert!(rendered.contains("lines"), "{rendered}");
        assert!(rendered.contains("seq"), "{rendered}");
        nudged.nudge().await;
        let second = rx
            .recv()
            .await
            .unwrap_or_else(|| panic!("tape did not update after {rendered}"));
        let (second_value, _) = codec.decode_one(&second).unwrap();
        let rendered = format!("{second_value:?}");
        assert!(
            rendered.contains("delayed")
                || rendered.contains("wind")
                || rendered.contains("ft")
                || rendered.contains("Text("),
            "{rendered}"
        );
        drop(rx);
    }
}
