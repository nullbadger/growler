use std::collections::{HashMap, HashSet};

use crate::schema::{
    error::SchemaError,
    limits::Limits,
    model::{Arg, Builtin, Field, FieldFlags, MemberKind, ResolvedType, TypeDef, TypeId, Variant},
    name::Name,
    parser::{Parser, RawItem, RawMember, TypeExpr},
};

/// A schema that has passed the checker. Field types are resolved.
#[derive(Clone, Debug)]
pub struct Schema {
    types: Vec<TypeDef>,
    by_name: HashMap<Name, TypeId>,
    root: Vec<Field>,
    limits: Limits,
}

impl Schema {
    pub fn parse(source: &str, limits: &Limits) -> Result<Self, SchemaError> {
        let raw = Parser::parse(source)?;
        Self::from_raw(raw.items, limits.clone())
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn root_methods(&self) -> &[Field] {
        &self.root
    }

    pub fn root_method(&self, name: &Name) -> Option<&Field> {
        self.root.iter().find(|field| field.name() == name)
    }

    pub fn get(&self, id: TypeId) -> Option<&TypeDef> {
        match id {
            TypeId::Builtin(_) => None,
            TypeId::Defined(index) => self.types.get(index as usize),
        }
    }

    pub fn lookup(&self, name: &Name) -> Option<TypeId> {
        self.by_name
            .get(name)
            .copied()
            .or_else(|| Builtin::parse(name.as_str()).map(TypeId::Builtin))
    }

    pub fn type_name(&self, id: TypeId) -> String {
        match id {
            TypeId::Builtin(builtin) => builtin.name().to_owned(),
            TypeId::Defined(index) => self.types[index as usize].name().to_string(),
        }
    }

    pub fn types(&self) -> &[TypeDef] {
        &self.types
    }

    pub fn field<'a>(&'a self, id: TypeId, name: &Name) -> Option<&'a Field> {
        self.get(id)?
            .fields()
            .iter()
            .find(|field| field.name() == name)
    }

    pub fn is_object(&self, id: TypeId) -> bool {
        self.get(id).is_some_and(TypeDef::is_object)
    }

    pub fn keys(&self, name: &str) -> Vec<&Field> {
        let Ok(parsed) = Name::parse(name) else {
            return Vec::new();
        };
        let Some(id) = self.lookup(&parsed) else {
            return Vec::new();
        };
        self.get(id)
            .filter(|def| def.is_object())
            .map(|def| def.fields().iter().filter(|field| field.is_key()).collect())
            .unwrap_or_default()
    }

    pub fn is_value(&self, id: TypeId) -> bool {
        match id {
            TypeId::Builtin(_) => true,
            TypeId::Defined(_) => self.get(id).is_some_and(TypeDef::is_value),
        }
    }

    pub fn builtin(&self, id: TypeId) -> Option<Builtin> {
        match id {
            TypeId::Builtin(builtin) => Some(builtin),
            TypeId::Defined(_) => match self.get(id) {
                Some(TypeDef::Scalar { builtin, .. }) => Some(*builtin),
                _ => None,
            },
        }
    }

    pub fn output_only(&self, id: TypeId) -> bool {
        matches!(
            self.get(id),
            Some(TypeDef::Enum {
                output_only: true,
                ..
            })
        )
    }

    fn from_raw(items: Vec<RawItem>, limits: Limits) -> Result<Self, SchemaError> {
        let mut root_methods = None;
        let mut type_items = Vec::new();
        for item in items {
            match item {
                RawItem::Root { methods } => {
                    if root_methods.is_some() {
                        return Err(SchemaError::invalid("duplicate $root"));
                    }
                    root_methods = Some(methods);
                }
                other => type_items.push(other),
            }
        }
        let root_methods =
            root_methods.ok_or_else(|| SchemaError::invalid("schema must declare $root"))?;
        let mut indexes = HashMap::new();
        for item in &type_items {
            let name = Catalog::item_name(item);
            if Builtin::parse(name.as_str()).is_some() {
                return Err(SchemaError::invalid(format!(
                    "`{name}` redeclares a builtin"
                )));
            }
            if indexes.insert(name.clone(), indexes.len() as u32).is_some() {
                return Err(SchemaError::invalid(format!("duplicate type `{name}`")));
            }
        }
        let catalog = Catalog {
            indexes: &indexes,
            limits: &limits,
        };
        let mut types = Vec::with_capacity(type_items.len());
        for item in type_items {
            types.push(catalog.resolve(item)?);
        }
        catalog.mark_output_only(&mut types);
        let root_owner = Name::parse("root").expect("root is a valid name");
        let root = catalog.members(&root_owner, root_methods, false)?;
        let schema = Self {
            types,
            by_name: indexes
                .into_iter()
                .map(|(name, index)| (name, TypeId::Defined(index)))
                .collect(),
            root,
            limits,
        };
        schema.check_root()?;
        schema.check_kinds()?;
        schema.check_arguments()?;
        Ok(schema)
    }

    fn check_root(&self) -> Result<(), SchemaError> {
        if self.root.is_empty() {
            return Err(SchemaError::invalid("$root has no functions"));
        }
        for method in &self.root {
            if !method.is_method() {
                return Err(SchemaError::invalid(format!(
                    "$root.{} must be a function",
                    method.name()
                )));
            }
            if method.is_key() {
                return Err(SchemaError::invalid(format!(
                    "$root.{} @key is only valid on an object field",
                    method.name()
                )));
            }
            self.check_field_annotations(&Name::parse("root").expect("root"), method)?;
        }
        Ok(())
    }

    fn check_kinds(&self) -> Result<(), SchemaError> {
        for ty in &self.types {
            match ty {
                TypeDef::Struct { name, fields } => {
                    for field in fields {
                        self.reject_graph_in_value(name, field)?;
                        self.check_field_annotations(name, field)?;
                    }
                }
                TypeDef::Enum { name, variants, .. } => {
                    for variant in variants {
                        for field in variant.fields() {
                            if field.is_method() {
                                return Err(SchemaError::invalid(format!(
                                    "variant `{name}.{}` cannot declare a method",
                                    variant.name()
                                )));
                            }
                            if field.is_mutate() || field.is_key() {
                                return Err(SchemaError::invalid(format!(
                                    "variant field `{name}.{}.{}` cannot be @mutate or @key",
                                    variant.name(),
                                    field.name()
                                )));
                            }
                            self.check_field_annotations(name, field)?;
                        }
                    }
                }
                TypeDef::Object { name, fields } => {
                    for field in fields {
                        self.check_field_annotations(name, field)?;
                    }
                    self.check_variant_resolvers(name, fields)?;
                }
                TypeDef::Scalar { .. } => {}
            }
        }
        Ok(())
    }

    fn reject_graph_in_value(&self, owner: &Name, field: &Field) -> Result<(), SchemaError> {
        if self.contains_graph(field.ty()) {
            return Err(SchemaError::invalid(format!(
                "struct `{owner}.{}` cannot contain an object or service",
                field.name()
            )));
        }
        if field.is_method() || field.is_batch() || field.is_mutate() || field.is_key() {
            return Err(SchemaError::invalid(format!(
                "struct `{owner}.{}` cannot be a method or carry @batch, @mutate, or @key",
                field.name()
            )));
        }
        Ok(())
    }

    fn contains_graph(&self, ty: &ResolvedType) -> bool {
        self.graph_id(ty.id(), &mut std::collections::HashSet::new())
    }

    fn graph_id(&self, id: TypeId, seen: &mut std::collections::HashSet<u32>) -> bool {
        if self.is_object(id) {
            return true;
        }
        let TypeId::Defined(index) = id else {
            return false;
        };
        if !seen.insert(index) {
            return false;
        }
        let Some(def) = self.get(id) else {
            return false;
        };
        let nested = def.variants().map(|variants| {
            variants
                .iter()
                .flat_map(|variant| variant.fields())
                .collect::<Vec<_>>()
        });
        let fields = nested.unwrap_or_else(|| def.fields().iter().collect());
        fields
            .iter()
            .any(|field| self.graph_id(field.ty().id(), seen))
    }

    fn check_field_annotations(&self, owner: &Name, field: &Field) -> Result<(), SchemaError> {
        if field.ty().list_bound().is_some() && !field.ty().is_list() {
            return Err(SchemaError::invalid(format!(
                "`{owner}.{}` is @bounded but is not a list",
                field.name()
            )));
        }
        if let Some(Some(bound)) = field.ty().list_bound() {
            if bound > self.limits.slice_max {
                return Err(SchemaError::invalid(format!(
                    "`{owner}.{}` @bounded({bound}) exceeds the slice max {}",
                    field.name(),
                    self.limits.slice_max
                )));
            }
        }
        if field.is_batch() && field.ty().is_list() {
            return Err(SchemaError::invalid(format!(
                "`{owner}.{}` cannot be @batch on a list",
                field.name()
            )));
        }
        if field.is_mutate() && !field.is_method() {
            return Err(SchemaError::invalid(format!(
                "`{owner}.{}` is @mutate but is not a method",
                field.name()
            )));
        }
        if field.is_key()
            && (field.is_method()
                || field.ty().is_list()
                || field.ty().is_optional()
                || self.is_object(field.ty().id()))
        {
            return Err(SchemaError::invalid(format!(
                "`{owner}.{}` @key must be a required value field",
                field.name()
            )));
        }
        Ok(())
    }

    fn check_arguments(&self) -> Result<(), SchemaError> {
        let root = Name::parse("root").expect("root is a valid name");
        for field in &self.root {
            self.check_argument_names(&root, field)?;
            for arg in field.args() {
                self.check_argument(&root, field.name(), arg)?;
            }
        }
        for ty in &self.types {
            for field in ty.fields() {
                self.check_argument_names(ty.name(), field)?;
                for arg in field.args() {
                    self.check_argument(ty.name(), field.name(), arg)?;
                }
            }
            if let TypeDef::Enum { name, variants, .. } = ty {
                for variant in variants {
                    for field in variant.fields() {
                        for arg in field.args() {
                            self.check_argument(name, field.name(), arg)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn check_argument_names(&self, owner: &Name, field: &Field) -> Result<(), SchemaError> {
        let mut seen = HashSet::new();
        for arg in field.args() {
            if !seen.insert(arg.name().clone()) {
                return Err(SchemaError::invalid(format!(
                    "`{owner}.{}` declares argument `{}` twice",
                    field.name(),
                    arg.name()
                )));
            }
        }
        Ok(())
    }

    fn check_argument(&self, owner: &Name, method: &Name, arg: &Arg) -> Result<(), SchemaError> {
        if self.contains_graph(arg.ty()) {
            return Err(SchemaError::invalid(format!(
                "`{owner}.{method}` argument `{}` cannot be an object or service",
                arg.name()
            )));
        }
        if self.output_only(arg.ty().id()) {
            return Err(SchemaError::invalid(format!(
                "`{owner}.{method}` argument `{}` uses an output-only enum",
                arg.name()
            )));
        }
        if let Some(default) = arg.default() {
            self.check_default(owner, method, arg, default)?;
        }
        Ok(())
    }

    fn check_variant_resolvers(&self, owner: &Name, fields: &[Field]) -> Result<(), SchemaError> {
        let mut seen: HashMap<&str, TypeId> = HashMap::new();
        for field in fields {
            let Some(variants) = self.get(field.ty().id()).and_then(TypeDef::variants) else {
                continue;
            };
            for variant in variants {
                for item in variant.fields() {
                    if !self.is_object(item.ty().id()) && !item.ty().is_list() {
                        continue;
                    }
                    if item.ty().is_list() && !self.is_object(item.ty().id()) {
                        continue;
                    }
                    if !self.is_object(item.ty().id()) {
                        continue;
                    }
                    if fields.iter().any(|member| member.name() == item.name()) {
                        return Err(SchemaError::invalid(format!(
                            "`{owner}` already has `{}`, which is also a variant field",
                            item.name()
                        )));
                    }
                    if let Some(previous) = seen.insert(item.name().as_str(), item.ty().id()) {
                        if previous != item.ty().id() {
                            return Err(SchemaError::invalid(format!(
                                "`{owner}` variant field `{}` has conflicting types",
                                item.name()
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn check_default(
        &self,
        owner: &Name,
        method: &Name,
        arg: &Arg,
        default: &crate::schema::Literal,
    ) -> Result<(), SchemaError> {
        let ok = matches!(
            (self.builtin(arg.ty().id()), default),
            (Some(Builtin::Bool), crate::schema::Literal::Bool(_))
                | (
                    Some(Builtin::Int | Builtin::Timestamp),
                    crate::schema::Literal::Int(_)
                )
                | (Some(Builtin::Float), crate::schema::Literal::Float(_))
                | (Some(Builtin::String), crate::schema::Literal::Text(_))
        );
        if ok {
            Ok(())
        } else {
            Err(SchemaError::invalid(format!(
                "`{owner}.{method}` argument `{}` has a default of the wrong type",
                arg.name()
            )))
        }
    }
}

struct Catalog<'a> {
    indexes: &'a HashMap<Name, u32>,
    limits: &'a Limits,
}

impl Catalog<'_> {
    fn item_name(item: &RawItem) -> &Name {
        match item {
            RawItem::Scalar { name, .. }
            | RawItem::Enum { name, .. }
            | RawItem::Struct { name, .. }
            | RawItem::Object { name, .. } => name,
            RawItem::Root { .. } => unreachable!("$root is not a named type"),
        }
    }

    fn resolve(&self, item: RawItem) -> Result<TypeDef, SchemaError> {
        match item {
            RawItem::Scalar { name, builtin } => Ok(TypeDef::Scalar { name, builtin }),
            RawItem::Enum { name, variants } => {
                let variants = variants
                    .into_iter()
                    .map(|variant| {
                        let fields = self.members(&variant.name, variant.fields, true)?;
                        Ok(Variant::new(variant.name, fields))
                    })
                    .collect::<Result<Vec<_>, SchemaError>>()?;
                Ok(TypeDef::Enum {
                    name,
                    variants,
                    output_only: false,
                })
            }
            RawItem::Struct { name, fields } => Ok(TypeDef::Struct {
                fields: self.members(&name, fields, false)?,
                name,
            }),
            RawItem::Object { name, fields } => Ok(TypeDef::Object {
                fields: self.members(&name, fields, false)?,
                name,
            }),
            RawItem::Root { .. } => Err(SchemaError::invalid("$root is not a named type")),
        }
    }

    fn mark_output_only(&self, types: &mut [TypeDef]) {
        let mut changed = true;
        while changed {
            changed = false;
            let marked: HashSet<u32> = types
                .iter()
                .enumerate()
                .filter(|(_, ty)| {
                    ty.is_object()
                        || matches!(
                            ty,
                            TypeDef::Enum {
                                output_only: true,
                                ..
                            }
                        )
                })
                .map(|(index, _)| u32::try_from(index).expect("schema fits in u32"))
                .collect();
            for ty in types.iter_mut() {
                let TypeDef::Enum {
                    variants,
                    output_only,
                    ..
                } = ty
                else {
                    continue;
                };
                if *output_only {
                    continue;
                }
                let hit = variants.iter().any(|variant| {
                    variant.fields().iter().any(|field| {
                        matches!(field.ty().id(), TypeId::Defined(id) if marked.contains(&id))
                    })
                });
                if hit {
                    *output_only = true;
                    changed = true;
                }
            }
        }
    }

    fn members(
        &self,
        owner: &Name,
        members: Vec<RawMember>,
        variant: bool,
    ) -> Result<Vec<Field>, SchemaError> {
        let mut seen = HashMap::new();
        let mut fields = Vec::new();
        for member in members {
            if seen.insert(member.name.clone(), ()).is_some() {
                return Err(SchemaError::invalid(format!(
                    "`{owner}` declares `{}` twice",
                    member.name
                )));
            }
            if variant && member.mutate {
                return Err(SchemaError::invalid(format!(
                    "variant field `{owner}.{}` cannot be @mutate",
                    member.name
                )));
            }
            let ty = self.expr(owner, &member.name, &member.ty, member.bounded)?;
            let args = member
                .args
                .into_iter()
                .map(|arg| {
                    let ty = self.expr(owner, &arg.name, &arg.ty, None)?;
                    Ok(Arg::new(arg.name, ty, arg.default))
                })
                .collect::<Result<Vec<_>, SchemaError>>()?;
            fields.push(Field::new(
                member.name,
                ty,
                args,
                if member.method {
                    MemberKind::Method
                } else {
                    MemberKind::Field
                },
                FieldFlags {
                    batch: member.batch,
                    mutate: member.mutate,
                    key: member.key,
                },
            ));
        }
        Ok(fields)
    }

    fn expr(
        &self,
        owner: &Name,
        field: &Name,
        expr: &TypeExpr,
        bound: Option<u32>,
    ) -> Result<ResolvedType, SchemaError> {
        match expr {
            TypeExpr::Named { name, optional } => {
                if bound.is_some() {
                    return Err(SchemaError::invalid(format!(
                        "`{owner}.{field}` is @bounded but `{name}` is not a list"
                    )));
                }
                Ok(ResolvedType::named(self.lookup(name)?, *optional))
            }
            TypeExpr::List { inner, optional } => {
                if let Some(bound) = bound {
                    if bound > self.limits.slice_max {
                        return Err(SchemaError::invalid(format!(
                            "`{owner}.{field}` @bounded({bound}) exceeds the slice max {}",
                            self.limits.slice_max
                        )));
                    }
                }
                let TypeExpr::Named {
                    name,
                    optional: inner_optional,
                } = inner.as_ref()
                else {
                    return Err(SchemaError::invalid(format!(
                        "`{owner}.{field}` nests lists; v0 allows one list layer"
                    )));
                };
                if *inner_optional {
                    return Err(SchemaError::invalid(format!(
                    "`{owner}.{field}` has an optional list element; make the list optional instead"
                )));
                }
                Ok(ResolvedType::list(self.lookup(name)?, *optional, bound))
            }
        }
    }

    fn lookup(&self, name: &Name) -> Result<TypeId, SchemaError> {
        if let Some(builtin) = Builtin::parse(name.as_str()) {
            return Ok(TypeId::Builtin(builtin));
        }
        self.indexes
            .get(name)
            .copied()
            .map(TypeId::Defined)
            .ok_or_else(|| SchemaError::invalid(format!("unknown type `{name}`")))
    }
}

#[cfg(test)]
mod tests {
    use super::Schema;
    use crate::schema::Limits;

    fn library() -> Schema {
        let source = r#"
            scalar Id = bytes
            object Person { id: Id @key name: string }
            enum BookState { available checkedOut { by: Person due: timestamp } }
            object Book { id: Id @key title: string state: BookState }
            $root { book(id: Id) -> Book }
        "#;
        Schema::parse(source, &Limits::new()).expect("worked schema")
    }

    #[test]
    fn parses_worked_schema() {
        let schema = library();
        assert!(!schema.root_methods().is_empty());
        let book_state = schema
            .lookup(&crate::schema::Name::parse("BookState").unwrap())
            .unwrap();
        assert!(schema.output_only(book_state));
    }

    #[test]
    fn rejects_struct_holding_an_object() {
        let source = r#"
            scalar Id = bytes
            object Book { id: Id title: string }
            struct Page { item: Book }
            $root { get(id: Id) -> Book }
        "#;
        let error = Schema::parse(source, &Limits::new()).unwrap_err();
        assert!(error.to_string().contains("cannot contain an object"));
    }

    #[test]
    fn key_marks_object_fields_and_rejects_methods() {
        let source = r#"
            object Book { id: int @key title: string }
            $root { find(id: int) -> Book }
        "#;
        let schema = Schema::parse(source, &Limits::new()).unwrap();
        let book = schema
            .lookup(&crate::schema::Name::parse("Book").unwrap())
            .unwrap();
        let id = schema
            .field(book, &crate::schema::Name::parse("id").unwrap())
            .unwrap();
        assert!(id.is_key());
        assert!(schema.print().contains("id: int @key"));
        let method = r#"
            object Book { id: int title: string }
            $root { find(id: int) -> Book @key }
        "#;
        assert!(Schema::parse(method, &Limits::new())
            .unwrap_err()
            .to_string()
            .contains("@key is only valid on an object field"));
    }

    #[test]
    fn rejects_lookup_and_sensitive() {
        let lookup = r#"
            object Book { id: int title: string }
            $root { find(id: int) -> Book @lookup }
        "#;
        let sensitive = r#"
            object Book { id: int title: string @sensitive }
            $root { find(id: int) -> Book }
        "#;
        assert!(Schema::parse(lookup, &Limits::new())
            .unwrap_err()
            .to_string()
            .contains("unknown annotation `@lookup`"));
        assert!(Schema::parse(sensitive, &Limits::new())
            .unwrap_err()
            .to_string()
            .contains("unknown annotation `@sensitive`"));
    }

    #[test]
    fn rejects_nested_object_in_an_argument() {
        let source = r#"
            object Person { id: int name: string }
            enum Inner { person { person: Person } }
            enum Outer { wrap { inner: Inner } }
            struct Box { who: Inner }
            $root { add(x: Outer, box: Box) -> bool }
        "#;
        let error = Schema::parse(source, &Limits::new()).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("output-only") || message.contains("cannot contain an object"),
            "{message}"
        );
    }

    #[test]
    fn rejects_a_repeated_variant_name() {
        let source = r#"
            enum Role { guest guest }
            $root { ping() -> bool }
        "#;
        let error = Schema::parse(source, &Limits::new()).unwrap_err();
        assert!(error.to_string().contains("twice"), "{error}");
    }

    #[test]
    fn accepts_scalar_defaults_and_variant_batch() {
        let source = r#"
            object Person { id: int name: string }
            enum State { ready checkedOut { by: Person @batch } }
            object Book { id: int state: State }
            $root { add(name: string = "ada", limit: int = 20, flag: bool = true) -> Book }
        "#;
        assert!(Schema::parse(source, &Limits::new()).is_ok());
        let bad = r#"
            $root { add(name: string = 1) -> bool }
        "#;
        assert!(Schema::parse(bad, &Limits::new()).is_err());
    }

    #[test]
    fn rejects_a_repeated_argument_name() {
        let source = r#"
            $root { ping(id: int, id: int) -> bool }
        "#;
        let error = Schema::parse(source, &Limits::new()).unwrap_err();
        assert!(error.to_string().contains("twice"));
    }
}
