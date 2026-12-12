use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use crate::schema::{
    error::Error,
    limits::Limits,
    model::{
        Arg, Bound, Builtin, Field, Index, Literal, MemberKind, Owner, ResolvedType, TypeDef,
        TypeId, Variant,
    },
    name::Name,
    parser::{Parser, RawItem, RawMember, RawType, TypeExpr},
};

/// A schema that has passed the checker. Field types are resolved.
///
/// A schema does not change. Cloning it is cheap: clones share one schema.
#[derive(Clone, Debug)]
pub struct Schema {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    types: Vec<TypeDef>,
    by_name: HashMap<Name, TypeId>,
    root: Vec<Field>,
    limits: Limits,
}

impl Schema {
    /// Read schema text and check it. `limits` become the limits of every call against this schema.
    pub fn parse(source: &str, limits: &Limits) -> Result<Self, Error> {
        let raw = Parser::parse(source)?;
        Self::from_raw(raw.items, limits.clone())
    }

    /// The limits this schema was built with.
    pub fn limits(&self) -> &Limits {
        &self.inner.limits
    }

    /// The functions of `$root`, in declaration order.
    pub fn root_methods(&self) -> &[Field] {
        &self.inner.root
    }

    /// One function of `$root`.
    pub fn root_method(&self, name: &Name) -> Option<&Field> {
        self.inner.root.iter().find(|field| field.name() == name)
    }

    /// The definition of a declared type. `None` for a built-in.
    pub fn get(&self, id: TypeId) -> Option<&TypeDef> {
        match id {
            TypeId::Builtin(_) => None,
            TypeId::Defined(index) => self.inner.types.get(index.0 as usize),
        }
    }

    /// The id of a declared type or a built-in, by name.
    pub fn lookup(&self, name: &Name) -> Option<TypeId> {
        self.inner
            .by_name
            .get(name)
            .copied()
            .or_else(|| Builtin::parse(name.as_str()).map(TypeId::Builtin))
    }

    /// Every declared type, in declaration order.
    pub fn types(&self) -> &[TypeDef] {
        &self.inner.types
    }

    /// A member of a struct or an object, by name.
    pub fn field<'a>(&'a self, id: TypeId, name: &Name) -> Option<&'a Field> {
        self.get(id)?
            .fields()
            .iter()
            .find(|field| field.name() == name)
    }

    /// True for an object type.
    pub fn is_object(&self, id: TypeId) -> bool {
        self.get(id).is_some_and(TypeDef::is_object)
    }

    /// True when the object type declares at least one `@key` field.
    pub fn is_keyed(&self, id: TypeId) -> bool {
        self.get(id)
            .filter(|def| def.is_object())
            .is_some_and(|def| def.fields().iter().any(Field::is_key))
    }

    /// True for a built-in, a scalar, an enum, or a struct: anything that is not an object.
    pub fn is_value(&self, id: TypeId) -> bool {
        match id {
            TypeId::Builtin(_) => true,
            TypeId::Defined(_) => self.get(id).is_some_and(TypeDef::is_value),
        }
    }

    /// The built-in behind a built-in or a named scalar.
    pub fn builtin(&self, id: TypeId) -> Option<Builtin> {
        match id {
            TypeId::Builtin(builtin) => Some(builtin),
            TypeId::Defined(_) => match self.get(id) {
                Some(TypeDef::Scalar { builtin, .. }) => Some(*builtin),
                _ => None,
            },
        }
    }

    /// True for an enum with at least one variant that has fields.
    pub fn is_data_enum(&self, id: TypeId) -> bool {
        self.get(id)
            .and_then(TypeDef::variants)
            .is_some_and(|variants| variants.iter().any(|variant| !variant.fields().is_empty()))
    }

    /// True for an enum that holds an object and so cannot be an argument.
    pub fn output_only(&self, id: TypeId) -> bool {
        matches!(
            self.get(id),
            Some(TypeDef::Enum {
                output_only: true,
                ..
            })
        )
    }

    fn from_raw(items: Vec<RawItem>, limits: Limits) -> Result<Self, Error> {
        let mut root_methods = None;
        let mut type_items = Vec::new();
        for item in items {
            match item {
                RawItem::Root { methods } => {
                    if root_methods.is_some() {
                        return Err(Error::invalid("duplicate $root"));
                    }
                    root_methods = Some(methods);
                }
                RawItem::Type(ty) => type_items.push(ty),
            }
        }
        let root_methods =
            root_methods.ok_or_else(|| Error::invalid("schema must declare $root"))?;
        let mut indexes = HashMap::new();
        for item in &type_items {
            let name = item.name();
            if Builtin::parse(name.as_str()).is_some() || name.as_str() == "list" {
                return Err(Error::invalid(format!("`{name}` redeclares a builtin")));
            }
            let index = u32::try_from(indexes.len())
                .map_err(|_| Error::invalid("schema has too many types"))?;
            if indexes.insert(name.clone(), Index(index)).is_some() {
                return Err(Error::invalid(format!("duplicate type `{name}`")));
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
        let root = catalog.members(&Owner::Root, root_methods, Site::Root)?;
        let schema = Self {
            inner: Arc::new(Inner {
                types,
                by_name: indexes
                    .into_iter()
                    .map(|(name, index)| (name, TypeId::Defined(index)))
                    .collect(),
                root,
                limits,
            }),
        };
        schema.check_root()?;
        schema.check_kinds()?;
        schema.check_arguments()?;
        Ok(schema)
    }

    fn check_root(&self) -> Result<(), Error> {
        if self.inner.root.is_empty() {
            return Err(Error::invalid("$root has no functions"));
        }
        for method in &self.inner.root {
            if !method.is_method() {
                return Err(Error::invalid(format!(
                    "$root.{} must be a function",
                    method.name()
                )));
            }
            if method.name().as_str() == "__schema" {
                return Err(Error::invalid(
                    "$root.__schema is reserved for introspection",
                ));
            }
            self.check_field_annotations(method)?;
        }
        Ok(())
    }

    fn check_kinds(&self) -> Result<(), Error> {
        for ty in &self.inner.types {
            match ty {
                TypeDef::Struct { name, fields } => {
                    for field in fields {
                        self.reject_graph_in_value(name, field)?;
                        self.check_field_annotations(field)?;
                        // A struct can be selected whole, so its lists must carry their own bound.
                        if field.ty().list_bound() == Some(Bound::Unbounded) {
                            return Err(Error::invalid(format!(
                                "struct `{name}.{}` is a list and must be @bounded",
                                field.name()
                            )));
                        }
                    }
                }
                TypeDef::Enum { name, variants, .. } => {
                    for variant in variants {
                        for field in variant.fields() {
                            if field.is_method() {
                                return Err(Error::invalid(format!(
                                    "variant `{name}.{}` cannot declare a method",
                                    variant.name()
                                )));
                            }
                            if field.is_key() {
                                return Err(Error::invalid(format!(
                                    "variant field `{name}.{}.{}` cannot be @mutate or @key",
                                    variant.name(),
                                    field.name()
                                )));
                            }
                            self.check_field_annotations(field)?;
                            // A struct that holds this enum can be selected whole.
                            if field.ty().list_bound() == Some(Bound::Unbounded)
                                && !self.is_object(field.ty().id())
                            {
                                return Err(Error::invalid(format!(
                                    "variant field `{name}.{}.{}` is a list of values and must be @bounded",
                                    variant.name(),
                                    field.name()
                                )));
                            }
                        }
                    }
                }
                TypeDef::Object { name, fields } => {
                    for field in fields {
                        self.check_field_annotations(field)?;
                    }
                    self.check_variant_resolvers(name, fields)?;
                }
                TypeDef::Scalar { .. } => {}
            }
        }
        Ok(())
    }

    fn reject_graph_in_value(&self, owner: &Name, field: &Field) -> Result<(), Error> {
        if self.contains_graph(field.ty()) {
            return Err(Error::invalid(format!(
                "struct `{owner}.{}` cannot contain an object or service",
                field.name()
            )));
        }
        if field.is_method() || field.is_batch() || field.is_key() {
            return Err(plain_field(owner, field.name()));
        }
        Ok(())
    }

    fn contains_graph(&self, ty: &ResolvedType) -> bool {
        self.graph_id(ty.id(), &mut HashSet::new())
    }

    fn graph_id(&self, id: TypeId, seen: &mut HashSet<Index>) -> bool {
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

    fn check_field_annotations(&self, field: &Field) -> Result<(), Error> {
        let owner = field.owner();
        if let Some(Bound::AtMost(bound)) = field.ty().list_bound() {
            if bound > self.inner.limits.slice_max {
                return Err(Error::invalid(format!(
                    "`{owner}.{}` @bounded({bound}) exceeds the slice max {}",
                    field.name(),
                    self.inner.limits.slice_max
                )));
            }
        }
        if field.is_batch() && field.ty().is_list() {
            return Err(Error::invalid(format!(
                "`{owner}.{}` cannot be @batch on a list",
                field.name()
            )));
        }
        if field.is_key()
            && (field.ty().is_list() || field.ty().is_optional() || self.is_object(field.ty().id()))
        {
            return Err(Error::invalid(format!(
                "`{owner}.{}` @key must be a required value field",
                field.name()
            )));
        }
        Ok(())
    }

    fn check_arguments(&self) -> Result<(), Error> {
        for field in &self.inner.root {
            self.check_field_arguments(field)?;
        }
        for ty in &self.inner.types {
            for field in ty.fields() {
                self.check_field_arguments(field)?;
            }
            if let Some(variants) = ty.variants() {
                for field in variants.iter().flat_map(Variant::fields) {
                    self.check_field_arguments(field)?;
                }
            }
        }
        Ok(())
    }

    fn check_field_arguments(&self, field: &Field) -> Result<(), Error> {
        let mut seen = HashSet::new();
        for arg in field.args() {
            if !seen.insert(arg.name().clone()) {
                return Err(Error::invalid(format!(
                    "`{}.{}` declares argument `{}` twice",
                    field.owner(),
                    field.name(),
                    arg.name()
                )));
            }
            self.check_argument(field, arg)?;
        }
        Ok(())
    }

    fn check_argument(&self, field: &Field, arg: &Arg) -> Result<(), Error> {
        let owner = field.owner();
        let method = field.name();
        if self.contains_graph(arg.ty()) {
            return Err(Error::invalid(format!(
                "`{owner}.{method}` argument `{}` cannot be an object or service",
                arg.name()
            )));
        }
        if self.output_only(arg.ty().id()) {
            return Err(Error::invalid(format!(
                "`{owner}.{method}` argument `{}` uses an output-only enum",
                arg.name()
            )));
        }
        if let Some(default) = arg.default() {
            let ok = !arg.ty().is_list()
                && matches!(
                    (self.builtin(arg.ty().id()), default),
                    (Some(Builtin::Bool), Literal::Bool(_))
                        | (Some(Builtin::Int | Builtin::Timestamp), Literal::Int(_))
                        | (Some(Builtin::Float), Literal::Float(_))
                        | (Some(Builtin::String), Literal::Text(_))
                );
            if !ok {
                return Err(Error::invalid(format!(
                    "`{owner}.{method}` argument `{}` has a default of the wrong type",
                    arg.name()
                )));
            }
        }
        Ok(())
    }

    /// An object-typed variant field that the record did not fill is resolved on
    /// the owning object, under the field's name. That name must not be taken.
    fn check_variant_resolvers(&self, owner: &Name, fields: &[Field]) -> Result<(), Error> {
        let mut seen: HashMap<&str, TypeId> = HashMap::new();
        for field in fields {
            let Some(variants) = self.get(field.ty().id()).and_then(TypeDef::variants) else {
                continue;
            };
            for item in variants.iter().flat_map(Variant::fields) {
                if !self.is_object(item.ty().id()) {
                    continue;
                }
                if fields.iter().any(|member| member.name() == item.name()) {
                    return Err(Error::invalid(format!(
                        "`{owner}` already has `{}`, which is also a variant field",
                        item.name()
                    )));
                }
                if let Some(previous) = seen.insert(item.name().as_str(), item.ty().id()) {
                    if previous != item.ty().id() {
                        return Err(Error::invalid(format!(
                            "`{owner}` variant field `{}` has conflicting types",
                            item.name()
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

struct Catalog<'a> {
    indexes: &'a HashMap<Name, Index>,
    limits: &'a Limits,
}

/// What declares a member. The rules for its annotations depend on it.
#[derive(Clone, Copy)]
enum Site {
    Root,
    Struct,
    Object,
    Variant,
}

/// A struct is a value. Its members are plain fields.
fn plain_field(owner: impl std::fmt::Display, name: &Name) -> Error {
    Error::invalid(format!(
        "struct `{owner}.{name}` cannot be a method or carry @batch, @mutate, or @key"
    ))
}

impl Catalog<'_> {
    fn resolve(&self, item: RawType) -> Result<TypeDef, Error> {
        match item {
            RawType::Scalar { name, builtin } => Ok(TypeDef::Scalar { name, builtin }),
            RawType::Enum { name, variants } => {
                let variants = variants
                    .into_iter()
                    .map(|variant| {
                        let owner = Owner::Variant {
                            ty: name.clone(),
                            variant: variant.name.clone(),
                        };
                        let fields = self.members(&owner, variant.fields, Site::Variant)?;
                        Ok(Variant::new(variant.name, fields))
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                Ok(TypeDef::Enum {
                    name,
                    variants,
                    output_only: false,
                })
            }
            RawType::Struct { name, fields } => Ok(TypeDef::Struct {
                fields: self.members(&Owner::Type(name.clone()), fields, Site::Struct)?,
                name,
            }),
            RawType::Object { name, fields } => Ok(TypeDef::Object {
                fields: self.members(&Owner::Type(name.clone()), fields, Site::Object)?,
                name,
            }),
        }
    }

    fn mark_output_only(&self, types: &mut [TypeDef]) {
        let mut changed = true;
        while changed {
            changed = false;
            let marked: HashSet<usize> = types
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
                .map(|(index, _)| index)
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
                        matches!(field.ty().id(), TypeId::Defined(id) if marked.contains(&(id.0 as usize)))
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
        owner: &Owner,
        members: Vec<RawMember>,
        site: Site,
    ) -> Result<Vec<Field>, Error> {
        let mut seen = HashSet::new();
        let mut fields = Vec::new();
        for member in members {
            if !seen.insert(member.name.clone()) {
                return Err(Error::invalid(format!(
                    "`{owner}` declares `{}` twice",
                    member.name
                )));
            }
            let name = &member.name;
            let ty = self.expr(owner, name, &member.ty, member.bounded)?;
            // `@key` is for a field and `@mutate` is for a method. The kind
            // cannot say otherwise, so the other pairing ends here.
            let kind = match member.args {
                Some(_) if member.key => {
                    return Err(match site {
                        Site::Root => Error::invalid(format!(
                            "$root.{name} @key is only valid on an object field"
                        )),
                        Site::Struct => plain_field(owner, name),
                        Site::Object | Site::Variant => Error::invalid(format!(
                            "`{owner}.{name}` @key must be a required value field"
                        )),
                    });
                }
                Some(args) => MemberKind::Method {
                    args: args
                        .into_iter()
                        .map(|arg| {
                            let ty = self.expr(owner, &arg.name, &arg.ty, None)?;
                            Ok(Arg::new(arg.name, ty, arg.default))
                        })
                        .collect::<Result<Vec<_>, Error>>()?,
                    mutate: member.mutate,
                },
                None if member.mutate => {
                    return Err(match site {
                        Site::Root => Error::invalid(format!("$root.{name} must be a function")),
                        Site::Struct => plain_field(owner, name),
                        Site::Variant => Error::invalid(format!(
                            "variant field `{owner}.{name}` cannot be @mutate"
                        )),
                        Site::Object => Error::invalid(format!(
                            "`{owner}.{name}` is @mutate but is not a method"
                        )),
                    });
                }
                None => MemberKind::Field { key: member.key },
            };
            fields.push(Field::new(
                owner.clone(),
                member.name,
                ty,
                kind,
                member.batch,
            ));
        }
        Ok(fields)
    }

    fn expr(
        &self,
        owner: &Owner,
        field: &Name,
        expr: &TypeExpr,
        bound: Option<u32>,
    ) -> Result<ResolvedType, Error> {
        // `bound` is the `@bounded` annotation, if the member carries one.
        match expr {
            TypeExpr::Named { name, optional } => {
                if bound.is_some() {
                    return Err(Error::invalid(format!(
                        "`{owner}.{field}` is @bounded but `{name}` is not a list"
                    )));
                }
                Ok(ResolvedType::named(self.lookup(name)?, *optional))
            }
            TypeExpr::List { inner, optional } => {
                if let Some(bound) = bound {
                    if bound > self.limits.slice_max {
                        return Err(Error::invalid(format!(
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
                    return Err(Error::invalid(format!(
                        "`{owner}.{field}` nests lists; v0 allows one list layer"
                    )));
                };
                if *inner_optional {
                    return Err(Error::invalid(format!(
                    "`{owner}.{field}` has an optional list element; make the list optional instead"
                )));
                }
                let bound = bound.map_or(Bound::Unbounded, Bound::AtMost);
                Ok(ResolvedType::list(self.lookup(name)?, *optional, bound))
            }
        }
    }

    fn lookup(&self, name: &Name) -> Result<TypeId, Error> {
        if let Some(builtin) = Builtin::parse(name.as_str()) {
            return Ok(TypeId::Builtin(builtin));
        }
        self.indexes
            .get(name)
            .copied()
            .map(TypeId::Defined)
            .ok_or_else(|| Error::invalid(format!("unknown type `{name}`")))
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

    /// `@key` is for a field and `@mutate` is for a method. Each place that
    /// declares a member says so in its own words.
    #[test]
    fn a_member_carries_only_what_its_kind_can() {
        for (source, message) in [
            (
                "object Book { id: int find() -> int @key } $root { p() -> bool }",
                "`Book.find` @key must be a required value field",
            ),
            (
                "object Book { id: int n: int @mutate } $root { p() -> bool }",
                "`Book.n` is @mutate but is not a method",
            ),
            (
                "object Book { id: int? @key } $root { p() -> bool }",
                "`Book.id` @key must be a required value field",
            ),
            (
                "$root { find(id: int) -> bool @key }",
                "$root.find @key is only valid on an object field",
            ),
            ("$root { ping: bool }", "$root.ping must be a function"),
            (
                "$root { ping: bool @mutate }",
                "$root.ping must be a function",
            ),
            (
                "struct Tag { n: int @mutate } $root { p() -> bool }",
                "struct `Tag.n` cannot be a method or carry @batch, @mutate, or @key",
            ),
            (
                "struct Tag { n: int @key } $root { p() -> bool }",
                "struct `Tag.n` cannot be a method or carry @batch, @mutate, or @key",
            ),
            (
                "struct Tag { n() -> int } $root { p() -> bool }",
                "struct `Tag.n` cannot be a method or carry @batch, @mutate, or @key",
            ),
            (
                "struct Tag { n() -> int @key } $root { p() -> bool }",
                "struct `Tag.n` cannot be a method or carry @batch, @mutate, or @key",
            ),
            (
                "enum Kind { boxed { n: int @mutate } } $root { p() -> bool }",
                "variant field `Kind.boxed.n` cannot be @mutate",
            ),
            (
                "enum Kind { boxed { n: int @key } } $root { p() -> bool }",
                "variant field `Kind.boxed.n` cannot be @mutate or @key",
            ),
        ] {
            let error = Schema::parse(source, &Limits::new()).unwrap_err();
            assert_eq!(error.to_string(), message, "{source}");
        }
    }

    #[test]
    fn a_checked_member_says_what_kind_it_is() {
        use crate::schema::{Bound, MemberKind, Name};
        let source = r#"
            object Book {
              id: int @key
              tags: list<string> @bounded(3)
              notes: list<string>
              rename(to: string = "x") -> Book @mutate
              peer(id: int) -> Book @batch
            }
            $root { book(id: int) -> Book }
        "#;
        let schema = Schema::parse(source, &Limits::new()).unwrap();
        let book = schema.lookup(&Name::parse("Book").unwrap()).unwrap();
        let member = |name: &str| schema.field(book, &Name::parse(name).unwrap()).unwrap();
        assert_eq!(member("id").kind(), &MemberKind::Field { key: true });
        assert!(member("id").is_key() && !member("id").is_method() && !member("id").is_mutate());
        assert!(member("id").args().is_empty());
        assert_eq!(member("tags").ty().list_bound(), Some(Bound::AtMost(3)));
        assert_eq!(member("notes").ty().list_bound(), Some(Bound::Unbounded));
        assert_eq!(member("id").ty().list_bound(), None);
        let MemberKind::Method { args, mutate } = member("rename").kind() else {
            panic!("a method");
        };
        assert!(*mutate && args.len() == 1 && !args[0].is_required());
        assert!(member("rename").is_mutate() && !member("rename").is_key());
        assert!(member("peer").is_batch() && !member("peer").is_mutate());
        assert!(Bound::AtMost(3).admits(3) && !Bound::AtMost(3).admits(4));
        assert!(Bound::Unbounded.admits(usize::MAX));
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
