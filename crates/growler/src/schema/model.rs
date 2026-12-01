use crate::schema::name::Name;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    Bool,
    Int,
    Float,
    String,
    Bytes,
    Timestamp,
}

impl Builtin {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "bool" => Some(Self::Bool),
            "int" => Some(Self::Int),
            "float" => Some(Self::Float),
            "string" => Some(Self::String),
            "bytes" => Some(Self::Bytes),
            "timestamp" => Some(Self::Timestamp),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::String => "string",
            Self::Bytes => "bytes",
            Self::Timestamp => "timestamp",
        }
    }
}

/// A type that exists in a checked schema. Builtins are not stored as definitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeId {
    Builtin(Builtin),
    Defined(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedType {
    id: TypeId,
    optional: bool,
    list: Option<ListType>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListType {
    bound: Option<u32>,
}

impl ResolvedType {
    pub(crate) fn named(id: TypeId, optional: bool) -> Self {
        Self {
            id,
            optional,
            list: None,
        }
    }

    pub(crate) fn list(inner: TypeId, optional: bool, bound: Option<u32>) -> Self {
        Self {
            id: inner,
            optional,
            list: Some(ListType { bound }),
        }
    }

    pub fn id(&self) -> TypeId {
        self.id
    }

    pub fn is_optional(&self) -> bool {
        self.optional
    }

    pub fn list_bound(&self) -> Option<Option<u32>> {
        self.list.map(|list| list.bound)
    }

    pub fn is_list(&self) -> bool {
        self.list.is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FieldFlags {
    pub batch: bool,
    pub mutate: bool,
    pub key: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Field,
    Method,
}

/// A scalar literal used as an argument default.
#[derive(Clone, Debug)]
pub enum Literal {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl PartialEq for Literal {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left.to_bits() == right.to_bits(),
            (Self::Text(left), Self::Text(right)) => left == right,
            _ => false,
        }
    }
}

impl Eq for Literal {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arg {
    name: Name,
    ty: ResolvedType,
    default: Option<Literal>,
}

impl Arg {
    pub(crate) fn new(name: Name, ty: ResolvedType, default: Option<Literal>) -> Self {
        Self { name, ty, default }
    }

    pub fn name(&self) -> &Name {
        &self.name
    }

    pub fn ty(&self) -> &ResolvedType {
        &self.ty
    }

    pub fn default(&self) -> Option<&Literal> {
        self.default.as_ref()
    }

    pub fn is_required(&self) -> bool {
        self.default.is_none() && !self.ty.is_optional()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    name: Name,
    ty: ResolvedType,
    args: Vec<Arg>,
    kind: MemberKind,
    batch: bool,
    mutate: bool,
    key: bool,
}

impl Field {
    pub(crate) fn new(
        name: Name,
        ty: ResolvedType,
        args: Vec<Arg>,
        kind: MemberKind,
        flags: FieldFlags,
    ) -> Self {
        Self {
            name,
            ty,
            args,
            kind,
            batch: flags.batch,
            mutate: flags.mutate,
            key: flags.key,
        }
    }

    pub fn name(&self) -> &Name {
        &self.name
    }

    pub fn ty(&self) -> &ResolvedType {
        &self.ty
    }

    pub fn args(&self) -> &[Arg] {
        &self.args
    }

    pub fn kind(&self) -> MemberKind {
        self.kind
    }

    pub fn is_method(&self) -> bool {
        self.kind == MemberKind::Method
    }

    pub fn is_batch(&self) -> bool {
        self.batch
    }

    pub fn is_mutate(&self) -> bool {
        self.mutate
    }

    pub fn is_key(&self) -> bool {
        self.key
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variant {
    name: Name,
    fields: Vec<Field>,
}

impl Variant {
    pub(crate) fn new(name: Name, fields: Vec<Field>) -> Self {
        Self { name, fields }
    }

    pub fn name(&self) -> &Name {
        &self.name
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeDef {
    Scalar {
        name: Name,
        builtin: Builtin,
    },
    Enum {
        name: Name,
        variants: Vec<Variant>,
        output_only: bool,
    },
    Struct {
        name: Name,
        fields: Vec<Field>,
    },
    Object {
        name: Name,
        fields: Vec<Field>,
    },
}

impl TypeDef {
    pub fn name(&self) -> &Name {
        match self {
            Self::Scalar { name, .. }
            | Self::Enum { name, .. }
            | Self::Struct { name, .. }
            | Self::Object { name, .. } => name,
        }
    }

    pub fn fields(&self) -> &[Field] {
        match self {
            Self::Struct { fields, .. } | Self::Object { fields, .. } => fields,
            Self::Scalar { .. } | Self::Enum { .. } => &[],
        }
    }

    pub fn variants(&self) -> Option<&[Variant]> {
        match self {
            Self::Enum { variants, .. } => Some(variants),
            _ => None,
        }
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object { .. })
    }

    pub fn is_value(&self) -> bool {
        matches!(
            self,
            Self::Scalar { .. } | Self::Enum { .. } | Self::Struct { .. }
        )
    }
}
