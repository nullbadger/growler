use std::{path::Path, process::Command, time::Duration};

use growler::{wire::Codec, Limits, WireValue};
use growler_example::Server;

struct Client {
    http: reqwest::Client,
    url: String,
    codec: Codec,
}

impl Client {
    fn new(url: String) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            url,
            codec: Codec::new(Limits::new()),
        }
    }

    async fn call(&self, request: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/requests/tower")
            .join(request);
        let source = std::fs::read_to_string(&path).unwrap();
        let value = json_to_wire(&serde_json::from_str(&source).unwrap());
        let bytes = self.codec.encode_value(&value).unwrap();
        let response = self
            .http
            .post(format!("{}/growler", self.url))
            .header("content-type", "application/cbor")
            .header("x-api-key", "example")
            .body(bytes)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        render(&self.codec.decode_value(&response).unwrap())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_first_tower_over_http() {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), "example".into())
        .await
        .unwrap();
    let url = format!("http://{}", server.address());
    let client = Client::new(url.clone());

    let board = client.call("board.json").await;
    for expected in [
        "UA100", "A12", "fog", "A320", "35000", "41.5", "Denver", "snow", "weather",
    ] {
        assert!(board.contains(expected), "{expected}: {board}");
    }

    let flight = client.call("flight.json").await;
    for expected in [
        "UA100",
        "bytes(9)",
        "forbidden",
        "Ada Lovelace",
        "hold",
        "out_of_range",
        "partial",
    ] {
        assert!(flight.contains(expected), "{expected}: {flight}");
    }

    let crew = client.call("crew.json").await;
    for expected in ["Grace Hopper", "Katherine Johnson", "not_found"] {
        assert!(crew.contains(expected), "{expected}: {crew}");
    }

    let aliases = client.call("aliases.json").await;
    for expected in ["UA100", "not_found", "partial"] {
        assert!(aliases.contains(expected), "{expected}: {aliases}");
    }

    let search = client.call("search.json").await;
    for expected in ["UA100", "UA400", "UA500"] {
        assert!(search.contains(expected), "{expected}: {search}");
    }

    let types = client.call("types.json").await;
    for expected in ["A320", "186", "E175"] {
        assert!(types.contains(expected), "{expected}: {types}");
    }

    let lookup = client.call("lookup.json").await;
    for expected in ["Denver", "snow", "UA500"] {
        assert!(lookup.contains(expected), "{expected}: {lookup}");
    }

    let node = Command::new("node")
        .arg("packages/growler/call-tower.mjs")
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .env("GROWLER_URL", format!("{url}/growler"))
        .output()
        .expect("node client");
    assert!(
        node.status.success(),
        "node client failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&node.stdout),
        String::from_utf8_lossy(&node.stderr)
    );
    assert!(String::from_utf8_lossy(&node.stdout).contains("UA100"));

    let delayed = client.call("delay.json").await;
    assert!(delayed.contains("slipped: 15"), "{delayed}");
    assert!(delayed.contains("1700006300000"), "{delayed}");
    assert!(delayed.contains("flow"), "{delayed}");
    let replayed = client.call("delay.json").await;
    assert!(replayed.contains("slipped: 15"), "{replayed}");
    assert!(replayed.contains("1700006300000"), "{replayed}");
    assert!(!replayed.contains("slipped: 30"), "{replayed}");
    assert!(!replayed.contains("1700007200000"), "{replayed}");

    let assigned = client.call("assign.json").await;
    assert!(assigned.contains("A14"), "{assigned}");
    assert!(assigned.contains("UA100"), "{assigned}");

    let missing = reqwest::Client::new()
        .post(format!("{url}/growler"))
        .header("content-type", "application/cbor")
        .body(vec![0xa0])
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);
    let missing_body = missing.bytes().await.unwrap();
    let missing_value = client.codec.decode_value(&missing_body).unwrap();
    assert!(
        format!("{missing_value:?}").contains("unauthorized"),
        "{missing_value:?}"
    );
    let bad = reqwest::Client::new()
        .post(format!("{url}/growler"))
        .header("content-type", "application/cbor")
        .header("x-api-key", "example")
        .body(vec![0xff])
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let bad_body = bad.bytes().await.unwrap();
    let bad_value = client.codec.decode_value(&bad_body).unwrap();
    assert!(
        format!("{bad_value:?}").contains("bad_request"),
        "{bad_value:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn live_posts_do_not_stall_a_unary_call() {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), "example".into())
        .await
        .unwrap();
    let base = format!("http://{}", server.address());
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let codec = Codec::new(Limits::new());
    let live = |id: &str, root: WireValue| {
        codec
            .encode_value(&WireValue::Map(vec![
                ("v".into(), WireValue::Int(1)),
                ("id".into(), WireValue::Text(id.into())),
                ("live".into(), WireValue::Bool(true)),
                ("$root".into(), root),
            ]))
            .unwrap()
    };
    let desk = live(
        "desk",
        WireValue::Map(vec![(
            "desk".into(),
            WireValue::Map(vec![
                ("pulse".into(), WireValue::Bool(true)),
                ("changed".into(), WireValue::Bool(true)),
            ]),
        )]),
    );
    let tape = live(
        "tape",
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
    );
    let send = |body: Vec<u8>| {
        http.post(format!("{base}/growler"))
            .header("content-type", "application/cbor")
            .header("x-api-key", "example")
            .body(body)
            .send()
    };
    let (first, second) = tokio::join!(send(desk), send(tape));
    first.unwrap().error_for_status().unwrap();
    second.unwrap().error_for_status().unwrap();
    let board = Client::new(base).call("board.json").await;
    assert!(board.contains("UA100"), "{board}");
}

#[tokio::test]
async fn playground_uses_the_example_key() {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), "tower-key".into())
        .await
        .unwrap();
    let base = format!("http://{}", server.address());
    let http = reqwest::Client::new();
    let page = http
        .get(format!("{base}/playground"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("value=\"tower-key\""));
    assert!(page.contains("id=\"builder\""));
    let client = http
        .get(format!("{base}/playground-client.js"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(client.contains("export class Cbor"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_ends_an_open_live_post() {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), "example".into())
        .await
        .unwrap();
    let url = format!("http://{}/growler", server.address());
    let codec = Codec::new(Limits::new());
    let body = codec
        .encode_value(&WireValue::Map(vec![
            ("v".into(), WireValue::Int(1)),
            ("id".into(), WireValue::Text("stop".into())),
            ("live".into(), WireValue::Bool(true)),
            (
                "$root".into(),
                WireValue::Map(vec![(
                    "desk".into(),
                    WireValue::Map(vec![("pulse".into(), WireValue::Bool(true))]),
                )]),
            ),
        ]))
        .unwrap();
    let response = reqwest::Client::new()
        .post(url)
        .header("content-type", "application/cbor")
        .header("x-api-key", "example")
        .body(body)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let ended = tokio::time::timeout(Duration::from_secs(2), server.shutdown()).await;
    assert!(ended.is_ok(), "shutdown hung on an open live post");
}

fn json_to_wire(value: &serde_json::Value) -> WireValue {
    match value {
        serde_json::Value::Null => WireValue::Null,
        serde_json::Value::Bool(value) => WireValue::Bool(*value),
        serde_json::Value::Number(value) => WireValue::Int(value.as_i64().unwrap()),
        serde_json::Value::String(value) => WireValue::Text(value.clone()),
        serde_json::Value::Array(items) => {
            WireValue::Array(items.iter().map(json_to_wire).collect())
        }
        serde_json::Value::Object(entries) => WireValue::Map(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), json_to_wire(value)))
                .collect(),
        ),
    }
}

fn render(value: &WireValue) -> String {
    match value {
        WireValue::Null => "null".into(),
        WireValue::Bool(value) => value.to_string(),
        WireValue::Int(value) => value.to_string(),
        WireValue::Float(value) => value.to_string(),
        WireValue::Text(value) => format!("\"{value}\""),
        WireValue::Bytes(value) => format!("bytes({})", value.len()),
        WireValue::Array(items) => format!(
            "[{}]",
            items.iter().map(render).collect::<Vec<_>>().join(", ")
        ),
        WireValue::Map(entries) => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|(key, value)| format!("{key}: {}", render(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}
