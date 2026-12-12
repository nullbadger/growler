//! Schema explorer. Types render as controls. The request is built, not typed.

use axum::{body::Body, http::header, response::Response, routing::get, Router};

use super::{protocol_headers, CLIENT_JS};

/// Adds `GET /playground` and `GET /playground-client.js`. Use it with
/// `App::with_routes`. The page asks for the credential header; nothing is
/// filled in.
pub fn mount(router: Router) -> Router {
    router
        .route("/playground", get(explorer))
        .route("/playground-client.js", get(client))
}

async fn explorer() -> Response {
    protocol_headers(Response::builder())
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(Body::from(page("./growler")))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn client() -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(CLIENT_JS))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// The explorer page.
///
/// `endpoint` is the URL of the protocol endpoint as the page should call it.
/// A relative one, `./growler`, keeps working when the router is nested.
/// The page imports `./playground-client.js` from next to itself.
///
/// Credentials are typed into the page: a header name and its value. The
/// name starts as `authorization`.
pub fn page(endpoint: &str) -> String {
    page_with_header(endpoint, "authorization", "")
}

/// The same page with the credential header filled in.
///
/// The value is part of the page source and anyone who can load the page can
/// read it. Use it for a demo key, never for a real secret.
pub fn page_with_header(endpoint: &str, header: &str, value: &str) -> String {
    include_str!("playground.html")
        .replacen("__ENDPOINT__", &script_string(endpoint), 1)
        .replacen("__AUTH_HEADER__", &html_attr(header), 1)
        .replacen("__AUTH_VALUE__", &html_attr(value), 1)
}

fn html_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A JavaScript string literal that is safe inside a `<script>` element.
fn script_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", ch as u32));
            }
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::{page, page_with_header};

    #[test]
    fn page_embeds_the_endpoint_and_no_credentials() {
        let html = page("./growler");
        assert!(html.contains("const endpoint = \"./growler\";"));
        assert!(html.contains("id=\"schema\""));
        assert!(html.contains("id=\"builder\""));
        assert!(html.contains("id=\"auth-name\" type=\"text\" value=\"authorization\""));
        assert!(html.contains("id=\"auth-value\" type=\"text\" value=\"\""));
        // The client is loaded from next to the page, wherever that is mounted.
        assert!(html.contains("from \"./playground-client.js\""));
        assert!(!html.contains("__ENDPOINT__"));
        assert!(!html.contains("__AUTH_"));
        assert!(!html.contains("x-api-key"));
    }

    #[test]
    fn page_values_are_escaped_for_their_context() {
        let html = page_with_header("/x</script><script>alert(1)", "x-api-key", "a&b\"c<d>");
        assert!(html.contains("value=\"x-api-key\""));
        assert!(html.contains("value=\"a&amp;b&quot;c&lt;d&gt;\""));
        assert!(!html.contains("</script><script>alert(1)"));
        assert!(html.contains("\\u003c/script\\u003e"));
    }
}
