use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, Ident};

use crate::{
    runtime::{EXEC, WIRE},
    ty::{self, meta, must_meta, schema_name, schema_ty},
};

pub fn expand(input: TokenStream) -> TokenStream {
    let input: DeriveInput = match syn::parse2(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    let name = &input.ident;
    let kind = match meta(&input.attrs) {
        Ok(kind) => kind,
        Err(error) => return error.to_compile_error(),
    };
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Unit => unit_tokens(name, &kind),
            Fields::Named(_) => struct_tokens(name, &kind, &data.fields),
            Fields::Unnamed(_) => {
                syn::Error::new(Span::call_site(), "GrowlType struct fields must be named")
                    .to_compile_error()
            }
        },
        Data::Enum(data) => enum_tokens(name, &data.variants),
        Data::Union(_) => syn::Error::new(Span::call_site(), "GrowlType does not support unions")
            .to_compile_error(),
    }
}

fn unit_tokens(name: &Ident, kind: &ty::Meta) -> TokenStream {
    let keyword = if kind.object { "object" } else { "struct" };
    let body = format!("{keyword} {name} {{}}\n");
    let fill = if kind.object {
        quote!(#EXEC::Output::Scope)
    } else {
        quote!(#EXEC::Output::Struct(vec![]))
    };
    let register = register_type(name, &body);
    quote! {
        impl #name {
            pub const GROWL_TYPE: &'static str = #body;

            pub async fn resolve_entity(_call: &#EXEC::FieldCall) -> Result<Self, #EXEC::ExecError> {
                Ok(Self)
            }
        }

        impl #EXEC::Fill for #name {
            fn fill(&self) -> #EXEC::Output {
                #fill
            }
        }

        impl Default for #name {
            fn default() -> Self {
                Self
            }
        }

        #register
    }
}

fn struct_tokens(name: &Ident, kind: &ty::Meta, fields: &Fields) -> TokenStream {
    let Fields::Named(named) = fields else {
        return syn::Error::new(Span::call_site(), "GrowlType struct fields must be named")
            .to_compile_error();
    };
    let keyword = if kind.object { "object" } else { "struct" };
    let mut members = String::new();
    let mut filled = Vec::new();
    let mut decoded = Vec::new();
    let mut key_fields = Vec::new();
    for field in &named.named {
        let ident = field.ident.as_ref().expect("named field");
        let field_meta = must_meta(&field.attrs);
        if field_meta.wire {
            decoded.push(quote!(#ident: ::core::default::Default::default()));
            continue;
        }
        let schema = schema_name(&ident.to_string(), &field_meta);
        let ty_text = schema_ty(&field.ty);
        let bound = field_meta
            .bounded
            .map(|bound| format!(" @bounded({bound})"))
            .unwrap_or_default();
        let key = if field_meta.key { " @key" } else { "" };
        if field_meta.key {
            key_fields.push((
                schema.clone(),
                ident.clone(),
                ty::is_scalar(&field.ty),
                ty::last_ident(&field.ty),
            ));
        }
        members.push_str(&format!("  {schema}: {ty_text}{bound}{key}\n"));
        filled.push(fill_field(&schema, ident, &field.ty));
        decoded.push(decode_field(&schema, ident, &field.ty));
    }
    let body = format!("{keyword} {name} {{\n{members}}}\n");
    let struct_fields: Vec<_> = named
        .named
        .iter()
        .filter(|field| !must_meta(&field.attrs).wire)
        .map(|field| {
            let ident = field.ident.as_ref().unwrap();
            let field_meta = must_meta(&field.attrs);
            let schema = schema_name(&ident.to_string(), &field_meta);
            let output = output_expr(quote!(&self.#ident), &field.ty);
            quote!((#schema.into(), #EXEC::output_wire(#output)))
        })
        .collect();
    let id_expr = key_expr(&key_fields);
    let fill = if kind.object && filled.is_empty() {
        quote!(#EXEC::Output::Object { id: #id_expr, filled: vec![] })
    } else if kind.object {
        quote! {
            #EXEC::Output::Object {
                id: #id_expr,
                filled: vec![#(#filled),*],
            }
        }
    } else {
        quote! {
            #EXEC::Output::Struct(vec![#(#struct_fields),*])
        }
    };
    let from_call = from_call_tokens(name, kind.object, &named.named);
    let defaults = default_fields(&named.named);
    let register = register_type(name, &body);
    quote! {
        impl #name {
            pub const GROWL_TYPE: &'static str = #body;
            #from_call
        }

        impl Default for #name {
            fn default() -> Self {
                Self { #(#defaults),* }
            }
        }

        impl #EXEC::Fill for #name {
            fn fill(&self) -> #EXEC::Output {
                #fill
            }
        }

        impl #EXEC::FromWire for #name {
            fn from_wire(value: &#WIRE::WireValue) -> Result<Self, ()> {
                let Some(entries) = value.as_map() else {
                    return Err(());
                };
                Ok(Self { #(#decoded),* })
            }
        }

        #register
    }
}

fn key_expr(keys: &[(String, Ident, bool, String)]) -> TokenStream {
    match keys {
        [] => quote!(#WIRE::WireValue::Null),
        [(_, ident, scalar, _)] => key_wire(ident, *scalar),
        many => {
            let entries = many.iter().map(|(schema, ident, scalar, _)| {
                let value = key_wire(ident, *scalar);
                quote!((#schema.into(), #value))
            });
            quote!(#WIRE::WireValue::Map(vec![#(#entries),*]))
        }
    }
}

fn key_wire(ident: &Ident, scalar: bool) -> TokenStream {
    if scalar {
        quote!(#EXEC::ToWire::to_wire(&self.#ident))
    } else {
        quote!(#EXEC::output_wire(#EXEC::Fill::fill(&self.#ident)))
    }
}

fn key_decode(label: &str, kind: &str, value: TokenStream) -> TokenStream {
    if kind == "i64" {
        let missing = label.to_owned();
        quote!(#value.as_int().ok_or_else(|| #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, #missing))?)
    } else if matches!(kind, "String" | "str" | "Id" | "DateTime" | "Json") {
        let missing = label.to_owned();
        quote!(#value.as_text().map(str::to_owned).ok_or_else(|| #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, #missing))?)
    } else {
        let missing = label.to_owned();
        quote!(#EXEC::FromWire::from_wire(#value).map_err(|_| #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, #missing))?)
    }
}

fn from_call_tokens(
    name: &Ident,
    object: bool,
    fields: &syn::punctuated::Punctuated<syn::Field, syn::token::Comma>,
) -> TokenStream {
    if !object {
        return quote!();
    }
    let _ = name;
    let keys: Vec<_> = fields
        .iter()
        .filter(|field| {
            let field_meta = must_meta(&field.attrs);
            field_meta.key && !field_meta.wire
        })
        .collect();
    if keys.is_empty() {
        return quote! {
            pub async fn resolve_entity(_call: &#EXEC::FieldCall) -> Result<Self, #EXEC::ExecError> {
                Ok(Self::default())
            }
        };
    }
    let parent = quote! {
        let #EXEC::Parent::Entity { id, .. } = call.parent() else {
            return Err(#EXEC::ExecError::new(#EXEC::ErrorCode::BadSelection, "unknown field"));
        };
    };
    if keys.len() == 1 {
        let field = keys[0];
        let ident = field.ident.as_ref().unwrap();
        let field_meta = must_meta(&field.attrs);
        let schema = schema_name(&ident.to_string(), &field_meta);
        let kind = ty::last_ident(&field.ty);
        let decode = key_decode(&schema, &kind, quote!(id));
        return quote! {
            pub async fn resolve_entity(call: &#EXEC::FieldCall) -> Result<Self, #EXEC::ExecError> {
                let ctx = call.ctx();
                #parent
                let #ident = #decode;
                Self::resolve(&ctx, #ident).await
            }
        };
    }
    let decodes = keys.iter().map(|field| {
        let ident = field.ident.as_ref().unwrap();
        let field_meta = must_meta(&field.attrs);
        let schema = schema_name(&ident.to_string(), &field_meta);
        let kind = ty::last_ident(&field.ty);
        let decode = key_decode(&schema, &kind, quote!(value));
        quote! {
            let #ident = {
                let value = entries.iter().find(|(key, _)| key == #schema).map(|(_, value)| value).ok_or_else(|| #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, #schema))?;
                #decode
            };
        }
    });
    let idents = keys.iter().map(|field| field.ident.as_ref().unwrap());
    quote! {
        pub async fn resolve_entity(call: &#EXEC::FieldCall) -> Result<Self, #EXEC::ExecError> {
            let ctx = call.ctx();
            #parent
            let entries = id.as_map().ok_or_else(|| #EXEC::ExecError::new(#EXEC::ErrorCode::BadRequest, "key"))?;
            #(#decodes)*
            Self::resolve(&ctx, #(#idents),*).await
        }
    }
}

fn default_fields(
    fields: &syn::punctuated::Punctuated<syn::Field, syn::token::Comma>,
) -> Vec<TokenStream> {
    fields
        .iter()
        .map(|field| {
            let ident = field.ident.as_ref().unwrap();
            quote!(#ident: Default::default())
        })
        .collect()
}

fn register_type(name: &Ident, body: &str) -> TokenStream {
    let static_name = format_ident!("GROWL_REG_TYPE_{}", shout(name.to_string().as_str()));
    quote! {
        #[#EXEC::linkme::distributed_slice(#EXEC::TYPES)]
        #[linkme(crate = #EXEC::linkme)]
        static #static_name: #EXEC::TypeReg = #EXEC::TypeReg { schema: #body };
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

fn fill_field(schema: &str, ident: &Ident, ty: &syn::Type) -> TokenStream {
    let output = output_expr(quote!(&self.#ident), ty);
    quote!((#schema.into(), #output))
}

fn output_expr(expr: TokenStream, ty: &syn::Type) -> TokenStream {
    let ident = ty::last_ident(ty);
    if ident == "Option" {
        let inner = ty::angle_inner(ty).expect("Option");
        let some = output_expr(quote!(value), inner);
        return quote!(match #expr { Some(value) => #some, None => #EXEC::Output::Null });
    }
    if ident == "Vec" && ty::angle_inner(ty).is_some_and(|inner| ty::last_ident(inner) != "u8") {
        let inner = ty::angle_inner(ty).expect("Vec");
        let item = output_expr(quote!(item), inner);
        return quote!(#EXEC::Output::List((#expr).iter().map(|item| #item).collect()));
    }
    if ty::is_scalar(ty) {
        return quote!(#EXEC::Output::Scalar(#EXEC::ToWire::to_wire(#expr)));
    }
    quote!(#EXEC::Fill::fill(#expr))
}

fn decode_field(schema: &str, ident: &Ident, ty: &syn::Type) -> TokenStream {
    let decoded = decode_expr(schema, ty);
    quote!(#ident: #decoded)
}

fn decode_expr(schema: &str, ty: &syn::Type) -> TokenStream {
    let ident = ty::last_ident(ty);
    if ident == "Option" {
        let inner = ty::angle_inner(ty).expect("Option");
        if ty::last_ident(inner) == "Vec" {
            let item = ty::angle_inner(inner).expect("Vec").clone();
            return quote! {
                match entries.iter().find(|(key, _)| key == #schema).map(|(_, value)| value) {
                    None | Some(#WIRE::WireValue::Null) => None,
                    Some(#WIRE::WireValue::Array(items)) => Some(
                        items.iter().map(<#item as #EXEC::FromWire>::from_wire).collect::<Result<Vec<_>, _>>()?,
                    ),
                    Some(_) => return Err(()),
                }
            };
        }
        let inner_ty = inner.clone();
        return quote! {
            match entries.iter().find(|(key, _)| key == #schema).map(|(_, value)| value) {
                None | Some(#WIRE::WireValue::Null) => None,
                Some(value) => Some(<#inner_ty as #EXEC::FromWire>::from_wire(value)?),
            }
        };
    }
    if ident == "Vec" && ty::angle_inner(ty).is_some_and(|inner| ty::last_ident(inner) != "u8") {
        let inner = ty::angle_inner(ty).expect("Vec").clone();
        return quote! {{
            let Some(#WIRE::WireValue::Array(items)) = entries
                .iter()
                .find(|(key, _)| key == #schema)
                .map(|(_, value)| value)
            else {
                return Err(());
            };
            items
                .iter()
                .map(<#inner as #EXEC::FromWire>::from_wire)
                .collect::<Result<Vec<_>, _>>()?
        }};
    }
    let ty = ty.clone();
    quote! {{
        let Some(value) = entries.iter().find(|(key, _)| key == #schema).map(|(_, value)| value) else {
            return Err(());
        };
        <#ty as #EXEC::FromWire>::from_wire(value)?
    }}
}

fn enum_tokens(
    name: &Ident,
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::token::Comma>,
) -> TokenStream {
    let mut members = String::new();
    let mut fill_arms = Vec::new();
    let mut as_str = Vec::new();
    let mut parse = Vec::new();
    let mut decode = Vec::new();
    let data = variants.iter().any(|variant| !variant.fields.is_empty());
    for variant in variants {
        let ident = &variant.ident;
        let field_meta = must_meta(&variant.attrs);
        let tag = field_meta.name.clone().unwrap_or_else(|| ident.to_string());
        if variant.fields.is_empty() {
            members.push_str(&format!("  {tag}\n"));
            as_str.push(quote!(Self::#ident => #tag));
            parse.push(quote!(#tag => Some(Self::#ident)));
            if data {
                fill_arms.push(quote! {
                    Self::#ident => #EXEC::Output::Enum {
                        tag: #tag.into(),
                        body: vec![],
                    }
                });
                decode.push(quote! {
                    #tag => {
                        if !matches!(entries[0].1, #WIRE::WireValue::Null) {
                            return Err(());
                        }
                        Ok(Self::#ident)
                    }
                });
            } else {
                fill_arms.push(
                    quote!(Self::#ident => #EXEC::Output::Scalar(#WIRE::WireValue::Text(#tag.into()))),
                );
            }
            continue;
        }
        let Fields::Named(named) = &variant.fields else {
            return syn::Error::new(Span::call_site(), "enum fields must be named")
                .to_compile_error();
        };
        let mut field_text = String::new();
        let mut binds = Vec::new();
        let mut decoded = Vec::new();
        let mut body = Vec::new();
        for (index, field) in named.named.iter().enumerate() {
            let field_ident = field.ident.as_ref().expect("named");
            let schema = schema_name(&field_ident.to_string(), &must_meta(&field.attrs));
            if index > 0 {
                field_text.push_str(", ");
            }
            field_text.push_str(&format!("{schema}: {}", schema_ty(&field.ty)));
            binds.push(field_ident.clone());
            decoded.push(decode_field(&schema, field_ident, &field.ty));
            let output = output_expr(quote!(#field_ident), &field.ty);
            body.push(quote!((#schema.into(), #output)));
        }
        members.push_str(&format!("  {tag} {{ {field_text} }}\n"));
        fill_arms.push(quote! {
            Self::#ident { #(#binds),* } => #EXEC::Output::Enum {
                tag: #tag.into(),
                body: vec![#(#body),*],
            }
        });
        decode.push(quote! {
            #tag => {
                let Some(fields) = entries[0].1.as_map() else { return Err(()); };
                let entries = fields;
                Ok(Self::#ident { #(#decoded),* })
            }
        });
    }
    let body = format!("enum {name} {{\n{members}}}\n");
    let unit = if data {
        quote!()
    } else {
        quote! {
            impl #name {
                pub fn as_str(self) -> &'static str {
                    match self { #(#as_str,)* }
                }

                pub fn parse(raw: &str) -> Option<Self> {
                    match raw {
                        #(#parse,)*
                        _ => None,
                    }
                }
            }

            impl #EXEC::ToWire for #name {
                fn to_wire(&self) -> #WIRE::WireValue {
                    #WIRE::WireValue::Text(self.as_str().into())
                }
            }

            impl #EXEC::FromWire for #name {
                fn from_wire(value: &#WIRE::WireValue) -> Result<Self, ()> {
                    value.as_text().and_then(Self::parse).ok_or(())
                }
            }
        }
    };
    let data_decode = if data {
        quote! {
            impl #EXEC::FromWire for #name {
                fn from_wire(value: &#WIRE::WireValue) -> Result<Self, ()> {
                    let Some(entries) = value.as_map() else { return Err(()); };
                    if entries.len() != 1 { return Err(()); }
                    match entries[0].0.as_str() {
                        #(#decode,)*
                        _ => Err(()),
                    }
                }
            }
        }
    } else {
        quote!()
    };
    let default_enum = enum_default(name, variants);
    let register = register_type(name, &body);
    quote! {
        impl #name {
            pub const GROWL_TYPE: &'static str = #body;
        }

        impl #EXEC::Fill for #name {
            fn fill(&self) -> #EXEC::Output {
                match self { #(#fill_arms,)* }
            }
        }

        #default_enum
        #unit
        #data_decode
        #register
    }
}

fn enum_default(
    name: &Ident,
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::token::Comma>,
) -> TokenStream {
    let Some(first) = variants.first() else {
        return quote!();
    };
    let ident = &first.ident;
    let value = match &first.fields {
        Fields::Unit => quote!(Self::#ident),
        Fields::Named(named) => {
            let fields = named.named.iter().map(|field| {
                let field_ident = field.ident.as_ref().unwrap();
                quote!(#field_ident: Default::default())
            });
            quote!(Self::#ident { #(#fields),* })
        }
        Fields::Unnamed(_) => quote!(Self::#ident(Default::default())),
    };
    quote! {
        impl Default for #name {
            fn default() -> Self {
                #value
            }
        }
    }
}
