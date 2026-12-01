use proc_macro2::TokenStream;
use proc_macro_crate::{crate_name, FoundCrate};
use quote::{format_ident, quote, ToTokens};

pub const EXEC: Runtime = Runtime {
    package: "growler-exec",
    module: "exec",
};

pub const WIRE: Runtime = Runtime {
    package: "growler-wire",
    module: "wire",
};

/// Resolve through the `growler` package when present, including a renamed dependency.
pub struct Runtime {
    package: &'static str,
    module: &'static str,
}

impl ToTokens for Runtime {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        let path = match crate_name("growler") {
            Ok(found) => {
                let name = match found {
                    FoundCrate::Itself => format_ident!("growler"),
                    FoundCrate::Name(name) => format_ident!("{name}"),
                };
                let module = format_ident!("{}", self.module);
                quote!(::#name::#module)
            }
            Err(_) => match crate_name(self.package) {
                Ok(FoundCrate::Itself) => quote!(crate),
                Ok(FoundCrate::Name(name)) => {
                    let name = format_ident!("{name}");
                    quote!(::#name)
                }
                Err(_) => {
                    let name = format_ident!("{}", self.package.replace('-', "_"));
                    quote!(::#name)
                }
            },
        };
        path.to_tokens(tokens);
    }
}
