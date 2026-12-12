use proc_macro2::TokenStream;
use proc_macro_crate::{crate_name, FoundCrate};
use quote::{format_ident, quote};

/// `::growler::exec`, also when the dependency is renamed.
pub fn exec() -> TokenStream {
    module("exec")
}

/// `::growler::wire`.
pub fn wire() -> TokenStream {
    module("wire")
}

fn module(name: &str) -> TokenStream {
    let package = match crate_name("growler") {
        Ok(FoundCrate::Name(package)) => format_ident!("{package}"),
        Ok(FoundCrate::Itself) | Err(_) => format_ident!("growler"),
    };
    let module = format_ident!("{name}");
    quote!(::#package::#module)
}
