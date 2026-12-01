use crate::schema::{Arg, Builtin, Field, Name, ResolvedType, Schema, TypeDef, TypeId};

use crate::wire::{
    error::{ErrorCode, WireError},
    selection::{Node, Selected, Slice},
    value::WireValue,
    Request,
};

/// A selection that has passed envelope checks. Slot failures are retained.
#[derive(Clone, Debug)]
pub struct CheckedSelection {
    live: bool,
    slots: Vec<SlotFailure>,
}

impl CheckedSelection {
    pub fn is_live(&self) -> bool {
        self.live
    }

    pub fn slots(&self) -> &[SlotFailure] {
        &self.slots
    }

    pub fn is_clean(&self) -> bool {
        self.slots.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotFailure {
    path: String,
    message: String,
}

impl SlotFailure {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

pub struct SelectionChecker<'a> {
    schema: &'a Schema,
}

impl<'a> SelectionChecker<'a> {
    pub fn new(schema: &'a Schema) -> Self {
        Self { schema }
    }

    pub fn check(&self, request: &Request) -> Result<CheckedSelection, WireError> {
        if request.select().fields().is_empty() {
            return Err(WireError::envelope(
                ErrorCode::BadSelection,
                "empty selection",
            ));
        }
        let mut walk = Walk {
            schema: self.schema,
            slots: Vec::new(),
            nodes: 0,
            mutate: false,
            cost: 0,
        };
        walk.fields(Scope::Root, request.select().fields(), 1, 0, String::new())?;
        if walk.mutate && request.idempotency().is_none() {
            // Allowed. The client must not retry. The key is optional.
        }
        if request.idempotency().is_some() && !walk.mutate {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "idempotency requires a @mutate method",
            ));
        }
        if request.live() && walk.mutate {
            return Err(WireError::envelope(
                ErrorCode::BadSelection,
                "a live request cannot contain @mutate",
            ));
        }
        if walk.cost > u64::from(self.schema.limits().cost) {
            return Err(WireError::envelope(
                ErrorCode::BadSelection,
                format!(
                    "selection cost {} exceeds {}",
                    walk.cost,
                    self.schema.limits().cost
                ),
            ));
        }
        if request.live() && walk.cost > u64::from(self.schema.limits().live_cost) {
            return Err(WireError::envelope(
                ErrorCode::BadSelection,
                format!(
                    "live selection cost {} exceeds {}",
                    walk.cost,
                    self.schema.limits().live_cost
                ),
            ));
        }
        Ok(CheckedSelection {
            live: request.live(),
            slots: walk.slots,
        })
    }
}

struct Walk<'a> {
    schema: &'a Schema,
    slots: Vec<SlotFailure>,
    nodes: u32,
    mutate: bool,
    cost: u64,
}

impl Walk<'_> {
    fn fields(
        &mut self,
        parent: Scope,
        fields: &[Selected],
        window: u64,
        depth: u32,
        path: String,
    ) -> Result<(), WireError> {
        if depth > self.schema.limits().selection_depth {
            return Err(WireError::envelope(
                ErrorCode::BadSelection,
                "selection is too deep",
            ));
        }
        for selected in fields {
            self.field(parent, selected, window, depth, &path)?;
        }
        Ok(())
    }

    fn field(
        &mut self,
        parent: Scope,
        selected: &Selected,
        window: u64,
        depth: u32,
        path: &str,
    ) -> Result<(), WireError> {
        self.nodes += 1;
        if self.nodes > self.schema.limits().selection_nodes {
            return Err(WireError::envelope(
                ErrorCode::BadSelection,
                "selection has too many nodes",
            ));
        }
        let here = self.path(path, selected.key());
        if let Some(message) = selected.failure() {
            self.cost = self.cost.saturating_add(window);
            self.fail(&here, message);
            return Ok(());
        }
        let Some(name) = Name::parse(selected.schema_name()).ok() else {
            self.fail(&here, "invalid field name");
            return Ok(());
        };
        let Some(field) = self.lookup(parent, &name).cloned() else {
            self.fail(&here, "unknown field");
            return Ok(());
        };
        if field.is_mutate() {
            self.mutate = true;
        }
        self.check_args(&here, &field, selected);
        self.known(&field, selected, window, depth, &here)
    }

    fn known(
        &mut self,
        field: &Field,
        selected: &Selected,
        window: u64,
        depth: u32,
        here: &str,
    ) -> Result<(), WireError> {
        let own = self.list_window(field, selected, here);
        let next_window = window.saturating_mul(own);
        self.cost = self.cost.saturating_add(next_window);
        self.descend(field, selected, next_window, depth, here)
    }

    fn check_args(&mut self, path: &str, field: &Field, selected: &Selected) {
        if !field.is_method() && !selected.args().is_empty() {
            self.fail(path, "$args is not valid on a field");
            return;
        }
        for (name, _) in selected.args() {
            if !field.args().iter().any(|arg| arg.name().as_str() == name) {
                self.fail(path, &format!("unknown argument `{name}`"));
            }
        }
        for arg in field.args() {
            if arg.is_required()
                && !selected
                    .args()
                    .iter()
                    .any(|(name, _)| name == arg.name().as_str())
            {
                self.fail(path, &format!("missing argument `{}`", arg.name()));
            }
        }
        for (name, value) in selected.args() {
            let Some(arg) = field.args().iter().find(|arg| arg.name().as_str() == name) else {
                continue;
            };
            if !self.value_matches(arg, value) {
                self.fail(path, &format!("argument `{name}` has the wrong type"));
            }
        }
    }

    fn value_matches(&self, arg: &Arg, value: &WireValue) -> bool {
        self.ty_matches(arg.ty(), value)
    }

    fn ty_matches(&self, ty: &ResolvedType, value: &WireValue) -> bool {
        if matches!(value, WireValue::Null) {
            return ty.is_optional();
        }
        if ty.is_list() {
            let WireValue::Array(items) = value else {
                return false;
            };
            return items.iter().all(|item| self.id_matches(ty.id(), item));
        }
        self.id_matches(ty.id(), value)
    }

    fn id_matches(&self, id: TypeId, value: &WireValue) -> bool {
        if let Some(builtin) = self.schema.builtin(id) {
            return match builtin {
                Builtin::Bool => matches!(value, WireValue::Bool(_)),
                Builtin::Int | Builtin::Timestamp => matches!(value, WireValue::Int(_)),
                Builtin::Float => matches!(value, WireValue::Float(_) | WireValue::Int(_)),
                Builtin::String => matches!(value, WireValue::Text(_)),
                Builtin::Bytes => matches!(value, WireValue::Bytes(_)),
            };
        }
        let Some(def) = self.schema.get(id) else {
            return false;
        };
        match def {
            TypeDef::Scalar { builtin, .. } => match builtin {
                Builtin::Bool => matches!(value, WireValue::Bool(_)),
                Builtin::Int | Builtin::Timestamp => matches!(value, WireValue::Int(_)),
                Builtin::Float => matches!(value, WireValue::Float(_) | WireValue::Int(_)),
                Builtin::String => matches!(value, WireValue::Text(_)),
                Builtin::Bytes => matches!(value, WireValue::Bytes(_)),
            },
            TypeDef::Enum { variants, .. } => self.enum_matches(variants, value),
            TypeDef::Struct { fields, .. } => self.fields_match(fields, value),
            TypeDef::Object { .. } => false,
        }
    }

    fn enum_matches(&self, variants: &[crate::schema::Variant], value: &WireValue) -> bool {
        let data = variants.iter().any(|variant| !variant.fields().is_empty());
        if !data {
            let WireValue::Text(text) = value else {
                return false;
            };
            return variants
                .iter()
                .any(|variant| variant.name().as_str() == text);
        }
        let WireValue::Map(entries) = value else {
            return false;
        };
        if entries.len() != 1 {
            return false;
        }
        let (name, body) = &entries[0];
        let Some(variant) = variants
            .iter()
            .find(|variant| variant.name().as_str() == name)
        else {
            return false;
        };
        if variant.fields().is_empty() {
            return matches!(body, WireValue::Null);
        }
        self.fields_match(variant.fields(), body)
    }

    fn fields_match(&self, fields: &[Field], value: &WireValue) -> bool {
        let WireValue::Map(entries) = value else {
            return false;
        };
        if entries
            .iter()
            .any(|(key, _)| fields.iter().all(|field| field.name().as_str() != key))
        {
            return false;
        }
        for field in fields {
            let found = entries.iter().find(|(key, _)| key == field.name().as_str());
            match found {
                None => {
                    if !field.ty().is_optional() {
                        return false;
                    }
                }
                Some((_, value)) if !self.ty_matches(field.ty(), value) => return false,
                Some(_) => {}
            }
        }
        true
    }

    fn list_window(&mut self, field: &Field, selected: &Selected, path: &str) -> u64 {
        let Some(bound) = field.ty().list_bound() else {
            if selected.at().is_some() || selected.slice().is_some() {
                self.fail(path, "index operator on a non-list");
            }
            return 1;
        };
        match (selected.at(), selected.slice()) {
            (Some(_), Some(_)) => {
                self.fail(path, "$at and $slice are mutually exclusive");
                1
            }
            (Some(_), None) => 1,
            (None, Some(slice)) => self.slice_window(slice, path),
            (None, None) => match bound {
                Some(bound) => u64::from(bound),
                None => {
                    self.fail(path, "unbounded list");
                    1
                }
            },
        }
    }

    fn slice_window(&mut self, slice: Slice, path: &str) -> u64 {
        let len = slice.len();
        if len > u64::from(self.schema.limits().slice_max) {
            self.fail(path, "slice is longer than the maximum");
            return 1;
        }
        len
    }

    fn descend(
        &mut self,
        field: &Field,
        selected: &Selected,
        window: u64,
        depth: u32,
        path: &str,
    ) -> Result<(), WireError> {
        if !selected.on().is_empty() {
            if field.ty().is_list() {
                self.fail(path, "$on is not legal on a list");
            } else if !self.is_data_enum(field.ty().id()) {
                self.fail(path, "$on is only valid on a data enum");
            } else {
                self.check_on(field.ty().id(), selected, window, depth, path)?;
            }
        }
        match selected.node() {
            Node::Leaf => {
                if self.schema.is_object(field.ty().id()) {
                    self.fail(path, "object selections must name fields");
                }
            }
            Node::Fields(children) => {
                if children.is_empty()
                    && selected.on().is_empty()
                    && selected.at().is_none()
                    && selected.slice().is_none()
                {
                    self.fail(path, "empty selection");
                }
                self.fields(
                    Scope::Type(field.ty().id()),
                    children,
                    window,
                    depth + 1,
                    path.to_owned(),
                )?;
            }
        }
        Ok(())
    }

    fn check_on(
        &mut self,
        id: TypeId,
        selected: &Selected,
        window: u64,
        depth: u32,
        path: &str,
    ) -> Result<(), WireError> {
        let Some(variants) = self.schema.get(id).and_then(TypeDef::variants) else {
            self.fail(path, "$on is only valid on a data enum");
            return Ok(());
        };
        if !self.is_data_enum(id) {
            self.fail(path, "$on is only valid on a data enum");
            return Ok(());
        }
        for (name, branch) in selected.on() {
            if !variants
                .iter()
                .any(|variant| variant.name().as_str() == name)
            {
                self.fail(&self.path(path, name), "unknown variant");
                continue;
            }
            let variant = variants
                .iter()
                .find(|variant| variant.name().as_str() == name)
                .expect("variant was found");
            if variant.fields().is_empty() && !matches!(branch.node(), Node::Leaf) {
                self.fail(&self.path(path, name), "unit variant has no fields");
            }
            if let Node::Fields(children) = branch.node() {
                for child in children {
                    let child_path = self.path(&self.path(path, name), child.key());
                    let Some(field) = variant
                        .fields()
                        .iter()
                        .find(|field| field.name().as_str() == child.schema_name())
                    else {
                        self.nodes = self.nodes.saturating_add(1);
                        self.fail(&child_path, "unknown variant field");
                        continue;
                    };
                    self.nodes = self.nodes.saturating_add(1);
                    if self.nodes > self.schema.limits().selection_nodes {
                        return Err(WireError::envelope(
                            ErrorCode::BadSelection,
                            "selection has too many nodes",
                        ));
                    }
                    self.check_args(&child_path, field, child);
                    self.known(field, child, window, depth, &child_path)?;
                }
            }
        }
        Ok(())
    }

    fn is_data_enum(&self, id: TypeId) -> bool {
        self.schema
            .get(id)
            .and_then(TypeDef::variants)
            .is_some_and(|variants| variants.iter().any(|variant| !variant.fields().is_empty()))
    }

    fn path(&self, parent: &str, key: &str) -> String {
        if parent.is_empty() {
            key.to_owned()
        } else {
            format!("{parent}.{key}")
        }
    }

    fn lookup(&self, parent: Scope, name: &Name) -> Option<&Field> {
        match parent {
            Scope::Root => self.schema.root_method(name),
            Scope::Type(id) => self.schema.field(id, name),
        }
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Root,
    Type(TypeId),
}

impl Walk<'_> {
    fn fail(&mut self, path: &str, message: &str) {
        self.slots.push(SlotFailure {
            path: path.to_owned(),
            message: message.to_owned(),
        });
    }
}
