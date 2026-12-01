use crate::wire::{
    error::{ErrorCode, WireError},
    value::WireValue,
};

/// A checked-shape selection. Operator misuse is recorded on the node so siblings can still run.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    fields: Vec<Selected>,
}

impl Selection {
    pub fn fields(&self) -> &[Selected] {
        &self.fields
    }

    pub fn from_value(value: &WireValue) -> Result<Self, WireError> {
        let WireValue::Map(entries) = value else {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "select must be a map",
            ));
        };
        Ok(Self {
            fields: entries
                .iter()
                .map(|(key, value)| Selected::from_entry(key, value))
                .collect(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Selected {
    key: String,
    target: Option<String>,
    args: Vec<(String, WireValue)>,
    at: Option<u64>,
    slice: Option<Slice>,
    on: Vec<(String, Selected)>,
    node: Node,
    failure: Option<String>,
}

impl Selected {
    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    pub fn schema_name(&self) -> &str {
        self.target.as_deref().unwrap_or(&self.key)
    }

    pub fn args(&self) -> &[(String, WireValue)] {
        &self.args
    }

    pub fn at(&self) -> Option<u64> {
        self.at
    }

    pub fn slice(&self) -> Option<Slice> {
        self.slice
    }

    pub fn on(&self) -> &[(String, Selected)] {
        &self.on
    }

    pub fn node(&self) -> &Node {
        &self.node
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    fn from_entry(key: &str, value: &WireValue) -> Self {
        match value {
            WireValue::Bool(true) => Self::leaf(key),
            WireValue::Map(entries) => Self::from_map(key, entries),
            _ => Self::failed(key, "field selection must be true or a map"),
        }
    }

    fn leaf(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            target: None,
            args: Vec::new(),
            at: None,
            slice: None,
            on: Vec::new(),
            node: Node::Leaf,
            failure: None,
        }
    }

    fn failed(key: &str, message: &str) -> Self {
        Self {
            key: key.to_owned(),
            target: None,
            args: Vec::new(),
            at: None,
            slice: None,
            on: Vec::new(),
            node: Node::Leaf,
            failure: Some(message.to_owned()),
        }
    }

    fn from_map(key: &str, entries: &[(String, WireValue)]) -> Self {
        if entries.is_empty() {
            return Self::failed(key, "empty selection");
        }
        let mut selected = Self::leaf(key);
        selected.node = Node::Fields(Vec::new());
        let mut fields = Vec::new();
        for (name, value) in entries {
            if let Some(operator) = name.strip_prefix('$') {
                if selected.apply_operator(operator, value).is_err() {
                    return Self::failed(key, &format!("bad operator `${operator}`"));
                }
                continue;
            }
            fields.push(Self::from_entry(name, value));
        }
        if selected.at.is_some() && selected.slice.is_some() {
            return Self::failed(key, "$at and $slice are mutually exclusive");
        }
        selected.node = if fields.is_empty() && selected.on.is_empty() {
            Node::Leaf
        } else {
            Node::Fields(fields)
        };
        selected
    }

    fn apply_operator(&mut self, name: &str, value: &WireValue) -> Result<(), ()> {
        match name {
            "args" => {
                let WireValue::Map(entries) = value else {
                    return Err(());
                };
                self.args = entries
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                Ok(())
            }
            "field" => {
                self.target = Some(value.as_text().ok_or(())?.to_owned());
                Ok(())
            }
            "at" => {
                let index = value.as_int().ok_or(())?;
                self.at = Some(u64::try_from(index).map_err(|_| ())?);
                Ok(())
            }
            "slice" => {
                let WireValue::Array(items) = value else {
                    return Err(());
                };
                if items.len() != 2 {
                    return Err(());
                }
                let start = items[0].as_int().ok_or(())?;
                let end = items[1].as_int().ok_or(())?;
                let start = u64::try_from(start).map_err(|_| ())?;
                let end = u64::try_from(end).map_err(|_| ())?;
                if start > end {
                    return Err(());
                }
                self.slice = Some(Slice { start, end });
                Ok(())
            }
            "on" => {
                let WireValue::Map(entries) = value else {
                    return Err(());
                };
                self.on = entries
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::from_entry(key, value)))
                    .collect();
                Ok(())
            }
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    pub start: u64,
    pub end: u64,
}

impl Slice {
    pub fn len(self) -> u64 {
        self.end - self.start
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf,
    Fields(Vec<Selected>),
}
