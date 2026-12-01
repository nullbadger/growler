//! Procedural macros for the `growler` package.
//!
//! Not a package to add. The `macros` feature of `growler` re-exports these.
//! Rust declarations register the runtime schema and field dispatchers.

use proc_macro::TokenStream;

mod derive;
mod object;
mod resolve;
mod runtime;
mod ty;

#[proc_macro_derive(GrowlType, attributes(growl))]
pub fn growl_type(input: TokenStream) -> TokenStream {
    derive::expand(input.into()).into()
}

/// `#[resolve(object = "Person")]` or `#[resolve(root)]` on an impl.
///
/// The impl is the method list. `#[growl(mutate, batch, bounded = 500)]` marks a
/// method. `#[growl(default = 50)]` marks an argument. `#[growl(wire)]` dispatches
/// a method that is not a schema field.
/// `#[object]` on `impl Person`. `#[object(root)]` on the root impl.
///
/// A new method is a schema field. The impl registers itself. No central switch.
#[proc_macro_attribute]
pub fn object(attr: TokenStream, item: TokenStream) -> TokenStream {
    object::expand(attr.into(), item.into()).into()
}

#[proc_macro_attribute]
pub fn resolve(attr: TokenStream, item: TokenStream) -> TokenStream {
    resolve::expand(attr.into(), item.into()).into()
}
