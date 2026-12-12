use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    parse::{Parse, ParseStream},
    FnArg, Ident, ImplItem, ImplItemFn, ItemImpl, LitStr, Pat, ReturnType, Token, Type,
};

use crate::{
    runtime,
    ty::{camel, default_literal, drop_growl, last_ident, meta, Place},
};

pub fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_impl(attr, item) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

fn expand_impl(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream> {
    let exec = runtime::exec();
    let mut item: ItemImpl = syn::parse2(item)?;
    if item.trait_.is_some() {
        return Err(syn::Error::new_spanned(
            &item.self_ty,
            "#[object] goes on `impl Type`, not a trait",
        ));
    }
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[object] does not support generic impls",
        ));
    }
    let root = syn::parse2::<ObjectAttr>(attr)?.root;
    let ty = item.self_ty.clone();
    let mut names = Vec::new();
    let mut lines = Vec::new();
    let mut arms = Vec::new();
    let mut fallback_keys = None;
    for impl_item in &mut item.items {
        let ImplItem::Fn(method) = impl_item else {
            continue;
        };
        let method_meta = meta(&method.attrs, Place::Method)?;
        let mut params = Vec::new();
        for input in &mut method.sig.inputs {
            if let FnArg::Typed(pat) = input {
                params.push(meta(&pat.attrs, Place::Argument)?);
                drop_growl(&mut pat.attrs);
            }
        }
        drop_growl(&mut method.attrs);
        if method_meta.skip {
            // `resolve(ctx, key...)` loads the receiver when only its key is known.
            if method.sig.ident == "resolve" {
                fallback_keys = Some(resolve_keys(method)?);
            }
            continue;
        }
        let member = member(method, &method_meta, &params, &ty)?;
        names.push(member.name);
        lines.push(member.line);
        arms.push(member.arm);
    }
    let fallback = match fallback_keys {
        Some(count) => {
            let keys = (0..count).map(syn::Index::from);
            quote! {{
                let key = <#ty as #exec::macros::Receiver>::key(call)?;
                <#ty>::resolve(&ctx, #(key.#keys),*).await?
            }}
        }
        None => quote! {
            return ::core::result::Result::Err(#exec::Error::new(
                #exec::ErrorCode::Internal,
                "the parent record is incomplete and the object has no `resolve`",
            ))
        },
    };
    Ok(quote! {
        #item

        const _: () = {
            fn schema() -> ::std::string::String {
                let mut out = ::std::string::String::new();
                #(#lines)*
                out
            }

            fn call<'a>(
                call: &'a #exec::FieldCall,
            ) -> ::core::pin::Pin<
                ::std::boxed::Box<
                    dyn ::core::future::Future<
                            Output = ::core::result::Result<#exec::Output, #exec::Error>,
                        > + ::core::marker::Send
                        + 'a,
                >,
            > {
                ::std::boxed::Box::pin(async move {
                    #[allow(unused_variables)]
                    let ctx = call.ctx();
                    #[allow(unused_variables)]
                    let this: #ty = match <#ty as #exec::macros::Receiver>::receiver(call)? {
                        ::core::option::Option::Some(this) => this,
                        ::core::option::Option::None => #fallback,
                    };
                    match call.field_name() {
                        #(#arms)*
                        _ => ::core::result::Result::Err(#exec::Error::new(
                            #exec::ErrorCode::Internal,
                            "no resolver is registered for this field",
                        )),
                    }
                })
            }

            #[#exec::macros::linkme::distributed_slice(#exec::macros::OBJECTS)]
            #[linkme(crate = #exec::macros::linkme)]
            static REG: #exec::macros::ObjectReg = #exec::macros::ObjectReg {
                rust: ::core::concat!(::core::module_path!(), "::", ::core::stringify!(#ty)),
                root: #root,
                name: <#ty as #exec::SchemaType>::schema_type,
                members: &[#(#names),*],
                schema,
                call,
            };
        };
    })
}

struct ObjectAttr {
    root: bool,
}

impl Parse for ObjectAttr {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut root = false;
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            if key == "root" {
                root = true;
            } else if key == "name" {
                input.parse::<Token![=]>()?;
                input.parse::<LitStr>()?;
                return Err(syn::Error::new(
                    key.span(),
                    "the schema name comes from the type: put #[growl(name = \"...\")] on the struct",
                ));
            } else {
                return Err(syn::Error::new(
                    key.span(),
                    "expected #[object] or #[object(root)]",
                ));
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(Self { root })
    }
}

struct Member {
    name: String,
    /// A statement that appends this member's schema line to `out`.
    line: TokenStream,
    /// The match arm that decodes the arguments and calls the method.
    arm: TokenStream,
}

fn member(
    method: &ImplItemFn,
    method_meta: &crate::ty::Meta,
    params: &[crate::ty::Meta],
    ty: &Type,
) -> syn::Result<Member> {
    let exec = runtime::exec();
    let sig = &method.sig;
    if sig.asyncness.is_none() {
        return Err(syn::Error::new_spanned(
            sig.fn_token,
            "a growler method is an `async fn`. Add `async`, or mark a helper with #[growl(skip)]",
        ));
    }
    let receiver = match sig.inputs.first() {
        Some(FnArg::Receiver(receiver)) => {
            receiver.reference.is_some() && receiver.mutability.is_none()
        }
        _ => false,
    };
    if !receiver {
        return Err(syn::Error::new_spanned(
            &sig.ident,
            "a growler method takes `&self`. Mark a helper with #[growl(skip)]",
        ));
    }
    let ReturnType::Type(_, ret) = &sig.output else {
        return Err(syn::Error::new_spanned(
            &sig.ident,
            "growler method must have a return type",
        ));
    };
    let name = method_meta
        .name
        .clone()
        .unwrap_or_else(|| camel(&sig.ident.to_string()));
    let rust_name = &sig.ident;
    let mut args_schema = Vec::new();
    let mut decoded = Vec::new();
    let mut passed = Vec::new();
    let typed = sig.inputs.iter().filter_map(|input| match input {
        FnArg::Typed(pat) => Some(pat),
        FnArg::Receiver(_) => None,
    });
    for (index, (pat, param)) in typed.zip(params).enumerate() {
        if index == 0 && last_ident(&pat.ty) == "Ctx" {
            passed.push(quote!(&ctx));
            continue;
        }
        let Pat::Ident(binding) = pat.pat.as_ref() else {
            return Err(syn::Error::new_spanned(
                &pat.pat,
                "a growler argument is a plain name: `id: i64`",
            ));
        };
        let arg_ty = &pat.ty;
        let arg_name = param
            .name
            .clone()
            .unwrap_or_else(|| camel(&binding.ident.to_string()));
        let default = match &param.default {
            Some(expr) => format!(" = {}", default_literal(expr)?),
            None => String::new(),
        };
        let head = format!(
            "{}{arg_name}: ",
            if args_schema.is_empty() { "" } else { ", " }
        );
        args_schema.push(quote! {
            out.push_str(#head);
            out.push_str(&<#arg_ty as #exec::SchemaType>::schema_type());
            out.push_str(#default);
        });
        let local = quote::format_ident!("arg_{}", decoded.len());
        decoded.push(quote!(let #local: #arg_ty = call.decode(#arg_name)?;));
        passed.push(quote!(#local));
    }
    let mut annotations = String::new();
    if let Some(bound) = method_meta.bounded {
        annotations.push_str(&format!(" @bounded({bound})"));
    }
    if method_meta.mutate {
        annotations.push_str(" @mutate");
    }
    if method_meta.batch {
        annotations.push_str(" @batch");
    }
    annotations.push('\n');
    let line = if method_meta.field {
        if !args_schema.is_empty() {
            return Err(syn::Error::new_spanned(
                &sig.ident,
                "#[growl(field)] is for a member without arguments",
            ));
        }
        let head = format!("  {name}: ");
        quote! {
            out.push_str(#head);
            out.push_str(&<#ret as #exec::SchemaType>::schema_type());
            out.push_str(#annotations);
        }
    } else {
        let head = format!("  {name}(");
        quote! {
            out.push_str(#head);
            #(#args_schema)*
            out.push_str(") -> ");
            out.push_str(&<#ret as #exec::SchemaType>::schema_type());
            out.push_str(#annotations);
        }
    };
    let arm = quote! {
        #name => {
            #(#decoded)*
            #exec::Resolved::resolved(<#ty>::#rust_name(&this, #(#passed),*).await)
        }
    };
    Ok(Member { name, line, arm })
}

/// How many key parameters `resolve` takes after the context.
fn resolve_keys(method: &ImplItemFn) -> syn::Result<usize> {
    let sig = &method.sig;
    let malformed = || {
        syn::Error::new_spanned(
            &sig.ident,
            "`resolve` is `async fn resolve(ctx: &Ctx<'_>, <key fields>) -> Result<Self, exec::Error>`",
        )
    };
    if sig.asyncness.is_none() {
        return Err(malformed());
    }
    let mut inputs = sig.inputs.iter();
    match inputs.next() {
        Some(FnArg::Typed(pat)) if last_ident(&pat.ty) == "Ctx" => {}
        _ => return Err(malformed()),
    }
    Ok(inputs.count())
}
