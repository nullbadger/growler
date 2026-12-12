/// The closed set of protocol error codes. A resolver may not invent another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    /// The request is malformed: bad CBOR, a bad envelope, a bad argument value.
    BadRequest,
    /// The selection breaks a rule: an unknown field, a missing window, too much cost.
    BadSelection,
    /// No caller, or the credentials were refused.
    Unauthorized,
    /// The caller may not read or call this.
    Forbidden,
    /// There is no such thing, or the caller may not know that there is.
    NotFound,
    /// `$at` past the end of the list.
    OutOfRange,
    /// The state does not allow this: another variant, a reused idempotency key.
    Conflict,
    /// Too many calls or too many open live calls.
    RateLimited,
    /// Over a size limit or a budget: request bytes, response bytes, invocations, scanned rows.
    TooLarge,
    /// The deadline passed.
    Timeout,
    /// The server cannot answer now: it is stopping, a store is full, the call was cancelled.
    Unavailable,
    /// A fault on the server. Its message is never sent.
    Internal,
}

impl ErrorCode {
    /// The code as it is written on the wire.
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

    /// The code with this wire name.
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

/// Why a request was refused before execution.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The request cannot be answered with data. It becomes an envelope failure.
    #[error("{code}: {message}")]
    Envelope {
        /// The protocol error code.
        code: ErrorCode,
        /// What was wrong, without the code.
        message: String,
    },
}

impl Error {
    /// An envelope failure with this code.
    pub fn envelope(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Envelope {
            code,
            message: message.into(),
        }
    }

    /// The protocol code.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Envelope { code, .. } => *code,
        }
    }

    /// The message without the code prefix that `Display` adds.
    pub fn message(&self) -> &str {
        match self {
            Self::Envelope { message, .. } => message,
        }
    }
}
