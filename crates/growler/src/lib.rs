//! Code-first nested RPC for Rust.
//!
//! Add `growler` to use the HTTP server, executor, and code-first macros:
//!
//! ```
//! # #[cfg(feature = "macros")]
//! # {
//! use growler::{object, registered_schema, Ctx, ExecError, GrowlType, Limits};
//!
//! #[derive(GrowlType)]
//! struct Greeting {
//!     message: String,
//! }
//!
//! #[derive(GrowlType)]
//! #[growl(object)]
//! struct Root;
//!
//! #[object(root)]
//! impl Root {
//!     async fn hello(&self, _ctx: &Ctx<'_>) -> Result<Greeting, ExecError> {
//!         Ok(Greeting { message: "Hello!".into() })
//!     }
//! }
//!
//! let schema = registered_schema(&Limits::new())?;
//! # }
//! # Ok::<(), growler::schema::SchemaError>(())
//! ```
//!
//! # Features
//!
//! - `server` (default): HTTP transport through [`server`]; enables `exec`.
//! - `playground`: schema explorer; enables `server`.
//! - `macros` (default): [`GrowlType`], [`object`], and [`resolve`]; enables `exec`.
//! - `exec`: selection execution and resolver support through [`exec`].
//! - `full`: all of the above.
//!
//! [`schema`] and [`wire`] are always available, including with default features disabled.
//! This is the only package to add. The `macros` feature uses the `growler-macros` implementation crate. Do not add that crate.

extern crate self as growler;

pub mod schema;
pub mod wire;

#[cfg(feature = "exec")]
pub mod exec;
#[cfg(feature = "server")]
pub mod server;

pub use schema::{Limits, Schema};
pub use wire::{ErrorCode, WireValue};

#[cfg(feature = "exec")]
pub use exec::{registered_schema, Ctx, Engine, ExecConfig, ExecError};

#[cfg(feature = "macros")]
pub use growler_macros::{object, resolve, GrowlType};

#[cfg(feature = "macros")]
#[doc(hidden)]
pub mod macros {
    pub use growler_macros::*;
}
