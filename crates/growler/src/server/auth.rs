use crate::exec::{self, Caller, ErrorCode, Identity};
use http::HeaderMap;

/// Headers in, caller or rejection out. The protocol does not name a header.
///
/// The call is synchronous and runs on the request task before the body is
/// read. An authenticator that needs a session store or a remote check must
/// answer from a cache, or sit in a layer in front of the router and pass its
/// result on in a header.
///
/// Returning [`Identity::Anonymous`] lets the request through only when the
/// executor's `allow_anonymous` is set. Otherwise it is `unauthorized`, before
/// the body is read.
pub trait Authenticate: Send + Sync {
    /// Decide who sent these headers. `Err` refuses the request with that code and message.
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, exec::Error>;

    /// The `WWW-Authenticate` value sent with a 401. `None` sends no challenge.
    fn challenge(&self) -> Option<&str> {
        None
    }
}

impl<F> Authenticate for F
where
    F: Fn(&HeaderMap) -> Result<Identity, exec::Error> + Send + Sync,
{
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, exec::Error> {
        self(headers)
    }
}

/// `Authorization: Bearer <token>` mapped to a caller id.
///
/// A fixed token table for tests and small tools. The scheme name is matched
/// without regard to case, as RFC 9110 requires. Tokens are compared in
/// constant time.
pub struct Bearer {
    tokens: Vec<(String, String)>,
}

impl Bearer {
    /// A table of `(token, caller id)`.
    pub fn new(tokens: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>) -> Self {
        Self {
            tokens: tokens
                .into_iter()
                .map(|(token, caller)| (token.into(), caller.into()))
                .collect(),
        }
    }
}

impl Authenticate for Bearer {
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, exec::Error> {
        let value = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let token = value
            .split_once(' ')
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim_start_matches(' '));
        let Some(token) = token else {
            return Err(exec::Error::new(ErrorCode::Unauthorized, "missing bearer"));
        };
        let Some(caller) = lookup(&self.tokens, token) else {
            return Err(exec::Error::new(ErrorCode::Unauthorized, "bearer"));
        };
        Ok(Identity::Caller(Caller::new(caller)?))
    }

    fn challenge(&self) -> Option<&str> {
        Some("Bearer")
    }
}

/// Cookie session that also requires `Origin` in the allowlist.
///
/// A fixed session table for tests and small tools.
pub struct CookieOrigin {
    cookie: String,
    origins: Vec<String>,
    sessions: Vec<(String, String)>,
}

impl CookieOrigin {
    /// `cookie` is the cookie name, `origins` the allowed `Origin` values, and
    /// `sessions` a table of `(cookie value, caller id)`.
    pub fn new(
        cookie: impl Into<String>,
        origins: impl IntoIterator<Item = impl Into<String>>,
        sessions: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        Self {
            cookie: cookie.into(),
            origins: origins.into_iter().map(Into::into).collect(),
            sessions: sessions
                .into_iter()
                .map(|(token, caller)| (token.into(), caller.into()))
                .collect(),
        }
    }
}

impl Authenticate for CookieOrigin {
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, exec::Error> {
        if headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            == Some("cross-site")
        {
            return Err(exec::Error::new(ErrorCode::Unauthorized, "cross-site"));
        }
        let origin = headers
            .get("origin")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !self.origins.iter().any(|allowed| allowed == origin) {
            return Err(exec::Error::new(ErrorCode::Unauthorized, "origin"));
        }
        let cookie = headers
            .get("cookie")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let Some(token) = cookie_value(cookie, &self.cookie) else {
            return Err(exec::Error::new(ErrorCode::Unauthorized, "cookie"));
        };
        let Some(caller) = lookup(&self.sessions, token) else {
            return Err(exec::Error::new(ErrorCode::Unauthorized, "session"));
        };
        Ok(Identity::Caller(Caller::new(caller)?))
    }
}

/// The caller for `token`. Every entry is compared, so the time does not
/// depend on which one matched.
fn lookup<'a>(table: &'a [(String, String)], token: &str) -> Option<&'a str> {
    let mut found = None;
    for (known, caller) in table {
        if constant_time_eq(known.as_bytes(), token.as_bytes()) {
            found = Some(caller.as_str());
        }
    }
    found
}

/// Compare two secrets without an early exit. Use it in an authenticator
/// that checks a token itself.
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    let len = left.len().max(right.len());
    for index in 0..len {
        let l = left.get(index).copied().unwrap_or(0);
        let r = right.get(index).copied().unwrap_or(0);
        diff |= usize::from(l ^ r);
    }
    diff == 0
}

fn cookie_value<'a>(cookie: &'a str, name: &str) -> Option<&'a str> {
    cookie.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn bearer_scheme_is_case_insensitive() {
        let bearer = Bearer::new([("t", "ada")]);
        for value in ["Bearer t", "bearer t", "BEARER  t"] {
            let identity = bearer
                .authenticate(&headers(&[("authorization", value)]))
                .unwrap();
            assert_eq!(identity.caller().unwrap().id(), "ada", "{value}");
        }
        for value in ["Bearer", "Basic t", "Bearer wrong", "t", ""] {
            assert!(
                bearer
                    .authenticate(&headers(&[("authorization", value)]))
                    .is_err(),
                "{value}"
            );
        }
        assert!(bearer.authenticate(&HeaderMap::new()).is_err());
        assert_eq!(bearer.challenge(), Some("Bearer"));
    }

    #[test]
    fn cookie_needs_an_allowed_origin() {
        let cookie = CookieOrigin::new("sid", ["https://app.example"], [("abc", "ada")]);
        let ok = headers(&[("origin", "https://app.example"), ("cookie", "sid=abc")]);
        assert_eq!(
            cookie.authenticate(&ok).unwrap().caller().unwrap().id(),
            "ada"
        );
        let foreign = headers(&[("origin", "https://evil.example"), ("cookie", "sid=abc")]);
        assert!(cookie.authenticate(&foreign).is_err());
        let missing = headers(&[("cookie", "sid=abc")]);
        assert!(cookie.authenticate(&missing).is_err());
        let cross = headers(&[
            ("origin", "https://app.example"),
            ("cookie", "sid=abc"),
            ("sec-fetch-site", "cross-site"),
        ]);
        assert!(cookie.authenticate(&cross).is_err());
    }

    #[test]
    fn the_anonymous_id_is_not_a_caller() {
        // A token table cannot hand out the id that anonymous requests run under.
        let bearer = Bearer::new([("t", "anonymous")]);
        assert!(bearer
            .authenticate(&headers(&[("authorization", "Bearer t")]))
            .is_err());
    }
}
