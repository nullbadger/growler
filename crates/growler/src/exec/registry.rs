//! Code-first registration.
//!
//! `#[derive(GrowlType)]` and `#[object]` leave one record each in a linker
//! section. [`Schema::registered`] reads them, checks that they fit together,
//! and builds the schema. Registration is per binary: one binary, one schema.
//! A dependency contributes its types only if the binary names that crate
//! somewhere (`use that_crate as _;` is enough); a crate that is never named
//! is not linked, and its types are silently absent.

use std::{collections::HashMap, future::Future, pin::Pin, sync::OnceLock};

use crate::schema::{self, Limits, Schema};

use crate::exec::{Error, ErrorCode, FieldCall, Output, Resolve};

pub use linkme;

/// Every `#[derive(GrowlType)]` of this binary.
#[linkme::distributed_slice]
pub static TYPES: [TypeReg];

/// Every `#[object] impl` of this binary.
#[linkme::distributed_slice]
pub static OBJECTS: [ObjectReg];

/// The schema kind a derive registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeKind {
    /// `#[growl(scalar)]` on a newtype.
    Scalar,
    /// A Rust enum.
    Enum,
    /// A struct without `#[growl(object)]`.
    Struct,
    /// A struct with `#[growl(object)]`.
    Object(Record),
}

/// What the record of an object lets its resolvers do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    /// A unit struct: a place for methods. Its resolvers need no record.
    Unit,
    /// At least one `#[growl(key)]` field: a resolver can be called on the object.
    Keyed,
    /// Data fields and no key: the object is returned in full, and a resolver could never run.
    Keyless,
}

/// One `#[derive(GrowlType)]`.
pub struct TypeReg {
    /// `module::path::Type`, for messages.
    pub rust: &'static str,
    /// The schema kind.
    pub kind: TypeKind,
    /// The schema name.
    pub name: fn() -> String,
    /// The whole declaration of a scalar, enum, or struct. The record members of an object.
    pub schema: fn() -> String,
}

/// One `#[object] impl`.
pub struct ObjectReg {
    /// `module::path::Type`, for messages.
    pub rust: &'static str,
    /// True for `#[object(root)]`.
    pub root: bool,
    /// The schema name of the object the impl belongs to.
    pub name: fn() -> String,
    /// Schema names of the members this impl resolves.
    pub members: &'static [&'static str],
    /// The schema lines of the members this impl resolves.
    pub schema: fn() -> String,
    /// Decode the arguments of one call and run the method.
    #[allow(clippy::type_complexity)]
    pub call: for<'a> fn(
        &'a FieldCall,
    ) -> Pin<Box<dyn Future<Output = Result<Output, Error>> + Send + 'a>>,
}

/// How an `#[object]` method gets its `&self`. Implemented by the derive.
pub trait Receiver: Sized {
    /// The `#[growl(key)]` fields, in declaration order, as a tuple.
    type Key;

    /// `self`, rebuilt from the record the parent resolver returned. `None`
    /// when the call carries no complete record.
    fn receiver(call: &FieldCall) -> Result<Option<Self>, Error>;

    /// The key of the parent object.
    fn key(call: &FieldCall) -> Result<Self::Key, Error>;
}

impl Schema {
    /// Build the checked schema from the registered Rust types and `#[object]` impls.
    ///
    /// Call it once at startup. It fails when two Rust types claim one schema
    /// name, when an object has resolvers but cannot be addressed, and for
    /// everything the schema checker refuses.
    pub fn registered(limits: &Limits) -> Result<Self, schema::Error> {
        Self::parse(&assemble()?, limits)
    }

    /// The schema text of everything registered in this binary, in name order,
    /// before the schema checker has seen it. [`Schema::registered`] reports
    /// positions in this text.
    pub fn registered_source() -> Result<String, schema::Error> {
        assemble()
    }
}

fn assemble() -> Result<String, schema::Error> {
    let mut types = TYPES
        .iter()
        .map(|reg| ((reg.name)(), reg))
        .collect::<Vec<_>>();
    types.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.rust.cmp(right.1.rust)));
    for pair in types.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(invalid(format!(
                "schema type `{}` is declared by both `{}` and `{}`; rename one with #[growl(name = \"...\")]",
                pair[0].0, pair[0].1.rust, pair[1].1.rust
            )));
        }
    }
    let mut impls = OBJECTS
        .iter()
        .map(|reg| ((reg.name)(), reg))
        .collect::<Vec<_>>();
    impls.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.members.cmp(right.1.members))
    });
    let mut roots = impls
        .iter()
        .filter(|(_, reg)| reg.root)
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    roots.dedup();
    let members = |name: &str, root: bool| {
        impls
            .iter()
            .filter(|(owner, reg)| owner == name && reg.root == root)
            .map(|(_, reg)| (reg.schema)())
            .collect::<String>()
    };
    let mut out = String::new();
    for (name, reg) in &types {
        let TypeKind::Object(addressing) = reg.kind else {
            out.push_str(&(reg.schema)());
            continue;
        };
        let resolvers = members(name, false);
        if !resolvers.is_empty() && addressing == Record::Keyless {
            return Err(invalid(format!(
                "object `{name}` (`{}`) has resolvers but no #[growl(key)] field; a keyless object is returned in full and its resolvers can never run",
                reg.rust
            )));
        }
        let record = (reg.schema)();
        // The type behind `#[object(root)]` is only a receiver. It is not an object of the API.
        if roots.contains(&name.as_str()) && record.is_empty() && resolvers.is_empty() {
            continue;
        }
        out.push_str(&format!("object {name} {{\n{record}{resolvers}}}\n"));
    }
    let mut root = String::new();
    for name in &roots {
        root.push_str(&members(name, true));
    }
    if !root.is_empty() {
        out.push_str(&format!("$root {{\n{root}}}\n"));
    }
    Ok(out)
}

fn invalid(message: String) -> schema::Error {
    schema::Error::Invalid { message }
}

const ROOT: &str = "$root";

fn table() -> &'static HashMap<String, Vec<&'static ObjectReg>> {
    static TABLE: OnceLock<HashMap<String, Vec<&'static ObjectReg>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map: HashMap<String, Vec<&'static ObjectReg>> = HashMap::new();
        for reg in OBJECTS {
            let name = if reg.root {
                ROOT.to_owned()
            } else {
                (reg.name)()
            };
            map.entry(name).or_default().push(reg);
        }
        map
    })
}

/// The resolver for code-first APIs: every call goes to the `#[object]` impl
/// that registered the field. `@batch` groups are resolved one call after another.
///
/// A resolver written by hand can hand the fields it does not know to this
/// one: `Registered.resolve(call).await`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Registered;

impl Resolve for Registered {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, Error> {
        let name = call.parent().ty().unwrap_or(ROOT);
        let found = table().get(name).and_then(|regs| {
            regs.iter()
                .find(|reg| reg.members.contains(&call.field_name()))
        });
        match found {
            Some(reg) => (reg.call)(call).await,
            None => Err(Error::new(
                ErrorCode::Internal,
                "no resolver is registered for this field",
            )),
        }
    }
}
