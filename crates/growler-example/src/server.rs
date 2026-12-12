use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    http::{header, HeaderMap},
    response::IntoResponse,
    routing::get,
};
use growler::exec::{self, Caller, ErrorCode, Identity};
use growler::server;
use growler::server::{constant_time_eq, App, Authenticate, CLIENT_JS};

use crate::tower::Tower;

/// Loopback HTTP server for the code-first flight board and its browser UI.
///
/// This is a demo. `GET /` and `GET /playground` hand the API key to anyone
/// who can load them, so that the pages work without a login. Do not copy
/// that into an application: a page must get its credentials from the user.
pub struct Server {
    handle: server::Handle,
    background: tokio::task::JoinSet<()>,
}

impl Server {
    /// Bind and start the example on the current Tokio runtime.
    pub async fn bind(addr: SocketAddr, api_key: String) -> anyhow::Result<Self> {
        let tower = Arc::new(Tower::sample());
        let mut server = Self::listen(addr, api_key, &tower).await?;
        let pulse = tower.notifier();
        server.background.spawn(async move {
            loop {
                tokio::time::sleep(desk_pause()).await;
                tower.nudge().await;
            }
        });
        server.background.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                pulse.notify(b"ramp-pulse");
            }
        });
        Ok(server)
    }

    /// Serve the sample data without the demo's random changes or clock ticks.
    pub async fn sample(addr: SocketAddr, api_key: String) -> anyhow::Result<Self> {
        Self::listen(addr, api_key, &Arc::new(Tower::sample())).await
    }

    async fn listen(addr: SocketAddr, api_key: String, tower: &Arc<Tower>) -> anyhow::Result<Self> {
        let page_key = api_key.clone();
        let playground_key = api_key.clone();
        let app = App::new(tower.service()?, ApiKey { key: api_key }, tower.notifier())
            .with_routes(move |router| {
                router
                    .route("/", get(move || async move { tower_page(&page_key) }))
                    .route(
                        "/playground",
                        get(move || async move { playground_page(&playground_key) }),
                    )
                    .route("/playground-client.js", get(client_js))
                    .route("/client.js", get(client_js))
            });
        let handle = growler::server::bind(addr, app).await?;
        Ok(Self {
            handle,
            background: tokio::task::JoinSet::new(),
        })
    }

    /// The bound address, including the selected port when binding port zero.
    pub fn address(&self) -> SocketAddr {
        self.handle.address()
    }

    /// Run the example until Ctrl-C.
    pub async fn serve(addr: SocketAddr, api_key: String) -> anyhow::Result<()> {
        let server = Self::bind(addr, api_key).await?;
        println!("listening http://{}", server.address());
        println!("playground http://{}/playground", server.address());
        let _ = tokio::signal::ctrl_c().await;
        server.shutdown().await
    }

    pub async fn shutdown(self) -> anyhow::Result<()> {
        drop(self.background);
        self.handle.shutdown().await?;
        Ok(())
    }
}

fn desk_pause() -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    Duration::from_millis(4_000 + u64::from(nanos % 9_000))
}

/// One shared key in `x-api-key`. Every holder of the key is the caller `example`.
struct ApiKey {
    key: String,
}

impl Authenticate for ApiKey {
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, exec::Error> {
        match headers
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
        {
            Some(key) if constant_time_eq(key.as_bytes(), self.key.as_bytes()) => {
                Ok(Identity::Caller(Caller::new("example")?))
            }
            _ => Err(exec::Error::new(
                ErrorCode::Unauthorized,
                "missing or wrong x-api-key",
            )),
        }
    }
}

fn playground_page(api_key: &str) -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        growler::server::playground::page_with_header("./growler", "x-api-key", api_key),
    )
}

fn tower_page(api_key: &str) -> impl IntoResponse {
    let key = js_string(api_key);
    let body = include_str!("tower.html").replace("__API_KEY__", &key);
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body)
}

/// A JavaScript string literal that is safe inside a `<script>` element.
fn js_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '<' | '>' | '&' => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

async fn client_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        CLIENT_JS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use growler::schema::Limits;
    use growler::server;
    use growler::wire::selection;
    use growler::wire::{Codec, Value};

    fn app(
        tower: &Tower,
    ) -> Arc<App<impl growler::server::Execute, ApiKey, growler::exec::live::Memory>> {
        Arc::new(
            App::new(
                tower.service().unwrap(),
                ApiKey {
                    key: "example".into(),
                },
                tower.notifier(),
            )
            .with_log(|_| {}),
        )
    }

    fn open(tower: &Tower, id: &str, root: Value) -> server::live::Frames {
        let codec = Codec::new(Limits::new());
        let bytes = codec
            .encode_value(&Value::Map(vec![
                ("v".into(), Value::Int(1)),
                ("id".into(), Value::Text(id.into())),
                ("live".into(), Value::Bool(true)),
                ("$root".into(), root),
            ]))
            .unwrap();
        let request = codec.decode_request(&bytes).unwrap();
        let app = app(tower);
        let checked = selection::Checker::new(app.schema())
            .check(&request)
            .unwrap();
        assert!(checked.is_live());
        let identity = Identity::Caller(Caller::new("example").unwrap());
        app.live(identity, checked).expect("live")
    }

    async fn next(frames: &mut server::live::Frames) -> String {
        let bytes = tokio::time::timeout(Duration::from_secs(5), frames.next())
            .await
            .expect("an item in time")
            .expect("an open stream");
        format!(
            "{:?}",
            Codec::new(Limits::new()).decode_value(&bytes).unwrap()
        )
    }

    #[tokio::test]
    async fn only_a_loopback_address_is_served() {
        assert!(Server::bind("0.0.0.0:0".parse().unwrap(), "example".into())
            .await
            .is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_post_sends_a_second_snapshot_after_notify() {
        let tower = Tower::sample();
        let root = Value::Map(vec![(
            "desk".into(),
            Value::Map(vec![("pulse".into(), Value::Bool(true))]),
        )]);
        let mut frames = open(&tower, "live-1", root);
        let first = next(&mut frames).await;
        assert!(first.contains("(\"pulse\", Int(1))"), "{first}");
        assert!(first.contains("(\"seq\", Int(1))"), "{first}");
        tower.notifier().notify(b"ramp-pulse");
        let second = next(&mut frames).await;
        assert!(second.contains("(\"pulse\", Int(2))"), "{second}");
        assert!(second.contains("(\"seq\", Int(2))"), "{second}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tape_lines_update_on_the_open_post() {
        let tower = Tower::sample();
        let root = Value::Map(vec![(
            "tape".into(),
            Value::Map(vec![(
                "lines".into(),
                Value::Map(vec![
                    (
                        "$slice".into(),
                        Value::Array(vec![Value::Int(0), Value::Int(3)]),
                    ),
                    ("text".into(), Value::Bool(true)),
                ]),
            )]),
        )]);
        let mut frames = open(&tower, "tape-live", root);
        let first = next(&mut frames).await;
        assert!(first.contains("(\"lines\", Array([]))"), "{first}");
        tower.nudge().await;
        let second = next(&mut frames).await;
        assert!(second.contains("(\"text\", Text("), "{second}");
        assert!(second.contains("(\"seq\", Int(2))"), "{second}");
    }

    #[test]
    fn a_key_cannot_break_out_of_the_page_script() {
        assert_eq!(
            js_string("a\"b</script>"),
            "\"a\\\"b\\u003c/script\\u003e\""
        );
    }
}
