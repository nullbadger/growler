use crate::exec::{Caller, ErrorCode, ExecError, Identity};
use http::HeaderMap;

/// Headers in, caller or rejection out. The protocol does not name a header.
pub trait Authenticate: Send + Sync {
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, ExecError>;
}

impl<F> Authenticate for F
where
    F: Fn(&HeaderMap) -> Result<Identity, ExecError> + Send + Sync,
{
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, ExecError> {
        self(headers)
    }
}

/// `Authorization: Bearer <token>` mapped to a caller id.
pub struct Bearer {
    tokens: Vec<(String, String)>,
}

impl Bearer {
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
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, ExecError> {
        let value = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let Some(token) = value.strip_prefix("Bearer ") else {
            return Err(ExecError::new(ErrorCode::Unauthorized, "missing bearer"));
        };
        let Some((_, caller)) = self
            .tokens
            .iter()
            .find(|(known, _)| constant_time_eq(known.as_bytes(), token.as_bytes()))
        else {
            return Err(ExecError::new(ErrorCode::Unauthorized, "bearer"));
        };
        Ok(Identity::Caller(Caller::new(caller.clone())?))
    }
}

/// Cookie session that also requires `Origin` in the allowlist.
pub struct CookieOrigin {
    cookie: String,
    origins: Vec<String>,
    sessions: Vec<(String, String)>,
}

impl CookieOrigin {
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
    fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, ExecError> {
        if headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            == Some("cross-site")
        {
            return Err(ExecError::new(ErrorCode::Unauthorized, "cross-site"));
        }
        let origin = headers
            .get("origin")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !self.origins.iter().any(|allowed| allowed == origin) {
            return Err(ExecError::new(ErrorCode::Unauthorized, "origin"));
        }
        let cookie = headers
            .get("cookie")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let Some(token) = cookie_value(cookie, &self.cookie) else {
            return Err(ExecError::new(ErrorCode::Unauthorized, "cookie"));
        };
        let Some((_, caller)) = self
            .sessions
            .iter()
            .find(|(known, _)| constant_time_eq(known.as_bytes(), token.as_bytes()))
        else {
            return Err(ExecError::new(ErrorCode::Unauthorized, "session"));
        };
        Ok(Identity::Caller(Caller::new(caller.clone())?))
    }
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

fn cookie_value<'a>(cookie: &'a str, name: &str) -> Option<&'a str> {
    cookie.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}
