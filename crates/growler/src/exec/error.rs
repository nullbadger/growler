use crate::wire::{ErrorCode, Value};

/// A failed slot, or the reason a call was refused: a protocol code, a message, and optional details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    code: ErrorCode,
    message: String,
    details: Vec<(String, String)>,
}

impl Error {
    /// An error with this code. The message of an `internal` error is never sent to the client.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: Vec::new(),
        }
    }

    /// Attach text details. They are sent to the client as they are, also for
    /// `internal`. Details are a map: of a key that comes twice, the first
    /// value is kept.
    pub fn with_details(
        mut self,
        details: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        self.details.clear();
        for (key, value) in details {
            let key = key.into();
            if !self.details.iter().any(|(held, _)| *held == key) {
                self.details.push((key, value.into()));
            }
        }
        self
    }

    /// The attached details.
    pub fn details(&self) -> &[(String, String)] {
        &self.details
    }

    /// The protocol code.
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// The message as the resolver wrote it. On the wire an `internal` message is replaced.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The `{ "$error": { code, message, details? } }` map that takes the place of the value.
    pub fn wire(&self) -> Value {
        let message = if self.code == ErrorCode::Internal {
            "internal"
        } else {
            self.message.as_str()
        };
        let mut body = vec![
            ("code".into(), Value::Text(self.code.as_str().to_owned())),
            ("message".into(), Value::Text(message.to_owned())),
        ];
        if !self.details.is_empty() {
            body.push((
                "details".into(),
                Value::Map(
                    self.details
                        .iter()
                        .map(|(key, value)| (key.clone(), Value::Text(value.clone())))
                        .collect(),
                ),
            ));
        }
        Value::Map(vec![("$error".into(), Value::Map(body))])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_hold_a_key_once_and_internal_keeps_its_message_to_itself() {
        let error = Error::new(ErrorCode::Internal, "db password is hunter2").with_details([
            ("trace", "a"),
            ("trace", "b"),
            ("shard", "3"),
        ]);
        assert_eq!(
            error.details(),
            [
                ("trace".to_owned(), "a".to_owned()),
                ("shard".to_owned(), "3".to_owned())
            ]
        );
        let wire = error.wire();
        let body = wire.map_get("$error").unwrap();
        assert_eq!(
            body.map_get("message"),
            Some(&Value::Text("internal".into()))
        );
        assert_eq!(body.duplicate_key(), None);
        assert_eq!(error.message(), "db password is hunter2");
    }
}
