use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{
    parse::{Parse, ParseStream},
    FnArg, Ident, ImplItem, ItemImpl, LitStr, Pat, ReturnType, Token, Type,
};

use crate::{
    runtime::EXEC,
    ty::{self, camel, last_ident, meta, pascal, schema_ty},
};

pub fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut item: ItemImpl = match syn::parse2(item) {
        Ok(item) => item,
        Err(error) => return error.to_compile_error(),
    };
    if item.trait_.is_some() {
        return syn::Error::new(
            Span::call_site(),
            "#[object] goes on `impl Type`, not a trait",
        )
        .to_compile_error();
    }
    let parsed = match syn::parse2::<ObjectAttr>(attr) {
        Ok(parsed) => parsed,
        Err(error) => return error.to_compile_error(),
    };
    let root = parsed.root;
    let ty = item.self_ty.clone();
    let type_name = last_ident(&ty);
    let schema_type = parsed.name.unwrap_or_else(|| type_name.clone());
    let reg_name = if root {
        "$root".to_owned()
    } else {
        schema_type.clone()
    };
    let mut arms = Vec::new();
    let mut variants = Vec::new();
    let mut schema_names = Vec::new();
    let mut members = String::new();
    for impl_item in &mut item.items {
        let ImplItem::Fn(method) = impl_item else {
            continue;
        };
        let method_meta = match meta(&method.attrs) {
            Ok(meta) => meta,
            Err(error) => return error.to_compile_error(),
        };
        if method_meta.wire {
            ty::drop_growl(&mut method.attrs);
            for input in &mut method.sig.inputs {
                if let FnArg::Typed(pat) = input {
                    ty::drop_growl(&mut pat.attrs);
                }
            }
            continue;
        }
        let schema_name = method_meta
            .name
            .clone()
            .unwrap_or_else(|| camel(&method.sig.ident.to_string()));
        members.push_str(&match member_line(&schema_name, method, &method_meta) {
            Ok(line) => line,
            Err(error) => return error.to_compile_error(),
        });
        variants.push(format_ident!("{}", pascal(&schema_name)));
        schema_names.push(schema_name.clone());
        arms.push(method_arm(&ty, &schema_name, method));
        ty::drop_growl(&mut method.attrs);
        for input in &mut method.sig.inputs {
            if let FnArg::Typed(pat) = input {
                ty::drop_growl(&mut pat.attrs);
            }
        }
    }
    let enum_name = format_ident!("{type_name}Field");
    let static_name = format_ident!("GROWL_REG_OBJECT_{}", shout(&type_name));
    let object_src = if root {
        format!("$root {{\n{members}}}\n")
    } else if members.is_empty() {
        String::new()
    } else {
        format!("object {schema_type} {{\n{members}}}\n")
    };
    let parse_pairs: Vec<_> = variants
        .iter()
        .zip(schema_names.iter())
        .map(|(variant, schema_name)| quote!(#schema_name => Some(Self::#variant)))
        .collect();
    quote! {
        #item

        pub enum #enum_name {
            #(#variants),*
        }

        impl #enum_name {
            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    #(#parse_pairs,)*
                    _ => None,
                }
            }

            pub async fn dispatch(
                call: &#EXEC::FieldCall,
            ) -> Result<#EXEC::Output, #EXEC::ExecError> {
                let this = #ty::resolve_entity(call).await?;
                let ctx = call.ctx();
                let Some(field) = Self::parse(call.field_name()) else {
                    return Err(#EXEC::ExecError::new(
                        #EXEC::ErrorCode::BadSelection,
                        "unknown field",
                    ));
                };
                match field {
                    #(#arms)*
                }
            }
        }

        #[#EXEC::linkme::distributed_slice(#EXEC::OBJECTS)]
        #[linkme(crate = #EXEC::linkme)]
        static #static_name: #EXEC::ObjectReg = #EXEC::ObjectReg {
            name: #reg_name,
            schema: #object_src,
            call: |call| Box::pin(#enum_name::dispatch(call)),
        };
    }
}

struct ObjectAttr {
    root: bool,
    name: Option<String>,
}

impl Parse for ObjectAttr {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        if input.is_empty() {
            return Ok(Self {
                root: false,
                name: None,
            });
        }
        let mut root = false;
        let mut name = None;
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            if key == "root" {
                root = true;
            } else if key == "name" {
                input.parse::<Token![=]>()?;
                let parsed: LitStr = input.parse()?;
                name = Some(parsed.value());
            } else {
                return Err(syn::Error::new(
                    key.span(),
                    "expected #[object], #[object(root)], or #[object(name = \"...\")]",
                ));
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(Self { root, name })
    }
}

fn member_line(
    schema_name: &str,
    method: &syn::ImplItemFn,
    method_meta: &ty::Meta,
) -> syn::Result<String> {
    let mut args = String::new();
    for input in &method.sig.inputs {
        let FnArg::Typed(pat) = input else {
            continue;
        };
        if last_ident(&pat.ty) == "Ctx" {
            continue;
        }
        let name = pat_name(&pat.pat);
        let arg_meta = meta(&pat.attrs)?;
        let arg_name = arg_meta.name.clone().unwrap_or_else(|| camel(&name));
        if !args.is_empty() {
            args.push_str(", ");
        }
        args.push_str(&format!("{arg_name}: {}", schema_ty(&pat.ty)));
        if let Some(default) = &arg_meta.default {
            args.push_str(" = ");
            args.push_str(&ty::growl_literal(default));
        }
    }
    let ret = match &method.sig.output {
        ReturnType::Type(_, ty) => schema_ty(ty),
        ReturnType::Default => {
            return Err(syn::Error::new_spanned(
                &method.sig.ident,
                "growler method must have a return type",
            ));
        }
    };
    let mut ann = String::new();
    if let Some(bound) = method_meta.bounded {
        ann.push_str(&format!(" @bounded({bound})"));
    }
    if method_meta.mutate {
        ann.push_str(" @mutate");
    }
    if method_meta.batch {
        ann.push_str(" @batch");
    }
    if method_meta.field {
        return Ok(format!("  {schema_name}: {ret}{ann}\n"));
    }
    Ok(format!("  {schema_name}({args}) -> {ret}{ann}\n"))
}

fn method_arm(ty: &Type, schema_name: &str, method: &syn::ImplItemFn) -> TokenStream {
    let rust_name = &method.sig.ident;
    let variant = format_ident!("{}", pascal(schema_name));
    let mut args = Vec::new();
    for input in &method.sig.inputs {
        match input {
            FnArg::Receiver(_) => continue,
            FnArg::Typed(pat) => {
                if last_ident(&pat.ty) == "Ctx" {
                    args.push(quote!(&ctx));
                    continue;
                }
                let name = pat_name(&pat.pat);
                let arg_meta = match meta(&pat.attrs) {
                    Ok(meta) => meta,
                    Err(error) => return error.to_compile_error(),
                };
                let key = arg_meta.name.clone().unwrap_or_else(|| camel(&name));
                args.push(decode_arg(&key, &pat.ty, arg_meta.default.as_ref()));
            }
        }
    }
    let ReturnType::Type(_, ret) = &method.sig.output else {
        return quote!(Self::#variant => Ok(#EXEC::Output::Null));
    };
    let wrap = wrap_return(ret);
    let call = if last_ident(ret) == "Result" {
        quote!(let value = #ty::#rust_name(&this, #(#args),*).await?;)
    } else {
        quote!(let value = #ty::#rust_name(&this, #(#args),*).await;)
    };
    quote! {
        Self::#variant => {
            #call
            Ok(#wrap)
        }
    }
}

fn decode_arg(key: &str, ty: &Type, default: Option<&syn::Expr>) -> TokenStream {
    let ident = last_ident(ty);
    if ident == "Option" {
        let Some(inner) = ty::angle_inner(ty) else {
            return quote!(::core::compile_error!("expected Option"));
        };
        if last_ident(inner) == "Vec" {
            let Some(item) = ty::angle_inner(inner) else {
                return quote!(::core::compile_error!("expected Vec"));
            };
            if ty::is_stringish(item) {
                return quote!(call.text_list_opt(#key)?);
            }
            let item = item.clone();
            return quote!(call.wire_list_opt::<#item>(#key)?);
        }
        if last_ident(inner) == "i64" {
            let default = default_tokens(default);
            return quote!(call.int_opt(#key, #default)?);
        }
        if last_ident(inner) == "f64" {
            let default = default_tokens(default);
            return quote!(call.float_opt(#key, #default)?);
        }
        if ty::is_stringish(inner) {
            let default = text_default(default);
            return quote!(call.text_opt(#key, #default)?);
        }
        let inner = inner.clone();
        return quote!(call.wire_opt::<#inner>(#key)?);
    }
    if ident == "Vec" {
        let Some(inner) = ty::angle_inner(ty) else {
            return quote!(::core::compile_error!("expected Vec"));
        };
        if last_ident(inner) == "u8" {
            return quote!(call.wire_arg::<Vec<u8>>(#key)?);
        }
        if ty::is_stringish(inner) {
            return quote!(call.text_list(#key)?);
        }
        let inner = inner.clone();
        return quote!(call.wire_list::<#inner>(#key)?);
    }
    if ty::is_stringish(ty) {
        let default = text_default(default);
        return quote!(call.text_arg(#key, #default)?);
    }
    if ident == "i64" || ident == "i32" {
        let default = default_tokens(default);
        return quote!(call.int_arg(#key, #default)?);
    }
    if ident == "bool" {
        let default = default_tokens(default);
        return quote!(call.bool_arg(#key, #default)?);
    }
    if ident == "f64" {
        let default = default_tokens(default);
        return quote!(call.float_arg(#key, #default)?);
    }
    let ty = ty.clone();
    quote!(call.wire_arg::<#ty>(#key)?)
}

fn wrap_return(ty: &Type) -> TokenStream {
    let inner = ty::strip_result(ty);
    let ident = last_ident(inner);
    if ident == "Option" {
        let Some(option_inner) = ty::angle_inner(inner) else {
            return quote!(::core::compile_error!("expected Option"));
        };
        if ty::is_scalar(option_inner) {
            return quote! {
                match value {
                    Some(item) => #EXEC::Output::Scalar(#EXEC::ToWire::to_wire(&item)),
                    None => #EXEC::Output::Null,
                }
            };
        }
        return quote! {
            match value {
                Some(item) => #EXEC::Fill::fill(&item),
                None => #EXEC::Output::Null,
            }
        };
    }
    if ident == "Vec" {
        let Some(item) = ty::angle_inner(inner) else {
            return quote!(::core::compile_error!("expected Vec"));
        };
        if last_ident(item) == "u8" {
            return quote!(#EXEC::Output::Scalar(#EXEC::ToWire::to_wire(&value)));
        }
        if last_ident(item) == "Result" {
            return quote! {
                #EXEC::Output::List(value.into_iter().map(|item| match item {
                    Ok(item) => #EXEC::Fill::fill(&item),
                    Err(error) => #EXEC::Output::Error(error),
                }).collect())
            };
        }
        if ty::is_scalar(item) {
            return quote! {
                #EXEC::Output::List(value.into_iter().map(|item| {
                    #EXEC::Output::Scalar(#EXEC::ToWire::to_wire(&item))
                }).collect())
            };
        }
        return quote! {
            #EXEC::Output::List(value.into_iter().map(|item| #EXEC::Fill::fill(&item)).collect())
        };
    }
    if ty::is_scalar(inner) {
        return quote!(#EXEC::Output::Scalar(
            #EXEC::ToWire::to_wire(&value)
        ));
    }
    quote!(#EXEC::Fill::fill(&value))
}

fn text_default(default: Option<&syn::Expr>) -> TokenStream {
    match default {
        Some(value) => quote!(Some(#value)),
        None => quote!(None::<&str>),
    }
}

fn default_tokens(default: Option<&syn::Expr>) -> TokenStream {
    default
        .cloned()
        .map(|value| quote!(Some(#value)))
        .unwrap_or_else(|| quote!(None))
}

fn pat_name(pat: &Pat) -> String {
    match pat {
        Pat::Ident(ident) => ident.ident.to_string(),
        _ => String::new(),
    }
}

fn shout(name: &str) -> String {
    let mut out = String::new();
    for (index, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            out.push('_');
        }
        out.extend(ch.to_uppercase());
    }
    out
}
