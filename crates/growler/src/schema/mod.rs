//! Checked Growler schemas.
//!
//! The code-first macros register metadata that is checked by [`Schema::parse`].
//! A schema has already passed the naming, kind, and annotation rules.

mod checked;
mod error;
mod limits;
mod model;
mod name;
mod parser;
mod print;

pub use checked::Schema;
pub use error::{Error, Location};
pub use limits::Limits;
pub use model::{
    Arg, Bound, Builtin, Field, Index, Literal, MemberKind, Owner, ResolvedType, TypeDef, TypeId,
    Variant,
};
pub use name::Name;
