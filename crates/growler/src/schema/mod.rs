//! Checked Growler schemas.
//!
//! The code-first macros register metadata that is checked by [`Schema::parse`].
//! A schema has already passed the naming, kind, and annotation rules.

mod error;
mod limits;
mod model;
mod name;
mod parser;
mod print;
mod schema;

pub use error::SchemaError;
pub use limits::Limits;
pub use model::{Arg, Builtin, Field, Literal, MemberKind, ResolvedType, TypeDef, TypeId, Variant};
pub use name::Name;
pub use schema::Schema;
