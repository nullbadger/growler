//! Bind resolver output to the shape the checker chose, then queue its children.

use super::{Anchor, Body, Input, Source, Walk};
use crate::exec::{Authorize, Error, ObjectKey, Output, Parent, Resolve};
use crate::schema::{Bound, Field, Name, ResolvedType, TypeDef, TypeId, Variant};
use crate::wire::{
    selection::{
        plan::{self, Branch, BranchBody, Planned, Select, Shape, Variants},
        Window,
    },
    ErrorCode, Value,
};
use std::sync::Arc;

/// The members of a record by name. Shared, so that several keys can select
/// one member without a copy being made before it is bound.
type Members = Vec<(String, Arc<Output>)>;

fn share(filled: Vec<(String, Output)>) -> Members {
    filled
        .into_iter()
        .map(|(name, value)| (name, Arc::new(value)))
        .collect()
}

fn held(members: &Members, child: &Planned) -> Option<Arc<Output>> {
    let field = &child.field()?.declared;
    // A record cannot answer a method, which may take arguments or perform a write.
    if field.is_method() {
        return None;
    }
    let name = field.name().as_str();
    members
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| Arc::clone(value))
}

impl<'a, R: Resolve, A: Authorize> Walk<'a, R, A> {
    /// Bind a value to the selection of one key. Lists are windowed here, in one place.
    pub(super) fn bind(&mut self, input: Input, field: &'a plan::Field, anchor: &Anchor) -> Body {
        // A held value is copied only when bound. Each copy is weighed before the next.
        let loaded = matches!(input, Input::Loaded(_));
        let output = match input {
            Input::Held(value) => Arc::unwrap_or_clone(value),
            Input::Loaded(output) => output,
        };
        match output {
            Output::Null | Output::Scalar(Value::Null) => return self.null(),
            Output::Error(error) => return self.error(&error),
            _ => {}
        }
        let (window, bound, each) = match &field.select {
            Select::One(shape) => return self.bind_one(output, shape, anchor),
            Select::List {
                window,
                bound,
                each,
            } => (*window, *bound, each),
        };
        let items = match output {
            Output::List(items) => items,
            Output::Scalar(Value::Array(items)) => items.into_iter().map(Output::Scalar).collect(),
            _ => return self.mismatch("a list"),
        };
        let items = if loaded && bound == Bound::Unbounded {
            // An unbounded list resolver was given the window. It loads that and no more.
            if items.len() as u64 > window.limit() {
                return self.error(&Error::new(
                    ErrorCode::Internal,
                    "list resolver returned more than its window",
                ));
            }
            items
        } else {
            // A `@bounded` resolver and a parent record hold the whole list.
            if !bound.admits(items.len()) {
                return self.error(&Error::new(ErrorCode::Internal, "bounded list"));
            }
            window.of(items)
        };
        if matches!(window, Window::At(_)) {
            return match items.into_iter().next() {
                Some(item) => self.bind_one(item, each, anchor),
                None => self.error(&Error::new(ErrorCode::OutOfRange, "index")),
            };
        }
        let mut ids = Vec::with_capacity(items.len());
        for item in items {
            if self.oversize() {
                break;
            }
            let frame = self.item();
            let body = self.bind_one(item, each, anchor);
            self.frames[frame].body = body;
            ids.push(frame);
        }
        self.list(ids)
    }

    fn bind_one(&mut self, output: Output, shape: &'a Shape, anchor: &Anchor) -> Body {
        match output {
            Output::Null | Output::Scalar(Value::Null) => return self.null(),
            Output::Error(error) => return self.error(&error),
            _ => {}
        }
        match shape {
            Shape::Object { name, id, fields } => self.bind_object(output, name, *id, fields),
            Shape::WholeStruct(id) => match output {
                Output::Struct(fields) | Output::Scalar(Value::Map(fields)) => {
                    let value = self.whole(Value::Map(fields), *id, &anchor.parent);
                    self.scalar(value)
                }
                _ => self.mismatch("a struct"),
            },
            Shape::Fields(children) => self.bind_struct(output, children, anchor),
            Shape::Enum(variants) => self.bind_enum(output, variants, anchor),
            Shape::Scalar(builtin) => match output {
                Output::Scalar(value) if value.is(*builtin) => self.scalar(value),
                _ => self.mismatch("the scalar the schema declares"),
            },
        }
    }

    fn bind_object(
        &mut self,
        output: Output,
        name: &Name,
        id: TypeId,
        children: &'a [Planned],
    ) -> Body {
        let schema = self.setup.schema;
        let ty = name.to_string();
        match output {
            Output::Scope if !schema.is_keyed(id) => {
                let anchor = Anchor {
                    parent: Parent::Scope(ty),
                    record: None,
                };
                let ids = children
                    .iter()
                    .map(|child| self.enqueue(child, &anchor, Source::Resolver))
                    .collect();
                self.map(ids)
            }
            Output::Object { key, filled } => {
                // Only an object the schema gives a `@key` is addressed by one.
                let key = match key.filter(|_| schema.is_keyed(id)) {
                    None => None,
                    Some(value) => match ObjectKey::checked(schema, id, value) {
                        Some(key) => Some(key),
                        None => return self.mismatch("an object with its declared key"),
                    },
                };
                let keyed = key.is_some();
                // A resolver on this object, or on one of its variants, needs the record.
                let wanted = keyed
                    && children.iter().any(|child| {
                        child.field().is_some_and(|field| {
                            field.declared.is_method()
                                || !filled
                                    .iter()
                                    .any(|(name, _)| name == field.declared.name().as_str())
                                || schema.output_only(field.declared.ty().id())
                        })
                    });
                let record = wanted.then(|| {
                    Arc::new(Output::Object {
                        key: key.as_ref().map(|key| key.value().clone()),
                        filled: filled.clone(),
                    })
                });
                let anchor = Anchor {
                    parent: Parent::Entity { ty, key },
                    record,
                };
                let members = share(filled);
                let ids = children
                    .iter()
                    .map(|child| {
                        let source = match held(&members, child) {
                            Some(value) => Source::Held(value),
                            None if keyed => Source::Resolver,
                            None => Source::Unaddressable,
                        };
                        self.enqueue(child, &anchor, source)
                    })
                    .collect();
                self.map(ids)
            }
            _ => self.mismatch("an object"),
        }
    }

    fn bind_struct(&mut self, output: Output, children: &'a [Planned], anchor: &Anchor) -> Body {
        let fields = match output {
            Output::Struct(fields) | Output::Scalar(Value::Map(fields)) => fields,
            _ => return self.mismatch("a struct"),
        };
        let members = fields
            .into_iter()
            .map(|(key, value)| (key, Arc::new(Output::Scalar(value))))
            .collect::<Members>();
        let ids = children
            .iter()
            .map(|child| {
                let source = held(&members, child).map_or(Source::Missing, Source::Held);
                self.enqueue(child, anchor, source)
            })
            .collect();
        self.map(ids)
    }

    fn bind_enum(&mut self, output: Output, variants: &'a Variants, anchor: &Anchor) -> Body {
        let (tag, body) = match output {
            Output::Enum { tag, body } => (tag, body),
            Output::Scalar(Value::Text(tag)) => (tag, Vec::new()),
            Output::Scalar(Value::Map(mut entries)) if entries.len() == 1 => match entries.pop() {
                Some((tag, Value::Null)) => (tag, Vec::new()),
                Some((tag, Value::Map(fields))) => (
                    tag,
                    fields
                        .into_iter()
                        .map(|(key, value)| (key, Output::Scalar(value)))
                        .collect(),
                ),
                _ => return self.mismatch("an enum"),
            },
            _ => return self.mismatch("an enum"),
        };
        // The tag is sent as the name of a variant: as a value, or as a key
        // of the response. A variant the schema does not know is kept.
        if !Name::is_valid(&tag) {
            return self.mismatch("an enum");
        }
        match variants {
            // `true` on an enum is its tag, never its fields.
            Variants::Tag => self.scalar(Value::Text(tag)),
            // `$on` renders the active variant, listed or not, and reports
            // refused branches. A branch key is its variant, so the active
            // variant and a refused branch of another one never share a key.
            Variants::On(branches) => {
                let members = share(body);
                let mut ids = Vec::new();
                match branches.iter().find(|branch| branch.variant == tag) {
                    Some(branch) => ids.push(self.bind_branch(branch, &members, anchor)),
                    None => {
                        let null = self.null();
                        ids.push(self.leaf(tag.clone(), null));
                    }
                }
                for branch in branches.iter().filter(|branch| branch.variant != tag) {
                    if let BranchBody::Refused(refused) = &branch.body {
                        let body = self.error(&refused.into());
                        ids.push(self.leaf(branch.key.clone(), body));
                    }
                }
                self.map(ids)
            }
            // Path access renders every named branch. Another variant is `conflict`.
            Variants::Paths(branches) => {
                let members = share(body);
                let mut ids = Vec::with_capacity(branches.len());
                for branch in branches {
                    let failed = matches!(branch.body, BranchBody::Refused(_));
                    ids.push(if failed || branch.variant == tag {
                        self.bind_branch(branch, &members, anchor)
                    } else {
                        let body = self.error(&Error::new(ErrorCode::Conflict, "variant"));
                        self.leaf(branch.key.clone(), body)
                    });
                }
                self.map(ids)
            }
        }
    }

    /// One branch of the active variant, or a refused branch.
    fn bind_branch(&mut self, branch: &'a Branch, members: &Members, anchor: &Anchor) -> usize {
        let frame = self.frame(branch.key.clone());
        let content = match &branch.body {
            BranchBody::Refused(refused) => self.error(&refused.into()),
            BranchBody::Tag => self.null(),
            BranchBody::Fields(children) => {
                let schema = self.setup.schema;
                let addressable = matches!(&anchor.parent, Parent::Entity { key: Some(_), .. });
                let ids = children
                    .iter()
                    .map(|child| {
                        // An object-typed variant field the record did not fill is a
                        // resolver on the owning object, under the field's name.
                        let resolver = addressable
                            && child
                                .field()
                                .is_some_and(|field| schema.is_object(field.declared.ty().id()));
                        let source = match held(members, child) {
                            Some(value) => Source::Held(value),
                            None if resolver => Source::Resolver,
                            None => Source::Missing,
                        };
                        self.enqueue(child, anchor, source)
                    })
                    .collect();
                self.map(ids)
            }
        };
        self.frames[frame].body = content;
        frame
    }

    /// A value selected with `true`, rebuilt against its schema type. Every
    /// member is put to the authorizer, every list is held to its bound, and
    /// every scalar is the built-in the schema declares. What the type cannot
    /// hold is a slot error in its place.
    fn whole(&mut self, value: Value, id: TypeId, parent: &Parent) -> Value {
        let schema = self.setup.schema;
        if let Some(builtin) = schema.builtin(id) {
            return if value.is(builtin) {
                value
            } else {
                self.misfit()
            };
        }
        match (schema.get(id), value) {
            (Some(TypeDef::Struct { fields, .. }), Value::Map(entries)) => {
                Value::Map(self.whole_members(fields, entries, parent))
            }
            (Some(TypeDef::Enum { variants, .. }), value) => {
                self.whole_enum(variants, value, parent)
            }
            _ => self.misfit(),
        }
    }

    /// An enum inside a whole value: text for a unit enum, a map of one key
    /// for a data enum.
    fn whole_enum(&mut self, variants: &[Variant], value: Value, parent: &Parent) -> Value {
        let data = variants.iter().any(|variant| !variant.fields().is_empty());
        match value {
            Value::Text(tag) if !data && Name::is_valid(&tag) => Value::Text(tag),
            Value::Map(mut entries) if data && entries.len() == 1 => {
                let Some((tag, body)) = entries.pop().filter(|(tag, _)| Name::is_valid(tag)) else {
                    return self.misfit();
                };
                let variant = variants
                    .iter()
                    .find(|variant| variant.name().as_str() == tag);
                let body = match (variant, body) {
                    (Some(variant), Value::Map(fields)) => {
                        Value::Map(self.whole_members(variant.fields(), fields, parent))
                    }
                    // A variant the schema does not know keeps its name and loses its fields.
                    _ => Value::Null,
                };
                Value::Map(vec![(tag, body)])
            }
            _ => self.misfit(),
        }
    }

    fn whole_typed(&mut self, value: Value, ty: &ResolvedType, parent: &Parent) -> Value {
        if matches!(value, Value::Null) {
            return value;
        }
        let Some(bound) = ty.list_bound() else {
            return self.whole(value, ty.id(), parent);
        };
        let Value::Array(items) = value else {
            return self.inline(Error::new(ErrorCode::Internal, "list"));
        };
        if !bound.admits(items.len()) {
            return self.inline(Error::new(ErrorCode::Internal, "bounded list"));
        }
        Value::Array(
            items
                .into_iter()
                .map(|item| self.whole(item, ty.id(), parent))
                .collect(),
        )
    }

    fn whole_members(
        &mut self,
        fields: &[Field],
        entries: Vec<(String, Value)>,
        parent: &Parent,
    ) -> Vec<(String, Value)> {
        let mut out: Vec<(String, Value)> = Vec::with_capacity(entries.len().min(fields.len()));
        for (name, item) in entries {
            // A member the schema does not declare cannot be authorized. It is not sent.
            let Some(field) = fields.iter().find(|field| field.name().as_str() == name) else {
                continue;
            };
            // A map holds a key once. The first value of a member is the one that is sent.
            if out.iter().any(|(key, _)| *key == name) {
                continue;
            }
            let allowed = self
                .setup
                .authorizer
                .allow(self.setup.caller, field, parent);
            let value = match allowed {
                Err(error) => self.inline(error),
                Ok(()) => self.whole_typed(item, field.ty(), parent),
            };
            out.push((name, value));
        }
        out
    }

    /// The resolver returned something its schema type cannot hold.
    fn misfit(&mut self) -> Value {
        self.inline(Error::new(
            ErrorCode::Internal,
            "resolver output is not the value the schema declares",
        ))
    }

    /// A slot error inside a whole value.
    fn inline(&mut self, error: Error) -> Value {
        self.errors = true;
        error.wire()
    }
}
