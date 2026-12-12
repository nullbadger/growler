//! Procedural macros for the `growler` package.
//!
//! Not a package to add. The `macros` feature of `growler` re-exports these.
//! Rust declarations register the runtime schema and the field dispatchers.
//!
//! The macros do not interpret type names. Every type is asked for its schema
//! type through a trait, so an alias, a newtype, or a type from another crate
//! maps like a built-in one, and an unsupported type is a compile error.

#![forbid(unsafe_code)]

use proc_macro::TokenStream;

mod derive;
mod object;
mod runtime;
mod ty;

/// Make a Rust type part of the API.
///
/// - A struct with named fields is a `struct` (a value). With `#[growl(object)]` it is an `object`.
/// - A unit struct with `#[growl(object)]` is an object that only holds methods.
/// - An enum is an `enum`. Variants have no fields or named fields.
/// - `#[growl(scalar)]` on a one-field tuple struct names a built-in scalar: `struct Id(Vec<u8>)`.
///
/// On the type: `#[growl(name = "Other")]`. On a field: `name`, `key`, `bounded = n`, and
/// `skip` for a field that is not part of the API (it needs `Default`). On a variant: `name`.
///
/// Each place takes its own keys. A key in a place where it means nothing,
/// such as `mutate` on a field, is a compile error, not a key that is ignored.
#[proc_macro_derive(GrowlType, attributes(growl))]
pub fn growl_type(input: TokenStream) -> TokenStream {
    derive::expand(input.into()).into()
}

/// Turn the `async fn`s of an impl into the members of an object.
///
/// `#[object]` on `impl Person`, `#[object(root)]` on the entry point. Each
/// method takes `&self`, then optionally `&Ctx`, then its arguments.
/// Use `#[growl(mutate)]` for writes, `#[growl(batch)]` for grouped calls,
/// `#[growl(field)]` for a field, `#[growl(name = "...")]` to rename a method,
/// `#[growl(default = 8, name = "...")]` on an argument. `#[growl(skip)]` keeps
/// a method out of the API. A key in the wrong place is a compile error, and so
/// are `field` with `mutate` and `skip` with any other key.
///
/// An unbounded list method must take `&Ctx` and return only the requested
/// `ctx.window()`. Load that range directly or use `window.of(items)` for
/// an in-memory list. Use `#[growl(bounded = 12)]` when the entire list has
/// at most 12 elements: return it whole and the engine applies the window.
///
/// `&self` is the record the parent resolver returned. An optional
/// `#[growl(skip)] async fn resolve(ctx: &Ctx<'_>, key...) -> Result<Self, exec::Error>`
/// is called instead when a hand-written resolver returned only the key.
///
/// The type and the futures of its methods must be `Send`: a call may be
/// served on any thread of the runtime. Do not hold an `Rc`, a `RefCell`
/// borrow, or a `std::sync::MutexGuard` across an `.await`.
///
/// An impl block registers itself. Several blocks for one type add up, also
/// across modules. Two methods with one schema name are a startup error.
#[proc_macro_attribute]
pub fn object(attr: TokenStream, item: TokenStream) -> TokenStream {
    object::expand(attr.into(), item.into()).into()
}
