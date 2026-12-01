use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{
    parse::{Parse, ParseStream},
    FnArg, Ident, ImplItem, ItemImpl, LitStr, Pat, ReturnType, Token, Type,
};

use crate::{
    runtime::EXEC,
    ty::{self, camel, growl_literal, last_ident, must_meta, pascal, schema_ty, strip_result},
};

pub fn expand(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = match syn::parse2(item) {
        Ok(item) => item,
        Err(error) => return error.to_compile_error(),
    };
    let target = match target_from_attr(attr) {
        Ok(target) => target,
        Err(error) => return error.to_compile_error(),
    };
    expand_known(item, target)
}

enum Target {
    Root,
    Object(String),
}

impl Target {
    fn const_suffix(&self) -> String {
        match self {
            Self::Root => "ROOT".into(),
            Self::Object(name) => shout(name),
        }
    }

    fn enum_name(&self) -> String {
        match self {
            Self::Root => "Root".into(),
            Self::Object(name) => name.clone(),
        }
    }

    fn parent_match(&self) -> TokenStream {
        match self {
            Self::Root => quote!(matches!(call.parent(), #EXEC::Parent::Root)),
            Self::Object(name) => quote! {
                matches!(
                    call.parent(),
                    #EXEC::Parent::Scope(ty) | #EXEC::Parent::Entity { ty, .. } if ty == #name
                )
            },
        }
    }
}

struct ResolveAttr {
    root: bool,
    object: Option<String>,
}

impl Parse for ResolveAttr {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let key: Ident = input.parse()?;
        if key == "root" {
            return Ok(Self {
                root: true,
                object: None,
            });
        }
        if key == "object" {
            input.parse::<Token![=]>()?;
            let name: LitStr = input.parse()?;
            if name.value().is_empty() {
                return Err(syn::Error::new(name.span(), "object name is empty"));
            }
            return Ok(Self {
                root: false,
                object: Some(name.value()),
            });
        }
        Err(syn::Error::new(
            key.span(),
            "expected #[resolve(object = \"Name\")] or #[resolve(root)]",
        ))
    }
}

fn target_from_attr(attr: TokenStream) -> syn::Result<Target> {
    let parsed: ResolveAttr = syn::parse2(attr)?;
    if parsed.root {
        return Ok(Target::Root);
    }
    Ok(Target::Object(parsed.object.ok_or_else(|| {
        syn::Error::new(Span::call_site(), "expected an object name")
    })?))
}

fn expand_known(mut item: ItemImpl, target: Target) -> TokenStream {
    let Some((_, trait_path, for_token)) = item.trait_.clone() else {
        return syn::Error::new(
            Span::call_site(),
            "resolve impl must be `impl Trait for Type`",
        )
        .to_compile_error();
    };
    let trait_name = trait_path.segments.last().expect("trait").ident.clone();
    let store = item.self_ty.clone();
    item.trait_ = Some((None, syn::parse_quote!(#trait_name), for_token));
    let mut signatures = Vec::new();
    let mut arms = Vec::new();
    let mut variants = Vec::new();
    let mut members = String::new();
    for impl_item in &mut item.items {
        let ImplItem::Fn(method) = impl_item else {
            continue;
        };
        let method_meta = must_meta(&method.attrs);
        let schema_name = method_meta
            .name
            .clone()
            .unwrap_or_else(|| camel(&method.sig.ident.to_string()));
        if !method_meta.wire {
            members.push_str(&member_line(&schema_name, method, &method_meta));
        }
        variants.push((
            schema_name.clone(),
            format_ident!("{}", pascal(&schema_name)),
        ));
        arms.push(method_arm(&trait_name, &schema_name, method));
        ty::drop_growl(&mut method.attrs);
        for input in &mut method.sig.inputs {
            if let FnArg::Typed(pat) = input {
                ty::drop_growl(&mut pat.attrs);
            }
        }
        let sig = method.sig.clone();
        signatures.push(quote!(#sig;));
    }
    let const_name = format_ident!("GROWL_OBJECT_{}", target.const_suffix());
    let enum_name = format_ident!("{}Field", target.enum_name());
    let variant_idents: Vec<_> = variants.iter().map(|(_, ident)| ident.clone()).collect();
    let object_src = if members.is_empty() {
        String::new()
    } else {
        match &target {
            Target::Root => format!("$root {{\n{members}}}\n"),
            Target::Object(name) => format!("object {name} {{\n{members}}}\n"),
        }
    };
    let parent_match = target.parent_match();
    let parse_arms = variants
        .iter()
        .map(|(schema_name, variant)| quote!(#schema_name => Some(Self::#variant)));
    quote! {
        pub trait #trait_name {
            #(#signatures)*
        }

        #item

        pub const #const_name: &str = #object_src;

        pub enum #enum_name {
            #(#variant_idents),*
        }

        impl #enum_name {
            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    #(#parse_arms,)*
                    _ => None,
                }
            }

            pub async fn dispatch(
                store: &mut #store,
                call: &#EXEC::FieldCall,
            ) -> Result<#EXEC::Output, #EXEC::ExecError> {
                if !#parent_match {
                    return Err(#EXEC::ExecError::new(
                        #EXEC::ErrorCode::BadSelection,
                        "unknown field",
                    ));
                }
                let Some(field) = Self::parse(call.field_name()) else {
                    return Err(#EXEC::ExecError::new(
                        #EXEC::ErrorCode::BadSelection,
                        "unknown field",
                    ));
                };
                let ctx = call.ctx();
                match field {
                    #(#arms)*
                }
            }
        }
    }
}

fn member_line(schema_name: &str, method: &syn::ImplItemFn, method_meta: &ty::Meta) -> String {
    let mut args = String::new();
    for input in &method.sig.inputs {
        let FnArg::Typed(pat) = input else {
            continue;
        };
        let name = pat_name(&pat.pat);
        if last_ident(&pat.ty) == "Ctx" || name == "parent" {
            continue;
        }
        let arg_meta = must_meta(&pat.attrs);
        let arg_name = arg_meta.name.clone().unwrap_or_else(|| camel(&name));
        if !args.is_empty() {
            args.push_str(", ");
        }
        args.push_str(&format!("{arg_name}: {}", schema_ty(&pat.ty)));
        if let Some(default) = &arg_meta.default {
            args.push_str(" = ");
            args.push_str(&growl_literal(default));
        }
    }
    let ret = match &method.sig.output {
        ReturnType::Type(_, ty) => schema_ty(ty),
        ReturnType::Default => "bool".into(),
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
        return format!("  {schema_name}: {ret}{ann}\n");
    }
    format!("  {schema_name}({args}) -> {ret}{ann}\n")
}

fn method_arm(trait_name: &syn::Ident, schema_name: &str, method: &syn::ImplItemFn) -> TokenStream {
    let rust_name = &method.sig.ident;
    let mut args = Vec::new();
    for input in &method.sig.inputs {
        match input {
            FnArg::Receiver(_) => continue,
            FnArg::Typed(pat) => {
                let name = pat_name(&pat.pat);
                if last_ident(&pat.ty) == "Ctx" {
                    args.push(quote!(&ctx));
                    continue;
                }
                if name == "parent" {
                    args.push(parent_expr(&pat.ty));
                    continue;
                }
                let arg_meta = must_meta(&pat.attrs);
                let key = arg_meta.name.clone().unwrap_or_else(|| camel(&name));
                args.push(decode_arg(&key, &pat.ty, arg_meta.default.as_ref()));
            }
        }
    }
    let ReturnType::Type(_, ret) = &method.sig.output else {
        return quote!();
    };
    let wrap = wrap_return(ret);
    let variant = format_ident!("{}", pascal(schema_name));
    quote! {
        Self::#variant => {
            let value = #trait_name::#rust_name(store, #(#args),*).await?;
            Ok(#wrap)
        }
    }
}

fn parent_expr(ty: &Type) -> TokenStream {
    let ident = last_ident(ty);
    if ident == "WireValue" {
        return quote! {
            match call.parent() {
                #EXEC::Parent::Entity { id, .. } => id.clone(),
                _ => {
                    return Err(#EXEC::ExecError::new(
                        #EXEC::ErrorCode::BadRequest,
                        "id",
                    ))
                }
            }
        };
    }
    if ident == "i64" || ident == "i32" {
        return quote! {
            match call.parent() {
                #EXEC::Parent::Entity { id, .. } => id.as_int().ok_or_else(|| {
                    #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, "id")
                })?,
                _ => {
                    return Err(#EXEC::ExecError::new(
                        #EXEC::ErrorCode::BadRequest,
                        "id",
                    ))
                }
            }
        };
    }
    quote! {
        match call.parent() {
            #EXEC::Parent::Entity { id, .. } => id.as_text().map(str::to_owned).ok_or_else(|| {
                #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, "id")
            })?,
            _ => {
                return Err(#EXEC::ExecError::new(
                    #EXEC::ErrorCode::BadRequest,
                    "id",
                ))
            }
        }
    }
}

fn decode_arg(key: &str, ty: &Type, default: Option<&syn::Expr>) -> TokenStream {
    let ident = last_ident(ty);
    if ident == "Option" {
        let inner = ty::angle_inner(ty).expect("Option");
        if last_ident(inner) == "Vec" {
            let item = ty::angle_inner(inner).expect("Vec");
            if ty::is_stringish(item) {
                return quote!(call.text_list_opt(#key)?);
            }
            let item = item.clone();
            return quote!(call.wire_list_opt::<#item>(#key)?);
        }
        let inner_ident = last_ident(inner);
        if ty::is_stringish(inner) {
            let default = default
                .cloned()
                .map(|value| quote!(Some(#value)))
                .unwrap_or_else(|| quote!(None::<&str>));
            return quote!(call.text_opt(#key, #default)?);
        }
        if inner_ident == "i64" {
            let default = default
                .cloned()
                .map(|value| quote!(Some(#value)))
                .unwrap_or_else(|| quote!(None));
            return quote!(call.int_opt(#key, #default)?);
        }
        if inner_ident == "f64" {
            let default = default
                .cloned()
                .map(|value| quote!(Some(#value)))
                .unwrap_or_else(|| quote!(None));
            return quote!(call.float_opt(#key, #default)?);
        }
        let inner = inner.clone();
        return quote!(call.wire_opt::<#inner>(#key)?);
    }
    if ident == "Vec" {
        let inner = ty::angle_inner(ty).expect("Vec");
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
        let default = default
            .cloned()
            .map(|value| quote!(Some(#value)))
            .unwrap_or_else(|| quote!(None::<&str>));
        return quote!(call.text_arg(#key, #default)?);
    }
    if ident == "i64" || ident == "i32" {
        let default = default
            .cloned()
            .map(|tokens| quote!(Some(#tokens)))
            .unwrap_or_else(|| quote!(None));
        return quote!(call.int_arg(#key, #default)?);
    }
    if ident == "bool" {
        let default = default
            .cloned()
            .map(|value| quote!(Some(#value)))
            .unwrap_or_else(|| quote!(None));
        return quote!(call.bool_arg(#key, #default)?);
    }
    if ident == "f64" {
        let default = default
            .cloned()
            .map(|value| quote!(Some(#value)))
            .unwrap_or_else(|| quote!(None));
        return quote!(call.float_arg(#key, #default)?);
    }
    let ty = ty.clone();
    quote!(call.wire_arg::<#ty>(#key)?)
}

fn wrap_return(ty: &Type) -> TokenStream {
    let inner = strip_result(ty);
    let ident = last_ident(inner);
    if ident == "Option" {
        let option_inner = ty::angle_inner(inner).expect("Option");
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
        let item = ty::angle_inner(inner).expect("Vec");
        if last_ident(item) == "u8" {
            return quote!(#EXEC::Output::Scalar(#EXEC::ToWire::to_wire(&value)));
        }
        if last_ident(item) == "Result" {
            let result_inner = ty::angle_inner(item).unwrap_or(item);
            if ty::is_scalar(result_inner) {
                return quote! {
                    #EXEC::Output::List(value.into_iter().map(|item| match item {
                        Ok(item) => #EXEC::Output::Scalar(#EXEC::ToWire::to_wire(&item)),
                        Err(error) => #EXEC::Output::Error(error),
                    }).collect())
                };
            }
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
