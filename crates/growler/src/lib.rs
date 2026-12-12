// The README is the crate documentation, and its quick start is a doctest.
// It needs both default features to compile.
#![cfg_attr(
    all(feature = "macros", feature = "server"),
    doc = include_str!("../README.md")
)]
#![cfg_attr(
    not(all(feature = "macros", feature = "server")),
    doc = "Code-first nested RPC for Rust. Build the documentation with the default features to read it in full."
)]
#![warn(missing_docs)]
#![forbid(unsafe_code)]

extern crate self as growler;

pub mod schema;
pub mod wire;

#[cfg(feature = "exec")]
pub mod exec;
#[cfg(feature = "server")]
pub mod server;

pub use schema::{Limits, Schema};
pub use wire::{ErrorCode, Value};

#[cfg(feature = "exec")]
pub use exec::{Ctx, Engine, Timestamp};

#[cfg(feature = "macros")]
pub use growler_macros::{object, GrowlType};

#[cfg(feature = "macros")]
#[doc(hidden)]
pub mod macros {
    pub use growler_macros::*;
}
