//! Request bodies in, response bodies out: content negotiation, compression,
//! and the JSON debug encoding.

use std::{pin::Pin, time::Duration};

use axum::{
    body::Body,
    http::{header, HeaderMap},
};
use http_body::Body as HttpBody;

use crate::wire::{self, ErrorCode, Response, Value};

/// The largest zstd window a request may ask the decoder to allocate: 8 MiB.
const ZSTD_WINDOW_LOG_MAX: u32 = 23;

/// How long a refused request may keep sending its body before the answer goes out anyway.
const DRAIN: Duration = Duration::from_secs(2);

/// Read a request body of at most `limit` bytes.
pub(crate) async fn read(mut body: Body, limit: usize) -> Result<Vec<u8>, wire::Error> {
    let mut bytes = Vec::new();
    loop {
        let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        let frame = match frame {
            None => return Ok(bytes),
            Some(Ok(frame)) => frame,
            Some(Err(_)) => {
                return Err(wire::Error::envelope(
                    ErrorCode::BadRequest,
                    "request body was cut off",
                ));
            }
        };
        // A frame that is not data is trailers. The protocol has none.
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if bytes.len().saturating_add(data.len()) > limit {
            drop(bytes);
            discard(body, limit).await;
            return Err(wire::Error::envelope(
                ErrorCode::TooLarge,
                "request is too large",
            ));
        }
        bytes.extend_from_slice(&data);
    }
}

/// Take what a refused request is still sending off the socket, and keep none
/// of it: at most `limit` more bytes, for at most two seconds. A server that
/// answers and closes with a body in flight resets the connection, and the
/// client may never see the answer.
pub(crate) async fn discard(mut body: Body, limit: usize) {
    let drain = async {
        let mut seen = 0usize;
        while seen <= limit {
            let frame = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
            let Some(Ok(frame)) = frame else {
                return;
            };
            seen = seen.saturating_add(frame.data_ref().map_or(0, |data| data.len()));
        }
    };
    let _ = tokio::time::timeout(DRAIN, drain).await;
}

/// True when the client waits for `100 Continue` and so has not sent its body.
pub(crate) fn expects_continue(headers: &HeaderMap) -> bool {
    headers
        .get(header::EXPECT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("100-continue"))
}

/// Undo the `Content-Encoding` of a request body, under the same byte limit.
pub(crate) fn decode_body(
    headers: &HeaderMap,
    body: Vec<u8>,
    limit: usize,
) -> Result<Vec<u8>, wire::Error> {
    let encoding = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    let plain = if encoding.is_empty() || encoding.eq_ignore_ascii_case("identity") {
        body
    } else if encoding.eq_ignore_ascii_case("gzip") {
        inflate_gzip(&body, limit)?
    } else if encoding.eq_ignore_ascii_case("zstd") {
        inflate_zstd(&body, limit)?
    } else {
        return Err(wire::Error::envelope(
            ErrorCode::BadRequest,
            "unsupported content encoding",
        ));
    };
    if plain.len() > limit {
        return Err(wire::Error::envelope(
            ErrorCode::TooLarge,
            "request is too large",
        ));
    }
    Ok(plain)
}

fn inflate_gzip(input: &[u8], limit: usize) -> Result<Vec<u8>, wire::Error> {
    let mut decoder = flate2::read::GzDecoder::new(input);
    read_capped(&mut decoder, limit)
}

fn inflate_zstd(input: &[u8], limit: usize) -> Result<Vec<u8>, wire::Error> {
    let bad = || wire::Error::envelope(ErrorCode::BadRequest, "bad content encoding");
    let mut decoder = zstd::stream::read::Decoder::new(input).map_err(|_| bad())?;
    // The output is capped below. This caps what the decoder itself may allocate.
    decoder
        .window_log_max(ZSTD_WINDOW_LOG_MAX)
        .map_err(|_| bad())?;
    read_capped(&mut decoder, limit)
}

fn read_capped(reader: &mut impl std::io::Read, limit: usize) -> Result<Vec<u8>, wire::Error> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let read = reader
            .read(&mut buf)
            .map_err(|_| wire::Error::envelope(ErrorCode::BadRequest, "bad content encoding"))?;
        if read == 0 {
            break;
        }
        if out.len().saturating_add(read) > limit {
            return Err(wire::Error::envelope(
                ErrorCode::TooLarge,
                "request is too large",
            ));
        }
        out.extend_from_slice(&buf[..read]);
    }
    Ok(out)
}

pub(crate) fn compress_response(
    headers: &HeaderMap,
    bytes: Vec<u8>,
) -> (Vec<u8>, Option<&'static str>) {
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

/// True when the client asked for the JSON debug encoding and did not also accept CBOR.
pub(crate) fn wants_json(headers: &HeaderMap) -> bool {
    let accept = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if accept.is_empty() || accept == "*/*" {
        return false;
    }
    coding_q(accept, "application/json") > 0.0 && coding_q(accept, "application/cbor") == 0.0
}

pub(crate) fn is_cbor(headers: &HeaderMap) -> bool {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let media = content_type.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case("application/cbor")
}

/// The JSON debug encoding of a response. It is not the protocol.
pub(crate) fn debug_json(response: &Response) -> Vec<u8> {
    debug_json_response(response).to_string().into_bytes()
}

fn debug_json_response(response: &Response) -> serde_json::Value {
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
        map.insert("data".into(), debug_json_value(data));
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

fn debug_json_value(value: &Value) -> serde_json::Value {
    const SAFE: i64 = 9_007_199_254_740_991;
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(value) => serde_json::Value::Bool(*value),
        Value::Int(value) if (-SAFE..=SAFE).contains(value) => serde_json::json!(value),
        Value::Int(value) => serde_json::json!({ "$int": value.to_string() }),
        Value::Float(value) => serde_json::json!(value),
        Value::Text(value) => serde_json::Value::String(value.clone()),
        Value::Bytes(value) => serde_json::json!({ "$bytes": base64url(value) }),
        Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(debug_json_value).collect())
        }
        Value::Map(entries) => {
            let mut map = serde_json::Map::new();
            for (key, value) in entries {
                map.insert(key.clone(), debug_json_value(value));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn with(name: header::HeaderName, value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(name, value.parse().unwrap());
        headers
    }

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
        let headers = with(header::CONTENT_ENCODING, "gzip");
        assert_eq!(
            decode_body(&headers, compressed.clone(), 64).unwrap(),
            plain
        );
        assert_eq!(
            decode_body(&headers, compressed, 3).unwrap_err().code(),
            ErrorCode::TooLarge
        );
    }

    #[test]
    fn zstd_round_trip_respects_the_cap_and_the_window() {
        let plain = vec![7u8; 4096];
        let compressed = zstd::encode_all(plain.as_slice(), 0).unwrap();
        let headers = with(header::CONTENT_ENCODING, "ZSTD");
        assert_eq!(
            decode_body(&headers, compressed.clone(), 8192).unwrap(),
            plain
        );
        assert_eq!(
            decode_body(&headers, compressed, 100).unwrap_err().code(),
            ErrorCode::TooLarge
        );
        // A frame that asks for a 128 MiB window is refused, whatever its content.
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 1).unwrap();
        encoder.window_log(27).unwrap();
        std::io::Write::write_all(&mut encoder, &plain).unwrap();
        let wide = encoder.finish().unwrap();
        assert_eq!(
            decode_body(&headers, wide, 8192).unwrap_err().code(),
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn unknown_encodings_are_refused() {
        let headers = with(header::CONTENT_ENCODING, "br");
        assert_eq!(
            decode_body(&headers, b"x".to_vec(), 64).unwrap_err().code(),
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn json_debug_is_the_same_envelope() {
        let response = Response::partial("id", Value::Text("x".into())).with_seq(2);
        let json: serde_json::Value = serde_json::from_slice(&debug_json(&response)).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "v": 1, "id": "id", "status": "partial", "seq": 2, "data": "x" })
        );
    }

    #[tokio::test]
    async fn a_body_is_read_up_to_the_limit() {
        assert_eq!(read(Body::from("12345"), 5).await.unwrap(), b"12345");
        assert_eq!(
            read(Body::from("123456"), 5).await.unwrap_err().code(),
            ErrorCode::TooLarge
        );
        assert_eq!(read(Body::empty(), 0).await.unwrap(), b"");
    }

    #[test]
    fn json_debug_wraps_bytes_and_unsafe_ints() {
        let value = Value::Map(vec![
            ("raw".into(), Value::Bytes(vec![0xff, 0x00])),
            ("big".into(), Value::Int(9_007_199_254_740_992)),
            ("small".into(), Value::Int(1)),
        ]);
        let json = debug_json_value(&value).to_string();
        assert!(json.contains("\"$bytes\":\"_wA\""), "{json}");
        assert!(json.contains("\"$int\":\"9007199254740992\""), "{json}");
        assert!(json.contains("\"small\":1"), "{json}");
    }

    #[test]
    fn json_is_only_for_clients_that_do_not_take_cbor() {
        assert!(wants_json(&with(header::ACCEPT, "application/json")));
        assert!(!wants_json(&with(header::ACCEPT, "*/*")));
        assert!(!wants_json(&with(
            header::ACCEPT,
            "application/cbor, application/json"
        )));
        assert!(!wants_json(&HeaderMap::new()));
        assert!(is_cbor(&with(
            header::CONTENT_TYPE,
            "Application/CBOR; charset=binary"
        )));
        assert!(!is_cbor(&with(header::CONTENT_TYPE, "text/plain")));
    }
}
