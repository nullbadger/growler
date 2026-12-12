use super::{Error, ErrorCode};
use crate::schema::{Builtin, Literal, Name};

/// A Growler value. Maps use text keys and preserve insertion order.
#[derive(Clone, Debug)]
pub enum Value {
    /// CBOR null.
    Null,
    /// CBOR true or false.
    Bool(bool),
    /// An integer that fits i64.
    Int(i64),
    /// A float64.
    Float(f64),
    /// A UTF-8 text string.
    Text(String),
    /// A byte string.
    Bytes(Vec<u8>),
    /// A definite-length array.
    Array(Vec<Value>),
    /// A definite-length map with text keys, in the order they were written.
    /// A decoded map has no duplicate keys.
    Map(Vec<(String, Value)>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left.to_bits() == right.to_bits(),
            (Self::Text(left), Self::Text(right)) => left == right,
            (Self::Bytes(left), Self::Bytes(right)) => left == right,
            (Self::Array(left), Self::Array(right)) => left == right,
            (Self::Map(left), Self::Map(right)) => left == right,
            _ => false,
        }
    }
}

impl Value {
    /// The value under `key`, when this is a map that has it.
    pub fn map_get<'a>(&'a self, key: &str) -> Option<&'a Value> {
        match self {
            Self::Map(entries) => entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The text, when this is a text string.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The integer, when this is one.
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// The entries, when this is a map.
    pub fn as_map(&self) -> Option<&[(String, Value)]> {
        match self {
            Self::Map(entries) => Some(entries),
            _ => None,
        }
    }

    /// True when this value is how `builtin` is written on the wire. An
    /// integer is also accepted where the schema says `float`.
    pub(crate) fn is(&self, builtin: Builtin) -> bool {
        match builtin {
            Builtin::Bool => matches!(self, Self::Bool(_)),
            Builtin::Int | Builtin::Timestamp => matches!(self, Self::Int(_)),
            Builtin::Float => matches!(self, Self::Float(_) | Self::Int(_)),
            Builtin::String => matches!(self, Self::Text(_)),
            Builtin::Bytes => matches!(self, Self::Bytes(_)),
        }
    }

    /// A key that some map in this value holds twice. A decoded value has none.
    pub(crate) fn duplicate_key(&self) -> Option<&str> {
        match self {
            Self::Map(entries) => Self::duplicate_entry(entries)
                .or_else(|| entries.iter().find_map(|(_, value)| value.duplicate_key())),
            Self::Array(items) => items.iter().find_map(Self::duplicate_key),
            _ => None,
        }
    }

    /// A key these entries hold twice. Sorted, so a body full of keys cannot
    /// cost quadratic time.
    pub(crate) fn duplicate_entry(entries: &[(String, Value)]) -> Option<&str> {
        if entries.len() < 2 {
            return None;
        }
        let mut keys = entries
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys.windows(2)
            .find(|pair| pair[0] == pair[1])
            .map(|pair| pair[0])
    }

    /// Check every slot in a hand-built response. Do not stop at the first
    /// error slot: a later sibling can still be malformed.
    pub(super) fn check_slots(&self) -> Result<bool, Error> {
        let invalid = |reason| Error::envelope(ErrorCode::BadRequest, reason);
        let mut partial = false;
        match self {
            Self::Array(items) => {
                for item in items {
                    partial |= item.check_slots()?;
                }
            }
            Self::Map(entries) => {
                if Self::duplicate_entry(entries).is_some() {
                    return Err(invalid("duplicate response key"));
                }
                if let [(key, body)] = entries.as_slice() {
                    if key == "$error" {
                        return if body.is_slot_error() {
                            Ok(true)
                        } else {
                            Err(invalid("invalid slot error"))
                        };
                    }
                }
                for (key, item) in entries {
                    if !Name::is_valid(key) {
                        return Err(invalid("invalid response key"));
                    }
                    partial |= item.check_slots()?;
                }
            }
            _ => {}
        }
        Ok(partial)
    }

    fn is_slot_error(&self) -> bool {
        let Some(code) = self
            .map_get("code")
            .and_then(Self::as_text)
            .and_then(ErrorCode::parse)
        else {
            return false;
        };
        let Some(message) = self.map_get("message").and_then(Self::as_text) else {
            return false;
        };
        if code == ErrorCode::Internal && message != "internal" {
            return false;
        }
        let count = match self.map_get("details") {
            None => 2,
            Some(Self::Map(details)) if details.iter().all(|(_, v)| v.as_text().is_some()) => 3,
            _ => return false,
        };
        self.as_map().is_some_and(|entries| entries.len() == count)
            && self.duplicate_key().is_none()
    }

    /// The same value with the entries of every map in key order.
    pub(crate) fn canonical(&self) -> Self {
        match self {
            Self::Array(items) => Self::Array(items.iter().map(Self::canonical).collect()),
            Self::Map(entries) => {
                let mut ordered = entries
                    .iter()
                    .map(|(key, item)| (key.clone(), item.canonical()))
                    .collect::<Vec<_>>();
                ordered.sort_by(|left, right| left.0.cmp(&right.0));
                Self::Map(ordered)
            }
            other => other.clone(),
        }
    }
}

impl From<&Literal> for Value {
    fn from(literal: &Literal) -> Self {
        match literal {
            Literal::Bool(value) => Self::Bool(*value),
            Literal::Int(value) => Self::Int(*value),
            Literal::Float(value) => Self::Float(*value),
            Literal::Text(value) => Self::Text(value.clone()),
        }
    }
}
