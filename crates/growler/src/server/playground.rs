//! Schema explorer. Types render as controls. The request is built, not typed.

use crate::wire::{ErrorBody, ErrorCode, Request, Response, WireError, WireValue};

pub fn client_js() -> &'static str {
    include_str!("../../js/client.js")
}

pub fn page(endpoint: &str) -> String {
    page_with_key(endpoint, "example")
}

/// Same page as [`page`], with the key field filled for the embedder's authenticator.
pub fn page_with_key(endpoint: &str, api_key: &str) -> String {
    let endpoint = serde_json::to_string(endpoint).unwrap_or_else(|_| "\"/growler\"".into());
    include_str!("playground.html")
        .replacen("__ENDPOINT__", &endpoint, 1)
        .replacen("__API_KEY__", &html_attr(api_key), 1)
}

fn html_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

pub fn request_from_json(bytes: &[u8]) -> Result<Request, WireError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| WireError::envelope(ErrorCode::BadRequest, "request is not json"))?;
    Request::from_value(json_to_wire(value))
}

pub fn response_json(response: &Response) -> String {
    let mut map = serde_json::Map::new();
    map.insert(
        "id".into(),
        serde_json::Value::String(response.id().to_owned()),
    );
    map.insert(
        "status".into(),
        serde_json::Value::String(response.status().as_str().to_owned()),
    );
    if let Some(data) = response.data() {
        map.insert("data".into(), wire_to_json(data));
    }
    if let Some(error) = response.error() {
        map.insert("error".into(), error_json(error));
    }
    if let Some(seq) = response.seq() {
        map.insert("seq".into(), serde_json::json!(seq));
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_else(|_| "{}".into())
}

fn error_json(error: &ErrorBody) -> serde_json::Value {
    serde_json::json!({
        "code": error.code().as_str(),
        "message": error.message(),
    })
}

fn json_to_wire(value: serde_json::Value) -> WireValue {
    match value {
        serde_json::Value::Null => WireValue::Null,
        serde_json::Value::Bool(value) => WireValue::Bool(value),
        serde_json::Value::Number(value) => {
            if let Some(int) = value.as_i64() {
                WireValue::Int(int)
            } else {
                WireValue::Float(value.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(value) => WireValue::Text(value),
        serde_json::Value::Array(items) => {
            WireValue::Array(items.into_iter().map(json_to_wire).collect())
        }
        serde_json::Value::Object(map) => WireValue::Map(
            map.into_iter()
                .map(|(key, value)| (key, json_to_wire(value)))
                .collect(),
        ),
    }
}

fn wire_to_json(value: &WireValue) -> serde_json::Value {
    match value {
        WireValue::Null => serde_json::Value::Null,
        WireValue::Bool(value) => serde_json::Value::Bool(*value),
        WireValue::Int(value) => serde_json::json!(value),
        WireValue::Float(value) => serde_json::json!(value),
        WireValue::Text(value) => serde_json::Value::String(value.clone()),
        WireValue::Bytes(value) => serde_json::Value::String(hex_encode(value)),
        WireValue::Array(items) => {
            serde_json::Value::Array(items.iter().map(wire_to_json).collect())
        }
        WireValue::Map(entries) => {
            let mut map = serde_json::Map::new();
            for (key, value) in entries {
                map.insert(key.clone(), wire_to_json(value));
            }
            serde_json::Value::Object(map)
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{page, page_with_key};

    #[test]
    fn page_embeds_endpoint_and_builder() {
        let html = page("/api/v1/growler");
        assert!(html.contains("\"/api/v1/growler\""));
        assert!(html.contains("id=\"schema\""));
        assert!(html.contains("id=\"builder\""));
        assert!(html.contains("value=\"example\""));
        assert!(!html.contains("__ENDPOINT__"));
        assert!(!html.contains("__API_KEY__"));
    }

    #[test]
    fn page_with_key_escapes_the_attribute() {
        let html = page_with_key("/growler", "a&b\"c");
        assert!(html.contains("value=\"a&amp;b&quot;c\""));
    }
}
