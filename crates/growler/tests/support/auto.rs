//! A resolver that answers any field of any schema with a plausible value,
//! one that spoils those answers, and the check that a response is legal.
//!
//! The fuzz smoke test and the `execute` fuzz target drive the executor with
//! them, so random selections reach the executor and not only the decoder.

use growler::exec::{self, FieldCall, Output, Parent, Resolve, Window};
use growler::schema::{
    Bound, Builtin, Field, Limits, Name, ResolvedType, Schema, TypeDef, TypeId, Variant,
};
use growler::wire::selection::{Asked, Body, Node, Part, Selected};
use growler::wire::{Codec, ErrorCode, Request, Response, Value};

/// Every kind of node the executor binds: scalars, a scalar alias, unit and
/// data enums, structs with lists, keyed objects, a scope, bounded and
/// unbounded lists, `@batch`, and `@mutate`.
pub const SCHEMA: &str = r#"
    scalar Sku = string
    enum Color { red green }
    struct Tag { label: string weights: list<int> @bounded(3) color: Color }
    enum Kind { plain boxed { inner: Node, tags: list<Tag> @bounded(2) } }
    object Node {
      id: int @key
      name: string
      sku: Sku
      seen: timestamp?
      blob: bytes
      ratio: float
      kind: Kind
      tag: Tag
      children: list<Node>
      pinned: list<Node> @bounded(2)
      rename(to: string = "x", tag: Tag?) -> Node @mutate
      peer(id: int) -> Node @batch
    }
    object Area { find(id: int) -> Node? list() -> list<Node> @bounded(4) }
    $root { node(id: int) -> Node area() -> Area nodes() -> list<Node> }
"#;

pub struct Auto<'a> {
    pub schema: &'a Schema,
    pub calls: u64,
}

impl Resolve for Auto<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.calls += 1;
        let Some(field) = self.field(call) else {
            return Err(exec::Error::new(ErrorCode::NotFound, "field"));
        };
        // Some calls fail, so error slots are bound too.
        if self.calls % 7 == 0 {
            return Err(exec::Error::new(ErrorCode::NotFound, "gone"));
        }
        call.ctx().watch(b"auto");
        let ty = field.ty();
        if ty.is_optional() && self.calls % 5 == 0 {
            return Ok(Output::Null);
        }
        let Some(bound) = ty.list_bound() else {
            return Ok(self.one(ty.id(), self.calls, 0));
        };
        // An unbounded list resolver loads its window. A bounded one returns the list.
        let len = match bound {
            Bound::Unbounded => call.window().map_or(0, Window::limit).min(3),
            Bound::AtMost(bound) => u64::from(bound).min(3),
        };
        Ok(Output::List(
            (0..len)
                .map(|index| self.one(ty.id(), self.calls + index, 0))
                .collect(),
        ))
    }
}

impl<'a> Auto<'a> {
    pub fn new(schema: &'a Schema) -> Self {
        Self { schema, calls: 0 }
    }

    fn field(&self, call: &FieldCall) -> Option<&'a Field> {
        let schema = self.schema;
        let name = Name::parse(call.field_name()).ok()?;
        let owner = match call.parent() {
            Parent::Root => return schema.root_method(&name),
            Parent::Scope(ty) | Parent::Entity { ty, .. } => ty,
        };
        let id = schema.lookup(&Name::parse(owner).ok()?)?;
        schema.field(id, &name).or_else(|| {
            // An object-typed variant field resolves on the object that holds the enum.
            schema.get(id)?.fields().iter().find_map(|member| {
                schema
                    .get(member.ty().id())?
                    .variants()?
                    .iter()
                    .flat_map(|variant| variant.fields())
                    .find(|field| field.name() == &name)
            })
        })
    }

    fn one(&self, id: TypeId, seed: u64, depth: u32) -> Output {
        if depth > 6 {
            return Output::Null;
        }
        if let Some(builtin) = self.schema.builtin(id) {
            return Output::Scalar(match builtin {
                Builtin::Bool => Value::Bool(seed % 2 == 0),
                Builtin::Int | Builtin::Timestamp => Value::Int(seed as i64 - 3),
                Builtin::Float => Value::Float(seed as f64 / 2.0),
                Builtin::String => Value::Text(format!("s{seed}")),
                Builtin::Bytes => Value::Bytes(vec![seed as u8; (seed % 4) as usize]),
            });
        }
        match self.schema.get(id) {
            Some(TypeDef::Object { fields, .. }) => Output::Object {
                key: Some(Value::Int(seed as i64)),
                filled: self.members(fields, seed, depth),
            },
            Some(TypeDef::Struct { fields, .. }) => Output::Struct(
                self.members(fields, seed, depth)
                    .into_iter()
                    .map(|(name, value)| (name, value.into_wire()))
                    .collect(),
            ),
            Some(TypeDef::Enum { variants, .. }) => {
                let variant = &variants[(seed as usize) % variants.len()];
                if !self.schema.is_data_enum(id) {
                    return Output::Scalar(Value::Text(variant.name().to_string()));
                }
                Output::Enum {
                    tag: variant.name().to_string(),
                    body: self.members(variant.fields(), seed, depth),
                }
            }
            _ => Output::Null,
        }
    }

    /// Value members are always filled. An object member is filled for every
    /// other record, and left to its resolver for the rest.
    fn members(&self, fields: &[Field], seed: u64, depth: u32) -> Vec<(String, Output)> {
        fields
            .iter()
            .filter(|field| !field.is_method())
            .filter(|field| self.schema.is_value(field.ty().id()) || (depth < 2 && seed % 2 == 0))
            .map(|field| {
                (
                    field.name().to_string(),
                    self.member(field.ty(), seed, depth + 1),
                )
            })
            .collect()
    }

    fn member(&self, ty: &ResolvedType, seed: u64, depth: u32) -> Output {
        if ty.is_optional() && seed % 3 == 0 {
            return Output::Null;
        }
        match ty.list_bound() {
            None => self.one(ty.id(), seed, depth),
            Some(bound) => {
                let len = match bound {
                    Bound::Unbounded => 2,
                    Bound::AtMost(bound) => u64::from(bound).min(2),
                };
                Output::List(
                    (0..len)
                        .map(|index| self.one(ty.id(), seed + index, depth))
                        .collect(),
                )
            }
        }
    }
}

/// Names a spoiled answer uses for its keys and tags: members of [`SCHEMA`],
/// and text that is not a name at all.
const NAMES: &[&str] = &[
    "id", "name", "sku", "seen", "blob", "ratio", "kind", "tag", "children", "pinned", "label",
    "weights", "color", "inner", "tags", "plain", "boxed", "red", "green", "nope", "$error",
    "$root", "", "a b", "a.b",
];

/// A resolver that cannot be trusted. It takes the plausible answer and
/// spoils it: a scalar of another kind, a key that comes twice, a key the
/// schema does not have, a tag that is not a name, a null key, a value of the
/// wrong shape. Whatever it returns, the engine must answer with a legal
/// document.
pub struct Hostile<'a> {
    auto: Auto<'a>,
    state: u64,
}

impl Resolve for Hostile<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        if self.next(16) == 0 {
            return Err(self.error());
        }
        let honest = self.auto.resolve(call).await?;
        Ok(self.spoil(honest, 0))
    }
}

impl<'a> Hostile<'a> {
    pub fn new(schema: &'a Schema, seed: u64) -> Self {
        Self {
            auto: Auto::new(schema),
            state: seed | 1,
        }
    }

    fn next(&mut self, bound: u64) -> u64 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        self.state % bound
    }

    fn name(&mut self) -> String {
        NAMES[self.next(NAMES.len() as u64) as usize].to_owned()
    }

    fn error(&mut self) -> exec::Error {
        let code = [
            ErrorCode::NotFound,
            ErrorCode::Internal,
            ErrorCode::Conflict,
        ][self.next(3) as usize];
        let details = (0..self.next(4))
            .map(|_| (self.name(), self.name()))
            .collect::<Vec<_>>();
        exec::Error::new(code, self.name()).with_details(details)
    }

    fn spoil(&mut self, output: Output, depth: u32) -> Output {
        if self.next(12) == 0 {
            return self.junk(depth);
        }
        match output {
            Output::Scalar(value) if self.next(8) == 0 => {
                let _ = value;
                Output::Scalar(self.value(depth))
            }
            Output::Struct(fields) => {
                let mut out = Vec::new();
                for (name, value) in fields {
                    if self.next(8) == 0 {
                        out.push((name.clone(), self.value(depth + 1)));
                    }
                    // A list of the right items, and more of them than any bound allows.
                    let value = match value {
                        Value::Array(items) if self.next(4) == 0 => Value::Array(
                            items
                                .iter()
                                .cycle()
                                .take(items.len() * 5)
                                .cloned()
                                .collect(),
                        ),
                        other => other,
                    };
                    out.push((name, value));
                }
                if self.next(8) == 0 {
                    out.push((self.name(), self.value(depth + 1)));
                }
                Output::Struct(out)
            }
            Output::Enum { tag, body } => Output::Enum {
                tag: if self.next(8) == 0 { self.name() } else { tag },
                body: self.spoil_members(body, depth),
            },
            Output::Object { key, filled } => Output::Object {
                key: match self.next(12) {
                    0 => Some(Value::Null),
                    1 => None,
                    _ => key,
                },
                filled: self.spoil_members(filled, depth),
            },
            // The right items, and more of them than the window or the bound allows.
            Output::List(items) if self.next(6) == 0 => Output::List(
                items
                    .iter()
                    .cycle()
                    .take(items.len() * 40)
                    .cloned()
                    .collect(),
            ),
            Output::List(items) => Output::List(
                items
                    .into_iter()
                    .map(|item| self.spoil(item, depth + 1))
                    .collect(),
            ),
            other => other,
        }
    }

    fn spoil_members(
        &mut self,
        members: Vec<(String, Output)>,
        depth: u32,
    ) -> Vec<(String, Output)> {
        let mut out = Vec::new();
        for (name, value) in members {
            if self.next(10) == 0 {
                out.push((name.clone(), self.junk(depth + 1)));
            }
            let value = self.spoil(value, depth + 1);
            out.push((name, value));
        }
        if self.next(10) == 0 {
            out.push((self.name(), self.junk(depth + 1)));
        }
        out
    }

    /// An output that has nothing to do with what was asked.
    fn junk(&mut self, depth: u32) -> Output {
        match self.next(if depth > 3 { 4 } else { 9 }) {
            0 => Output::Null,
            1 | 2 => Output::Scalar(self.value(depth)),
            3 => Output::Scope,
            4 => Output::Error(self.error()),
            5 => Output::Struct(
                (0..self.next(5))
                    .map(|_| (self.name(), self.value(depth + 1)))
                    .collect(),
            ),
            6 => Output::Enum {
                tag: self.name(),
                body: self.junk_members(depth),
            },
            7 => Output::Object {
                key: [None, Some(Value::Null), Some(Value::Int(1))][self.next(3) as usize].clone(),
                filled: self.junk_members(depth),
            },
            _ => Output::List((0..self.next(5)).map(|_| self.junk(depth + 1)).collect()),
        }
    }

    fn junk_members(&mut self, depth: u32) -> Vec<(String, Output)> {
        (0..self.next(5))
            .map(|_| (self.name(), self.junk(depth + 1)))
            .collect()
    }

    fn value(&mut self, depth: u32) -> Value {
        match self.next(if depth > 3 { 6 } else { 8 }) {
            0 => Value::Null,
            1 => Value::Bool(true),
            2 => Value::Int(self.next(9) as i64 - 4),
            3 => Value::Float(0.5),
            4 => Value::Text(self.name()),
            5 => Value::Bytes(vec![1, 2]),
            6 => Value::Array((0..self.next(6)).map(|_| self.value(depth + 1)).collect()),
            _ => Value::Map(
                (0..self.next(4))
                    .map(|_| (self.name(), self.value(depth + 1)))
                    .collect(),
            ),
        }
    }
}

/// Fail unless `response` is a document the protocol allows.
///
/// It fits the response limit of `codec`. The project's own decoder reads it
/// back, so no map holds a key twice. Every key of its data is an identifier,
/// and every `$error` is a code of the protocol, a text, and text details.
pub fn assert_legal(codec: &Codec, response: &Response) {
    let bytes = codec
        .encode_response(response)
        .expect("a response within the response limit");
    // A response is larger and nests deeper than a request may.
    let reader = Codec::new(Limits {
        request_bytes: usize::MAX,
        cbor_depth: 1024,
        ..Limits::new()
    });
    let decoded = reader
        .decode_value(&bytes)
        .unwrap_or_else(|error| panic!("{error} in {response:?}"));
    let Some(data) = response.data() else {
        return;
    };
    assert_eq!(decoded.map_get("data"), Some(data));
    let Value::Map(top) = data else {
        panic!("data is not a map: {data:?}");
    };
    for (key, value) in top {
        assert!(key == "$root" || key == "__schema", "data key `{key}`");
        legal(value);
    }
}

fn legal(value: &Value) {
    match value {
        Value::Map(entries) => {
            if let [(key, body)] = entries.as_slice() {
                if key == "$error" {
                    return legal_error(body);
                }
            }
            for (key, value) in entries {
                assert!(Name::is_valid(key), "key `{key}` in {entries:?}");
                legal(value);
            }
        }
        Value::Array(items) => items.iter().for_each(legal),
        _ => {}
    }
}

fn legal_error(body: &Value) {
    let Value::Map(entries) = body else {
        panic!("$error is not a map: {body:?}");
    };
    for (key, value) in entries {
        match (key.as_str(), value) {
            ("code", Value::Text(code)) => {
                assert!(ErrorCode::parse(code).is_some(), "code `{code}`");
            }
            ("message", Value::Text(_)) => {}
            ("details", Value::Map(details)) => {
                assert!(!details.is_empty(), "empty details");
                for (_, detail) in details {
                    assert!(matches!(detail, Value::Text(_)), "detail {detail:?}");
                }
            }
            other => panic!("$error holds {other:?}"),
        }
    }
    assert!(body.map_get("code").is_some() && body.map_get("message").is_some());
}

/// Fail unless the data of `response` has the types `schema` declares for
/// what `request` selects.
///
/// This reads the selection, the schema, and the answer side by side, and
/// shares no code with the checker or the executor. A slot is an error, or
/// null, or a value of its type: a built-in of the right kind, a list within
/// its window, a struct with declared members only, an enum under the name
/// of a variant. Every selected key has its slot, in selection order.
pub fn assert_typed(schema: &Schema, request: &Request, response: &Response) {
    let Some(root) = response.data().and_then(|data| data.map_get("$root")) else {
        return;
    };
    if !is_error(root) {
        Typed { schema }.fields(&Members::Root, request.select().fields(), root);
    }
}

fn is_error(value: &Value) -> bool {
    matches!(value, Value::Map(entries) if matches!(entries.as_slice(), [(key, _)] if key == "$error"))
}

/// A slot that holds no value to check.
fn is_empty(value: &Value) -> bool {
    matches!(value, Value::Null) || is_error(value)
}

fn is_builtin(value: &Value, builtin: Builtin) -> bool {
    match builtin {
        Builtin::Bool => matches!(value, Value::Bool(_)),
        Builtin::Int | Builtin::Timestamp => matches!(value, Value::Int(_)),
        Builtin::Float => matches!(value, Value::Float(_) | Value::Int(_)),
        Builtin::String => matches!(value, Value::Text(_)),
        Builtin::Bytes => matches!(value, Value::Bytes(_)),
    }
}

fn entries(value: &Value) -> &[(String, Value)] {
    match value {
        Value::Map(entries) => entries,
        other => panic!("not a map: {other:?}"),
    }
}

fn asked(selected: &Selected) -> &Asked {
    match selected.body() {
        Body::Asked(asked) => asked,
        Body::Refused(reason) => {
            panic!(
                "`{}` was refused ({reason}) and has a value",
                selected.key()
            )
        }
    }
}

fn selected_fields(selected: &Selected) -> &[Selected] {
    match asked(selected).node() {
        Node::Fields(fields) => fields,
        other => panic!("`{}` has fields, and selects {other:?}", selected.key()),
    }
}

/// Where the members a selection names are declared.
enum Members<'a> {
    Root,
    Type(TypeId),
    Variant(&'a Variant),
}

struct Typed<'a> {
    schema: &'a Schema,
}

impl Typed<'_> {
    fn fields(&self, members: &Members<'_>, selected: &[Selected], value: &Value) {
        let slots = entries(value);
        assert_eq!(
            slots.len(),
            selected.len(),
            "{selected:?} answered {value:?}"
        );
        for (selected, (key, slot)) in selected.iter().zip(slots) {
            assert_eq!(key, selected.key(), "keys follow the selection");
            if is_error(slot) {
                continue;
            }
            let name = selected.schema_name();
            let field = match members {
                Members::Root => self.schema.root_method(name),
                Members::Type(id) => self.schema.field(*id, name),
                Members::Variant(variant) => {
                    variant.fields().iter().find(|field| field.name() == name)
                }
            };
            let field = field.unwrap_or_else(|| panic!("`{name}` is not declared and has a value"));
            self.member(field.ty(), asked(selected), slot);
        }
    }

    fn member(&self, ty: &ResolvedType, asked: &Asked, slot: &Value) {
        if is_empty(slot) {
            return;
        }
        let limit = match (ty.list_bound(), asked.part()) {
            (None, None) | (Some(_), Some(Part::At(_))) => {
                return self.one(ty.id(), asked.node(), slot);
            }
            (None, Some(part)) => panic!("{part:?} on a value that is not a list: {slot:?}"),
            (Some(_), Some(Part::Slice(slice))) => slice.len(),
            (Some(Bound::AtMost(bound)), None) => u64::from(bound),
            (Some(Bound::Unbounded), None) => {
                panic!("an unbounded list answered whole: {slot:?}")
            }
        };
        let Value::Array(items) = slot else {
            panic!("a list is not an array: {slot:?}");
        };
        assert!(
            items.len() as u64 <= limit,
            "{} items in a window of {limit}",
            items.len()
        );
        for item in items.iter().filter(|item| !is_empty(item)) {
            self.one(ty.id(), asked.node(), item);
        }
    }

    fn one(&self, id: TypeId, node: &Node, slot: &Value) {
        if let Some(builtin) = self.schema.builtin(id) {
            assert!(matches!(node, Node::Leaf), "fields of a scalar: {slot:?}");
            assert!(is_builtin(slot, builtin), "{slot:?} is not {builtin:?}");
            return;
        }
        match (self.schema.get(id).expect("a type of this schema"), node) {
            (TypeDef::Object { .. } | TypeDef::Struct { .. }, Node::Fields(selected)) => {
                self.fields(&Members::Type(id), selected, slot);
            }
            (TypeDef::Struct { fields, .. }, Node::Leaf) => self.whole_members(fields, slot),
            (TypeDef::Enum { variants, .. }, node) => self.variant(variants, node, slot),
            (def, node) => panic!("{} selected with {node:?} answered {slot:?}", def.name()),
        }
    }

    /// An enum by its selection: the tag, the active variant of `$on`, or one slot per path.
    fn variant(&self, variants: &[Variant], node: &Node, slot: &Value) {
        let known = |name: &str| {
            variants
                .iter()
                .find(|variant| variant.name().as_str() == name)
        };
        let data = variants.iter().any(|variant| !variant.fields().is_empty());
        match node {
            Node::Leaf => {
                assert!(
                    matches!(slot, Value::Text(tag) if Name::is_valid(tag)),
                    "a tag is the name of a variant: {slot:?}"
                );
            }
            Node::On(branches) if data => {
                let slots = entries(slot);
                let active = slots.iter().filter(|(_, body)| !is_error(body)).count();
                assert!(
                    active <= 1 && !slots.is_empty(),
                    "one variant is active: {slot:?}"
                );
                for (key, body) in slots.iter().filter(|(_, body)| !is_empty(body)) {
                    let branch = branches.iter().find(|branch| branch.key() == key);
                    let branch =
                        branch.unwrap_or_else(|| panic!("`{key}` was not listed and has fields"));
                    let variant = known(key).expect("fields of a variant the schema declares");
                    self.fields(&Members::Variant(variant), selected_fields(branch), body);
                }
            }
            Node::Fields(paths) if data => {
                let slots = entries(slot);
                assert_eq!(slots.len(), paths.len(), "{paths:?} answered {slot:?}");
                for (path, (key, body)) in paths.iter().zip(slots) {
                    assert_eq!(key, path.key(), "keys follow the selection");
                    if is_empty(body) {
                        continue;
                    }
                    let variant = known(path.schema_name().as_str()).expect("a declared variant");
                    self.fields(&Members::Variant(variant), selected_fields(path), body);
                }
            }
            other => panic!("an enum selected with {other:?} answered {slot:?}"),
        }
    }

    /// A struct selected with `true`: declared members only, each of its type.
    fn whole_members(&self, fields: &[Field], value: &Value) {
        for (key, member) in entries(value) {
            let field = fields.iter().find(|field| field.name().as_str() == key);
            let field = field.unwrap_or_else(|| panic!("`{key}` is not declared and was sent"));
            if is_empty(member) {
                continue;
            }
            match (field.ty().list_bound(), member) {
                (None, member) => self.whole(field.ty().id(), member),
                (Some(bound), Value::Array(items)) => {
                    assert!(
                        bound.admits(items.len()),
                        "{} items over {bound:?}",
                        items.len()
                    );
                    for item in items {
                        self.whole(field.ty().id(), item);
                    }
                }
                (Some(_), other) => panic!("a list is not an array: {other:?}"),
            }
        }
    }

    fn whole(&self, id: TypeId, value: &Value) {
        if is_empty(value) {
            return;
        }
        if let Some(builtin) = self.schema.builtin(id) {
            assert!(is_builtin(value, builtin), "{value:?} is not {builtin:?}");
            return;
        }
        match self.schema.get(id).expect("a type of this schema") {
            TypeDef::Struct { fields, .. } => self.whole_members(fields, value),
            TypeDef::Enum { variants, .. } => {
                let data = variants.iter().any(|variant| !variant.fields().is_empty());
                match value {
                    Value::Text(tag) if !data => assert!(Name::is_valid(tag), "tag `{tag}`"),
                    Value::Map(one) if data && one.len() == 1 => {
                        let (tag, body) = &one[0];
                        assert!(Name::is_valid(tag), "tag `{tag}`");
                        let variant = variants
                            .iter()
                            .find(|variant| variant.name().as_str() == tag);
                        match (variant, body) {
                            (_, Value::Null) => {}
                            (Some(variant), body) => self.whole_members(variant.fields(), body),
                            (None, body) => panic!("an unknown variant keeps no fields: {body:?}"),
                        }
                    }
                    other => panic!("not an enum value: {other:?}"),
                }
            }
            other => panic!("{} inside a value: {value:?}", other.name()),
        }
    }
}
