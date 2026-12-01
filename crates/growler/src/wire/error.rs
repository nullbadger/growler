#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    BadRequest,
    BadSelection,
    Unauthorized,
    Forbidden,
    NotFound,
    OutOfRange,
    Conflict,
    RateLimited,
    TooLarge,
    Timeout,
    Unavailable,
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::BadSelection => "bad_selection",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::OutOfRange => "out_of_range",
            Self::Conflict => "conflict",
            Self::RateLimited => "rate_limited",
            Self::TooLarge => "too_large",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
        }
    }

    /// HTTP status for an envelope failure. Slot failures stay HTTP 200.
    pub fn http_status(self) -> u16 {
        match self {
            Self::Unauthorized => 401,
            Self::Forbidden => 403,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::TooLarge => 413,
            Self::RateLimited => 429,
            Self::Internal => 500,
            Self::Unavailable => 503,
            Self::Timeout => 504,
            Self::BadRequest | Self::BadSelection | Self::OutOfRange => 400,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "bad_request" => Some(Self::BadRequest),
            "bad_selection" => Some(Self::BadSelection),
            "unauthorized" => Some(Self::Unauthorized),
            "forbidden" => Some(Self::Forbidden),
            "not_found" => Some(Self::NotFound),
            "out_of_range" => Some(Self::OutOfRange),
            "conflict" => Some(Self::Conflict),
            "rate_limited" => Some(Self::RateLimited),
            "too_large" => Some(Self::TooLarge),
            "timeout" => Some(Self::Timeout),
            "unavailable" => Some(Self::Unavailable),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WireError {
    #[error("{code}: {message}")]
    Envelope { code: ErrorCode, message: String },
}

impl WireError {
    pub fn envelope(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Envelope {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Envelope { code, .. } => *code,
        }
    }
}
