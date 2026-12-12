use crate::schema::name::Name;

/// A built-in scalar type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    /// `bool`.
    Bool,
    /// `int`: a signed 64-bit integer.
    Int,
    /// `float`: a 64-bit float.
    Float,
    /// `string`: UTF-8 text.
    String,
    /// `bytes`: a byte string.
    Bytes,
    /// `timestamp`: unix milliseconds, an integer on the wire.
    Timestamp,
}

impl Builtin {
    /// The built-in with this schema name.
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

    /// The schema name.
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
/// A declared type can only be obtained from a schema.
///
/// ```compile_fail,E0308
/// use growler::schema::TypeId;
/// let forged = TypeId::Defined(42);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TypeId {
    /// A built-in scalar.
    Builtin(Builtin),
    /// A declared type: an index into [`Schema::types`](crate::schema::Schema::types).
    /// Only meaningful for the schema it came from.
    Defined(Index),
}

/// Position of a declaration in the schema that issued it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Index(pub(super) u32);

/// How many elements a list may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// No `@bounded`. A selection must window the list with `$at` or `$slice`.
    Unbounded,
    /// `@bounded(n)`: never more than `n` elements, so the list may be selected whole.
    AtMost(u32),
}

impl Bound {
    /// True when a list of `len` elements is within the bound.
    pub fn admits(self, len: usize) -> bool {
        match self {
            Self::Unbounded => true,
            Self::AtMost(bound) => u32::try_from(len).is_ok_and(|len| len <= bound),
        }
    }
}

/// The type of a field, an argument, or a return value: a type, optional or not, as a list or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedType {
    id: TypeId,
    optional: bool,
    list: Option<Bound>,
}

impl ResolvedType {
    pub(crate) fn named(id: TypeId, optional: bool) -> Self {
        Self {
            id,
            optional,
            list: None,
        }
    }

    pub(crate) fn list(inner: TypeId, optional: bool, bound: Bound) -> Self {
        Self {
            id: inner,
            optional,
            list: Some(bound),
        }
    }

    /// The type, or the element type of a list.
    pub fn id(&self) -> TypeId {
        self.id
    }

    /// True for `T?`.
    pub fn is_optional(&self) -> bool {
        self.optional
    }

    /// The bound of a list. `None` when this is not a list.
    pub fn list_bound(&self) -> Option<Bound> {
        self.list
    }

    /// True for `list<T>`.
    pub fn is_list(&self) -> bool {
        self.list.is_some()
    }
}

/// Whether a member is declared as a field or as a method, with what only
/// that kind can carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberKind {
    /// `name: type`.
    Field {
        /// True for `@key`.
        key: bool,
    },
    /// `name(args) -> type`.
    Method {
        /// The declared arguments.
        args: Vec<Arg>,
        /// True for `@mutate`.
        mutate: bool,
    },
}

/// Where a member is declared. An authorizer reads this to tell `User.email` from `Company.email`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    /// A function of `$root`.
    Root,
    /// A member of a struct or an object.
    Type(Name),
    /// A field of an enum variant.
    Variant {
        /// The enum.
        ty: Name,
        /// The variant that declares the field.
        variant: Name,
    },
}

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Root => f.write_str("$root"),
            Self::Type(ty) => write!(f, "{ty}"),
            Self::Variant { ty, variant } => write!(f, "{ty}.{variant}"),
        }
    }
}

/// A scalar literal used as an argument default.
#[derive(Clone, Debug)]
pub enum Literal {
    /// `true` or `false`.
    Bool(bool),
    /// An integer, also the default of a `timestamp`.
    Int(i64),
    /// A number with a decimal point.
    Float(f64),
    /// A quoted string, unescaped.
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

/// One declared argument of a method.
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

    /// The argument name.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// The argument type.
    pub fn ty(&self) -> &ResolvedType {
        &self.ty
    }

    /// The default the checker fills in when the argument is omitted.
    pub fn default(&self) -> Option<&Literal> {
        self.default.as_ref()
    }

    /// True when a call must send it: not optional and without a default.
    pub fn is_required(&self) -> bool {
        self.default.is_none() && !self.ty.is_optional()
    }
}

/// A member of `$root`, an object, a struct, or an enum variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    owner: Owner,
    name: Name,
    ty: ResolvedType,
    kind: MemberKind,
    batch: bool,
}

impl Field {
    pub(crate) fn new(
        owner: Owner,
        name: Name,
        ty: ResolvedType,
        kind: MemberKind,
        batch: bool,
    ) -> Self {
        Self {
            owner,
            name,
            ty,
            kind,
            batch,
        }
    }

    /// The type, variant, or `$root` that declares this member.
    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    /// The schema name of the member.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// The type of the field, or the return type of the method.
    pub fn ty(&self) -> &ResolvedType {
        &self.ty
    }

    /// Field or method, with what only that kind can carry.
    pub fn kind(&self) -> &MemberKind {
        &self.kind
    }

    /// The declared arguments. Empty for a field.
    pub fn args(&self) -> &[Arg] {
        match &self.kind {
            MemberKind::Method { args, .. } => args,
            MemberKind::Field { .. } => &[],
        }
    }

    /// True when it is declared with an argument list.
    pub fn is_method(&self) -> bool {
        matches!(self.kind, MemberKind::Method { .. })
    }

    /// True for `@batch`.
    pub fn is_batch(&self) -> bool {
        self.batch
    }

    /// True for `@mutate`. Only a method can be.
    pub fn is_mutate(&self) -> bool {
        matches!(self.kind, MemberKind::Method { mutate: true, .. })
    }

    /// True for `@key`. Only a field can be.
    pub fn is_key(&self) -> bool {
        matches!(self.kind, MemberKind::Field { key: true })
    }
}

/// One variant of an enum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variant {
    name: Name,
    fields: Vec<Field>,
}

impl Variant {
    pub(crate) fn new(name: Name, fields: Vec<Field>) -> Self {
        Self { name, fields }
    }

    /// The variant name.
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// The fields of the variant. Empty for a unit variant.
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }
}

/// A declared type of a schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeDef {
    /// `scalar Name = builtin`: a name for a built-in, with the same encoding.
    Scalar {
        /// The declared name.
        name: Name,
        /// The built-in it stands for.
        builtin: Builtin,
    },
    /// `enum Name { ... }`: a unit enum, or a data enum when a variant has fields.
    Enum {
        /// The declared name.
        name: Name,
        /// The variants, in declaration order.
        variants: Vec<Variant>,
        /// True when a variant holds an object, directly or through another
        /// enum. Such an enum cannot be an argument.
        output_only: bool,
    },
    /// `struct Name { ... }`: a value. It can be selected whole.
    Struct {
        /// The declared name.
        name: Name,
        /// The members, in declaration order.
        fields: Vec<Field>,
    },
    /// `object Name { ... }`: a graph node with fields and methods.
    Object {
        /// The declared name.
        name: Name,
        /// The fields and methods, in declaration order.
        fields: Vec<Field>,
    },
}

impl TypeDef {
    /// The declared name.
    pub fn name(&self) -> &Name {
        match self {
            Self::Scalar { name, .. }
            | Self::Enum { name, .. }
            | Self::Struct { name, .. }
            | Self::Object { name, .. } => name,
        }
    }

    /// The members of a struct or an object. Empty for a scalar and an enum.
    pub fn fields(&self) -> &[Field] {
        match self {
            Self::Struct { fields, .. } | Self::Object { fields, .. } => fields,
            Self::Scalar { .. } | Self::Enum { .. } => &[],
        }
    }

    /// The variants of an enum.
    pub fn variants(&self) -> Option<&[Variant]> {
        match self {
            Self::Enum { variants, .. } => Some(variants),
            _ => None,
        }
    }

    /// True for an object.
    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object { .. })
    }

    /// True for a scalar, an enum, or a struct.
    pub fn is_value(&self) -> bool {
        matches!(
            self,
            Self::Scalar { .. } | Self::Enum { .. } | Self::Struct { .. }
        )
    }
}
