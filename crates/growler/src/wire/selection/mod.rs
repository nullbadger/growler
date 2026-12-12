//! The `$root` selection of a request: as it arrived, and checked against a schema.

mod check;
pub(crate) mod plan;
mod window;

use crate::schema::Name;
use crate::wire::{Error, ErrorCode, Value};

pub use check::{Checked, Checker, Refusal};
pub use window::{Part, Slice, Window};

/// A selection as it arrived. A node that is malformed on its own is kept as
/// refused, so that its siblings can still run.
#[derive(Clone, Debug, PartialEq)]
pub struct Selection {
    fields: Vec<Selected>,
}

impl Selection {
    /// The selected keys, in the order they were sent.
    pub fn fields(&self) -> &[Selected] {
        &self.fields
    }

    /// Keys become response keys, so every one of them must be an identifier.
    /// A key that is not is an envelope error: there is no slot to report it in.
    ///
    /// A map that holds one key twice, at any depth, is refused like the
    /// decoder refuses it: two keys of a selection would be two keys of a response.
    pub fn from_value(value: &Value) -> Result<Self, Error> {
        if let Some(key) = value.duplicate_key() {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                format!("duplicate map key `{key}`"),
            ));
        }
        match value {
            Value::Map(entries) => Ok(Self {
                fields: Selected::from_entries(entries)?,
            }),
            // `true` is a selection, and `$root` is not a value that can be taken whole.
            Value::Bool(true) => Err(Error::envelope(
                ErrorCode::BadSelection,
                "$root must name fields",
            )),
            _ => Err(Error::envelope(
                ErrorCode::BadRequest,
                "$root must be a map",
            )),
        }
    }

    /// The selection as a value in name order. Selections that differ only in the
    /// order of keys, arguments, or `$on` branches have the same canonical form.
    /// The idempotency hash is taken over it.
    pub(crate) fn canonical(&self) -> Value {
        Selected::canonical_fields(&self.fields)
    }
}

/// One key of a selection, and what it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Selected {
    key: Name,
    body: Body,
}

/// What a selection key holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// The node is malformed on its own, whatever the schema says. The text
    /// names the rule it breaks.
    Refused(String),
    /// A node to check against a schema.
    Asked(Asked),
}

/// A well-formed selection node: its operators, and what it selects beneath them.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    target: Option<Name>,
    args: Vec<(String, Value)>,
    part: Option<Part>,
    node: Node,
}

/// What a selection node selects beneath its operators.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// `true`, or a map with operators only: the whole value.
    Leaf,
    /// Named fields. In a decoded selection there is at least one.
    Fields(Vec<Selected>),
    /// `$on`: a selection per variant name. No plain key stands next to it.
    On(Vec<Selected>),
}

impl Selected {
    /// The key as sent. It is the key of the response.
    pub fn key(&self) -> &str {
        self.key.as_str()
    }

    /// What the key holds.
    pub fn body(&self) -> &Body {
        &self.body
    }

    /// The schema member this key selects: `$field` if present, else the key.
    pub fn schema_name(&self) -> &Name {
        match &self.body {
            Body::Asked(asked) => asked.target.as_ref().unwrap_or(&self.key),
            Body::Refused(_) => &self.key,
        }
    }

    fn from_entries(entries: &[(String, Value)]) -> Result<Vec<Self>, Error> {
        entries
            .iter()
            .map(|(key, value)| Self::from_entry(key, value))
            .collect()
    }

    fn from_entry(key: &str, value: &Value) -> Result<Self, Error> {
        let Ok(key) = Name::parse(key) else {
            return Err(Error::envelope(
                ErrorCode::BadSelection,
                format!("invalid selection key `{key}`"),
            ));
        };
        let body = match value {
            Value::Bool(true) => Body::Asked(Asked {
                target: None,
                args: Vec::new(),
                part: None,
                node: Node::Leaf,
            }),
            Value::Map(entries) => Asked::from_map(entries)?,
            _ => Body::Refused("field selection must be true or a map".into()),
        };
        Ok(Self { key, body })
    }

    fn canonical_fields(fields: &[Selected]) -> Value {
        let mut ordered = fields.iter().collect::<Vec<_>>();
        ordered.sort_by(|left, right| {
            left.schema_name()
                .cmp(right.schema_name())
                .then_with(|| left.key.cmp(&right.key))
        });
        Value::Map(
            ordered
                .into_iter()
                .map(|field| (field.key().to_owned(), field.canonical()))
                .collect(),
        )
    }

    fn canonical(&self) -> Value {
        match &self.body {
            Body::Asked(asked) => asked.canonical(),
            // Not a key a selection can hold, so it meets no well-formed node.
            Body::Refused(reason) => {
                Value::Map(vec![("$refused".into(), Value::Text(reason.clone()))])
            }
        }
    }
}

impl Asked {
    /// `$field`: the schema name, when the key is an alias.
    pub fn target(&self) -> Option<&Name> {
        self.target.as_ref()
    }

    /// `$args`, as sent.
    pub fn args(&self) -> &[(String, Value)] {
        &self.args
    }

    /// `$at` or `$slice`.
    pub fn part(&self) -> Option<Part> {
        self.part
    }

    /// What is selected beneath the operators.
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Read a selection map. An operator that is unknown, malformed, or at odds
    /// with another refuses the node. `Err` is an envelope failure: a key
    /// beneath the node is not an identifier.
    fn from_map(entries: &[(String, Value)]) -> Result<Body, Error> {
        if entries.is_empty() {
            return Ok(Body::Refused("empty selection".into()));
        }
        let mut target = None;
        let mut args = Vec::new();
        let mut at = None;
        let mut slice = None;
        let mut on = None;
        let mut fields = Vec::new();
        // The first rule a node breaks is the one it is refused with.
        let mut refused: Option<String> = None;
        for (name, value) in entries {
            let Some(operator) = name.strip_prefix('$') else {
                fields.push(Selected::from_entry(name, value)?);
                continue;
            };
            let read = match (operator, value) {
                ("args", Value::Map(sent)) => {
                    args = sent.clone();
                    true
                }
                ("field", Value::Text(name)) => match Name::parse(name) {
                    Ok(name) => {
                        target = Some(name);
                        true
                    }
                    Err(_) => {
                        refused.get_or_insert_with(|| "invalid field name".into());
                        continue;
                    }
                },
                ("at", Value::Int(index)) => {
                    at = u64::try_from(*index).ok();
                    at.is_some()
                }
                ("slice", window) => {
                    slice = Slice::from_value(window);
                    slice.is_some()
                }
                ("on", Value::Map(branches)) => {
                    on = Some(Selected::from_entries(branches)?);
                    true
                }
                _ => false,
            };
            if !read {
                refused.get_or_insert_with(|| format!("bad operator `${operator}`"));
            }
        }
        let part = match (at, slice) {
            (Some(_), Some(_)) => {
                refused.get_or_insert_with(|| "$at and $slice are mutually exclusive".into());
                None
            }
            (Some(index), None) => Some(Part::At(index)),
            (None, Some(slice)) => Some(Part::Slice(slice)),
            (None, None) => None,
        };
        let node = match (on, fields.is_empty()) {
            (Some(branches), true) => Node::On(branches),
            // The answer to `$on` is keyed by variant. A plain key next to it
            // could take the key of the active variant.
            (Some(_), false) => {
                refused.get_or_insert_with(|| "$on and fields are mutually exclusive".into());
                Node::Leaf
            }
            (None, false) => Node::Fields(fields),
            (None, true) => Node::Leaf,
        };
        Ok(match refused {
            Some(reason) => Body::Refused(reason),
            None => Body::Asked(Self {
                target,
                args,
                part,
                node,
            }),
        })
    }

    fn canonical(&self) -> Value {
        let bare = self.args.is_empty()
            && self.target.is_none()
            && self.part.is_none()
            && matches!(self.node, Node::Leaf);
        if bare {
            return Value::Bool(true);
        }
        let mut entries = Vec::new();
        if !self.args.is_empty() {
            entries.push(("$args".into(), Value::Map(self.args.clone()).canonical()));
        }
        if let Some(target) = &self.target {
            entries.push(("$field".into(), Value::Text(target.to_string())));
        }
        let int = |value: u64| Value::Int(i64::try_from(value).unwrap_or(i64::MAX));
        match self.part {
            Some(Part::At(index)) => entries.push(("$at".into(), int(index))),
            Some(Part::Slice(slice)) => entries.push((
                "$slice".into(),
                Value::Array(vec![int(slice.start()), int(slice.end())]),
            )),
            None => {}
        }
        match &self.node {
            Node::Leaf => {}
            Node::Fields(fields) => {
                if let Value::Map(nested) = Selected::canonical_fields(fields) {
                    entries.extend(nested);
                }
            }
            Node::On(branches) => {
                let mut branches = branches
                    .iter()
                    .map(|branch| (branch.key().to_owned(), branch.canonical()))
                    .collect::<Vec<_>>();
                branches.sort_by(|left, right| left.0.cmp(&right.0));
                entries.push(("$on".into(), Value::Map(branches)));
            }
        }
        Value::Map(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

    fn selection(value: &Value) -> Selection {
        Selection::from_value(value).unwrap()
    }

    fn yes() -> Value {
        Value::Bool(true)
    }

    /// The first key of a selection of one field named `pet`.
    fn pet(node: Value) -> Body {
        selection(&map(vec![("pet", node)])).fields()[0]
            .body()
            .clone()
    }

    fn refusal(node: Value) -> String {
        match pet(node) {
            Body::Refused(reason) => reason,
            Body::Asked(asked) => panic!("not refused: {asked:?}"),
        }
    }

    fn asked(node: Value) -> Asked {
        match pet(node) {
            Body::Asked(asked) => asked,
            Body::Refused(reason) => panic!("refused: {reason}"),
        }
    }

    #[test]
    fn the_canonical_form_ignores_the_order_of_keys_arguments_and_branches() {
        let args = |entries| ("$args", map(entries));
        let one = map(vec![
            (
                "add",
                map(vec![
                    args(vec![("a", Value::Int(1)), ("b", Value::Int(2))]),
                    ("id", yes()),
                    (
                        "state",
                        map(vec![(
                            "$on",
                            map(vec![("ready", yes()), ("gone", map(vec![("at", yes())]))]),
                        )]),
                    ),
                ]),
            ),
            ("ping", yes()),
        ]);
        let other = map(vec![
            ("ping", yes()),
            (
                "add",
                map(vec![
                    (
                        "state",
                        map(vec![(
                            "$on",
                            map(vec![("gone", map(vec![("at", yes())])), ("ready", yes())]),
                        )]),
                    ),
                    ("id", yes()),
                    args(vec![("b", Value::Int(2)), ("a", Value::Int(1))]),
                ]),
            ),
        ]);
        assert_ne!(selection(&one), selection(&other));
        assert_eq!(selection(&one).canonical(), selection(&other).canonical());
        // Another argument value, another alias, or another window is another selection.
        let changed = map(vec![("ping", yes()), ("add", map(vec![("id", yes())]))]);
        assert_ne!(selection(&one).canonical(), selection(&changed).canonical());
    }

    #[test]
    fn a_refused_node_is_not_the_same_selection_as_a_whole_one() {
        let whole = map(vec![("pet", yes())]);
        let empty = map(vec![("pet", map(vec![]))]);
        let odd = map(vec![("pet", Value::Int(1))]);
        let forms = [whole, empty, odd].map(|value| selection(&value).canonical());
        assert_ne!(forms[0], forms[1]);
        assert_ne!(forms[0], forms[2]);
        assert_ne!(forms[1], forms[2]);
    }

    #[test]
    fn a_node_that_breaks_a_rule_on_its_own_is_refused() {
        let window = |start, end| Value::Array(vec![Value::Int(start), Value::Int(end)]);
        for (node, reason) in [
            (map(vec![]), "empty selection"),
            (Value::Int(1), "field selection must be true or a map"),
            (Value::Bool(false), "field selection must be true or a map"),
            (map(vec![("$nope", Value::Int(1))]), "bad operator `$nope`"),
            (map(vec![("$args", Value::Int(1))]), "bad operator `$args`"),
            (
                map(vec![("$field", Value::Int(1))]),
                "bad operator `$field`",
            ),
            (
                map(vec![("$field", Value::Text("a.b".into()))]),
                "invalid field name",
            ),
            (map(vec![("$at", Value::Int(-1))]), "bad operator `$at`"),
            (
                map(vec![("$at", Value::Text("0".into()))]),
                "bad operator `$at`",
            ),
            (map(vec![("$slice", window(3, 1))]), "bad operator `$slice`"),
            (
                map(vec![("$slice", window(-1, 1))]),
                "bad operator `$slice`",
            ),
            (map(vec![("$on", yes())]), "bad operator `$on`"),
            (
                map(vec![("$at", Value::Int(0)), ("$slice", window(0, 1))]),
                "$at and $slice are mutually exclusive",
            ),
            (
                map(vec![("$on", map(vec![("ready", yes())])), ("extra", yes())]),
                "$on and fields are mutually exclusive",
            ),
            // The first rule a node breaks names the refusal.
            (
                map(vec![("$nope", yes()), ("$at", Value::Int(-1))]),
                "bad operator `$nope`",
            ),
        ] {
            assert_eq!(refusal(node.clone()), reason, "{node:?}");
        }
    }

    #[test]
    fn a_well_formed_node_holds_its_operators_once() {
        let node = asked(map(vec![
            ("$field", Value::Text("dog".into())),
            ("$args", map(vec![("id", Value::Int(1))])),
            ("$at", Value::Int(2)),
            ("name", yes()),
        ]));
        assert_eq!(node.target().map(Name::as_str), Some("dog"));
        assert_eq!(node.args(), [("id".to_owned(), Value::Int(1))]);
        assert_eq!(node.part(), Some(Part::At(2)));
        let Node::Fields(fields) = node.node() else {
            panic!("fields");
        };
        assert_eq!(fields[0].key(), "name");
        assert_eq!(asked(yes()).node(), &Node::Leaf);
        let sliced = asked(map(vec![(
            "$slice",
            Value::Array(vec![Value::Int(1), Value::Int(4)]),
        )]));
        assert_eq!(sliced.part(), Slice::new(1, 4).map(Part::Slice));
        // `$on` with no branch is still `$on`: the answer is the active variant.
        let on = asked(map(vec![("$on", map(vec![]))]));
        assert_eq!(on.node(), &Node::On(Vec::new()));
    }

    #[test]
    fn a_key_that_is_not_an_identifier_fails_the_envelope_at_any_depth() {
        let code = |value: Value| Selection::from_value(&value).unwrap_err().code();
        assert_eq!(code(map(vec![("a.b", yes())])), ErrorCode::BadSelection);
        assert_eq!(
            code(map(vec![(
                "pet",
                map(vec![("$on", map(vec![("a b", yes())]))])
            )])),
            ErrorCode::BadSelection
        );
        // Also beneath a node that is refused for another reason.
        assert_eq!(
            code(map(vec![(
                "pet",
                map(vec![("$nope", yes()), ("a-b", yes())])
            )])),
            ErrorCode::BadSelection
        );
        // `$root: true` is a selection that names nothing. Anything else is not a selection.
        assert_eq!(code(yes()), ErrorCode::BadSelection);
        assert_eq!(code(Value::Int(1)), ErrorCode::BadRequest);
    }
}
