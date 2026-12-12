use std::fmt;

/// A position in schema text, counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    /// Line, from 1.
    pub line: u32,
    /// Column in characters, from 1.
    pub column: u32,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// Why a schema was refused.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The text is not schema notation.
    #[error("{location}: {message}")]
    Parse {
        /// Where reading stopped.
        location: Location,
        /// What was expected there.
        message: String,
    },
    /// The text reads, and the schema it describes breaks a rule.
    #[error("{message}")]
    Invalid {
        /// The rule, with the names involved.
        message: String,
    },
}

impl Error {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid {
            message: message.into(),
        }
    }
}
