use crate::wire::{ErrorCode, WireValue};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecError {
    code: ErrorCode,
    message: String,
    details: Vec<(String, String)>,
}

impl ExecError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: Vec::new(),
        }
    }

    pub fn with_details(
        mut self,
        details: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        self.details = details
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        self
    }

    pub fn details(&self) -> &[(String, String)] {
        &self.details
    }

    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn wire(&self) -> WireValue {
        let message = if self.code == ErrorCode::Internal {
            "internal"
        } else {
            self.message.as_str()
        };
        let mut body = vec![
            (
                "code".into(),
                WireValue::Text(self.code.as_str().to_owned()),
            ),
            ("message".into(), WireValue::Text(message.to_owned())),
        ];
        if !self.details.is_empty() {
            body.push((
                "details".into(),
                WireValue::Map(
                    self.details
                        .iter()
                        .map(|(key, value)| (key.clone(), WireValue::Text(value.clone())))
                        .collect(),
                ),
            ));
        }
        WireValue::Map(vec![("$error".into(), WireValue::Map(body))])
    }
}
