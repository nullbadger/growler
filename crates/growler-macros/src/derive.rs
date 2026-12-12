use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DataEnum, DeriveInput, Fields, FieldsNamed, Ident, Type};

use crate::{
    runtime,
    ty::{camel, meta, Place},
};

pub fn expand(input: TokenStream) -> TokenStream {
    match expand_input(input) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

fn expand_input(input: TokenStream) -> syn::Result<TokenStream> {
    let exec = runtime::exec();
    let input: DeriveInput = syn::parse2(input)?;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "GrowlType does not support generic types: the schema has no generics",
        ));
    }
    let kind = meta(&input.attrs, Place::Type)?;
    let name = &input.ident;
    let schema = kind.name.clone().unwrap_or_else(|| name.to_string());
    let scalar_only = |tokens: &dyn quote::ToTokens| {
        if kind.scalar {
            Err(syn::Error::new_spanned(
                tokens,
                "#[growl(scalar)] goes on a tuple struct with one field: `struct Id(String);`",
            ))
        } else {
            Ok(())
        }
    };
    let body = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Unit => {
                scalar_only(name)?;
                unit(name, &schema, kind.object)
            }
            Fields::Named(fields) => {
                scalar_only(name)?;
                record(name, &schema, kind.object, fields)?
            }
            Fields::Unnamed(fields) => {
                if !kind.scalar || fields.unnamed.len() != 1 {
                    return Err(syn::Error::new_spanned(
                        fields,
                        "GrowlType fields must be named. A tuple struct with one field can name a scalar: add #[growl(scalar)]",
                    ));
                }
                scalar(name, &schema, &fields.unnamed[0].ty)
            }
        },
        Data::Enum(data) => {
            scalar_only(name)?;
            if kind.object {
                return Err(syn::Error::new_spanned(
                    name,
                    "an enum is not an object. A value that is one of several objects is an enum whose variants hold them",
                ));
            }
            enumeration(name, &schema, data)?
        }
        Data::Union(data) => {
            return Err(syn::Error::new_spanned(
                data.union_token,
                "GrowlType does not support unions",
            ));
        }
    };
    let schema_type = quote! {
        impl #exec::SchemaType for #name {
            fn schema_type() -> ::std::string::String {
                ::std::string::String::from(#schema)
            }
        }
    };
    Ok(quote! {
        const _: () = {
            #schema_type
            #body
        };
    })
}

/// One record in the linker section. `kind` is a `TypeKind` variant, and
/// `schema` is a function named `schema` in scope.
fn registration(name: &Ident, kind: TokenStream) -> TokenStream {
    let exec = runtime::exec();
    quote! {
        #[#exec::macros::linkme::distributed_slice(#exec::macros::TYPES)]
        #[linkme(crate = #exec::macros::linkme)]
        static REG: #exec::macros::TypeReg = #exec::macros::TypeReg {
            rust: ::core::concat!(::core::module_path!(), "::", ::core::stringify!(#name)),
            kind: #exec::macros::TypeKind::#kind,
            name: <#name as #exec::SchemaType>::schema_type,
            schema,
        };
    }
}

/// `TypeKind::Object` with what its record lets resolvers do.
fn object_kind(record: &str) -> TokenStream {
    let exec = runtime::exec();
    let record = Ident::new(record, proc_macro2::Span::call_site());
    quote!(Object(#exec::macros::Record::#record))
}

struct Member {
    ident: Ident,
    ty: Type,
    schema: String,
    annotations: String,
    key: bool,
    skip: bool,
}

fn members(fields: &FieldsNamed) -> syn::Result<Vec<Member>> {
    fields
        .named
        .iter()
        .map(|field| {
            let ident = field.ident.clone().expect("named field");
            let field_meta = meta(&field.attrs, Place::Field)?;
            let mut annotations = String::new();
            if let Some(bound) = field_meta.bounded {
                annotations.push_str(&format!(" @bounded({bound})"));
            }
            if field_meta.key {
                annotations.push_str(" @key");
            }
            Ok(Member {
                schema: field_meta
                    .name
                    .clone()
                    .unwrap_or_else(|| camel(&ident.to_string())),
                ident,
                ty: field.ty.clone(),
                annotations,
                key: field_meta.key,
                skip: field_meta.skip,
            })
        })
        .collect()
}

/// `ident: <decoded>` for every field. A skipped field is not on the wire and takes its default.
fn inits(members: &[Member], decode: &TokenStream, source: &TokenStream) -> Vec<TokenStream> {
    members
        .iter()
        .map(|member| {
            let ident = &member.ident;
            if member.skip {
                return quote!(#ident: ::core::default::Default::default());
            }
            let schema = &member.schema;
            quote!(#ident: #decode(#source, #schema)?)
        })
        .collect()
}

/// Statements that append `  name: type @annotations\n` per member to `out`.
fn member_lines(members: &[Member]) -> Vec<TokenStream> {
    let exec = runtime::exec();
    members
        .iter()
        .filter(|member| !member.skip)
        .map(|member| {
            let ty = &member.ty;
            let head = format!("  {}: ", member.schema);
            let tail = format!("{}\n", member.annotations);
            quote! {
                out.push_str(#head);
                out.push_str(&<#ty as #exec::SchemaType>::schema_type());
                out.push_str(#tail);
            }
        })
        .collect()
}

fn unit(name: &Ident, schema: &str, object: bool) -> TokenStream {
    let exec = runtime::exec();
    let wire = runtime::wire();
    if !object {
        let text = format!("struct {schema} {{\n}}\n");
        let register = registration(name, quote!(Struct));
        return quote! {
            impl #exec::Fill for #name {
                fn fill(&self) -> #exec::Output {
                    #exec::Output::Struct(::std::vec::Vec::new())
                }
            }

            impl #exec::FromWire for #name {
                fn from_wire(_value: &#wire::Value) -> ::core::result::Result<Self, #exec::Mismatch> {
                    ::core::result::Result::Ok(Self)
                }
            }

            impl #exec::FromOutput for #name {
                fn from_output(_output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                    ::core::result::Result::Ok(Self)
                }
            }

            fn schema() -> ::std::string::String {
                ::std::string::String::from(#text)
            }

            #register
        };
    }
    let register = registration(name, object_kind("Unit"));
    quote! {
        impl #exec::Fill for #name {
            fn fill(&self) -> #exec::Output {
                #exec::Output::Scope
            }
        }

        impl #exec::FromWire for #name {
            fn from_wire(_value: &#wire::Value) -> ::core::result::Result<Self, #exec::Mismatch> {
                ::core::result::Result::Ok(Self)
            }
        }

        impl #exec::FromOutput for #name {
            fn from_output(_output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                ::core::result::Result::Ok(Self)
            }
        }

        impl #exec::macros::Receiver for #name {
            type Key = ();

            fn receiver(
                _call: &#exec::FieldCall,
            ) -> ::core::result::Result<::core::option::Option<Self>, #exec::Error> {
                ::core::result::Result::Ok(::core::option::Option::Some(Self))
            }

            fn key(_call: &#exec::FieldCall) -> ::core::result::Result<(), #exec::Error> {
                ::core::result::Result::Ok(())
            }
        }

        fn schema() -> ::std::string::String {
            ::std::string::String::new()
        }

        #register
    }
}

fn record(
    name: &Ident,
    schema: &str,
    object: bool,
    fields: &FieldsNamed,
) -> syn::Result<TokenStream> {
    let exec = runtime::exec();
    let wire = runtime::wire();
    let members = members(fields)?;
    let lines = member_lines(&members);
    let from_wire = inits(
        &members,
        &quote!(#exec::macros::wire_member),
        &quote!(entries),
    );
    let shown = members
        .iter()
        .filter(|member| !member.skip)
        .collect::<Vec<_>>();
    let names = shown
        .iter()
        .map(|member| &member.schema)
        .collect::<Vec<_>>();
    let idents = shown.iter().map(|member| &member.ident).collect::<Vec<_>>();
    let decode_wire = quote! {
        impl #exec::FromWire for #name {
            #[allow(unused_variables)]
            fn from_wire(value: &#wire::Value) -> ::core::result::Result<Self, #exec::Mismatch> {
                match value {
                    #wire::Value::Map(entries) => ::core::result::Result::Ok(Self { #(#from_wire),* }),
                    _ => ::core::result::Result::Err(#exec::Mismatch),
                }
            }
        }
    };
    if !object {
        if let Some(member) = members.iter().find(|member| member.key) {
            return Err(syn::Error::new_spanned(
                &member.ident,
                "#[growl(key)] is for objects. Add #[growl(object)] to the struct",
            ));
        }
        let head = format!("struct {schema} {{\n");
        let register = registration(name, quote!(Struct));
        return Ok(quote! {
            impl #exec::Fill for #name {
                fn fill(&self) -> #exec::Output {
                    #exec::Output::Struct(::std::vec![
                        #((
                            ::std::string::String::from(#names),
                            #exec::Fill::fill(&self.#idents).into_wire(),
                        )),*
                    ])
                }
            }

            #decode_wire

            impl #exec::FromOutput for #name {
                #[allow(unused_variables)]
                fn from_output(output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                    match output {
                        #exec::Output::Struct(entries)
                        | #exec::Output::Scalar(#wire::Value::Map(entries)) => {
                            ::core::result::Result::Ok(Self { #(#from_wire),* })
                        }
                        _ => ::core::result::Result::Err(#exec::Mismatch),
                    }
                }
            }

            fn schema() -> ::std::string::String {
                let mut out = ::std::string::String::from(#head);
                #(#lines)*
                out.push_str("}\n");
                out
            }

            #register
        });
    }
    let from_output = inits(
        &members,
        &quote!(#exec::macros::output_member),
        &quote!(filled),
    );
    let keys = members
        .iter()
        .filter(|member| member.key)
        .collect::<Vec<_>>();
    let key_types = keys.iter().map(|member| &member.ty).collect::<Vec<_>>();
    let key_names = keys.iter().map(|member| &member.schema).collect::<Vec<_>>();
    let key_idents = keys.iter().map(|member| &member.ident).collect::<Vec<_>>();
    let key_value = match key_idents.as_slice() {
        [] => quote!(::core::option::Option::None),
        [one] => quote! {
            ::core::option::Option::Some(#exec::Fill::fill(&self.#one).into_wire())
        },
        _ => quote! {
            ::core::option::Option::Some(#wire::Value::Map(::std::vec![
                #((
                    ::std::string::String::from(#key_names),
                    #exec::Fill::fill(&self.#key_idents).into_wire(),
                )),*
            ]))
        },
    };
    let bad = quote!(#exec::Error::new(#exec::ErrorCode::Internal, "parent key"));
    let key = match key_types.as_slice() {
        [] => quote!(::core::result::Result::Ok(())),
        [one] => quote! {
            let ::core::option::Option::Some(key) = call.ctx().parent_key() else {
                return ::core::result::Result::Err(#bad);
            };
            ::core::result::Result::Ok((
                <#one as #exec::FromWire>::from_wire(key).map_err(|_| #bad)?,
            ))
        },
        _ => quote! {
            let ::core::option::Option::Some(#wire::Value::Map(entries)) = call.ctx().parent_key() else {
                return ::core::result::Result::Err(#bad);
            };
            ::core::result::Result::Ok((
                #(#exec::macros::wire_member::<#key_types>(entries, #key_names).map_err(|_| #bad)?,)*
            ))
        },
    };
    let register = registration(
        name,
        object_kind(if keys.is_empty() { "Keyless" } else { "Keyed" }),
    );
    Ok(quote! {
        impl #exec::Fill for #name {
            fn fill(&self) -> #exec::Output {
                #exec::Output::Object {
                    key: #key_value,
                    filled: ::std::vec![
                        #((::std::string::String::from(#names), #exec::Fill::fill(&self.#idents))),*
                    ],
                }
            }
        }

        #decode_wire

        impl #exec::FromOutput for #name {
            #[allow(unused_variables)]
            fn from_output(output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                match output {
                    #exec::Output::Object { filled, .. } => {
                        ::core::result::Result::Ok(Self { #(#from_output),* })
                    }
                    _ => ::core::result::Result::Err(#exec::Mismatch),
                }
            }
        }

        impl #exec::macros::Receiver for #name {
            type Key = (#(#key_types,)*);

            fn receiver(
                call: &#exec::FieldCall,
            ) -> ::core::result::Result<::core::option::Option<Self>, #exec::Error> {
                ::core::result::Result::Ok(call.record().and_then(|record| {
                    <Self as #exec::FromOutput>::from_output(record).ok()
                }))
            }

            #[allow(unused_variables)]
            fn key(call: &#exec::FieldCall) -> ::core::result::Result<Self::Key, #exec::Error> {
                #key
            }
        }

        fn schema() -> ::std::string::String {
            let mut out = ::std::string::String::new();
            #(#lines)*
            out
        }

        #register
    })
}

fn scalar(name: &Ident, schema: &str, inner: &Type) -> TokenStream {
    let exec = runtime::exec();
    let wire = runtime::wire();
    let head = format!("scalar {schema} = ");
    let register = registration(name, quote!(Scalar));
    quote! {
        impl #exec::ToWire for #name {
            fn to_wire(&self) -> #wire::Value {
                #exec::ToWire::to_wire(&self.0)
            }
        }

        impl #exec::Fill for #name {
            fn fill(&self) -> #exec::Output {
                #exec::Output::Scalar(#exec::ToWire::to_wire(&self.0))
            }
        }

        impl #exec::FromWire for #name {
            fn from_wire(value: &#wire::Value) -> ::core::result::Result<Self, #exec::Mismatch> {
                <#inner as #exec::FromWire>::from_wire(value).map(Self)
            }
        }

        impl #exec::FromOutput for #name {
            fn from_output(output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                match output {
                    #exec::Output::Scalar(value) => <Self as #exec::FromWire>::from_wire(value),
                    _ => ::core::result::Result::Err(#exec::Mismatch),
                }
            }
        }

        fn schema() -> ::std::string::String {
            let mut out = ::std::string::String::from(#head);
            out.push_str(&<#inner as #exec::SchemaType>::schema_type());
            out.push('\n');
            out
        }

        #register
    }
}

fn enumeration(name: &Ident, schema: &str, data: &DataEnum) -> syn::Result<TokenStream> {
    let exec = runtime::exec();
    let wire = runtime::wire();
    struct Case {
        ident: Ident,
        tag: String,
        members: Option<Vec<Member>>,
    }
    let mut cases = Vec::new();
    for variant in &data.variants {
        let variant_meta = meta(&variant.attrs, Place::Variant)?;
        let members = match &variant.fields {
            Fields::Unit => None,
            Fields::Named(fields) => Some(members(fields)?),
            Fields::Unnamed(fields) => {
                return Err(syn::Error::new_spanned(
                    fields,
                    "an enum variant has named fields or none",
                ));
            }
        };
        if let Some(member) = members.iter().flatten().find(|member| member.key) {
            return Err(syn::Error::new_spanned(
                &member.ident,
                "#[growl(key)] is for the fields of an object",
            ));
        }
        cases.push(Case {
            tag: variant_meta
                .name
                .clone()
                .unwrap_or_else(|| variant.ident.to_string()),
            ident: variant.ident.clone(),
            members,
        });
    }
    if cases.is_empty() {
        return Err(syn::Error::new_spanned(name, "an enum needs a variant"));
    }
    let register = registration(name, quote!(Enum));
    let idents = cases.iter().map(|case| &case.ident).collect::<Vec<_>>();
    let tags = cases.iter().map(|case| &case.tag).collect::<Vec<_>>();
    if cases.iter().all(|case| case.members.is_none()) {
        let mut text = format!("enum {schema} {{\n");
        for case in &cases {
            text.push_str(&format!("  {}\n", case.tag));
        }
        text.push_str("}\n");
        return Ok(quote! {
            impl #exec::ToWire for #name {
                fn to_wire(&self) -> #wire::Value {
                    #wire::Value::Text(::std::string::String::from(match self {
                        #(Self::#idents => #tags,)*
                    }))
                }
            }

            impl #exec::Fill for #name {
                fn fill(&self) -> #exec::Output {
                    #exec::Output::Scalar(#exec::ToWire::to_wire(self))
                }
            }

            impl #exec::FromWire for #name {
                fn from_wire(value: &#wire::Value) -> ::core::result::Result<Self, #exec::Mismatch> {
                    match value {
                        #wire::Value::Text(tag) => match tag.as_str() {
                            #(#tags => ::core::result::Result::Ok(Self::#idents),)*
                            _ => ::core::result::Result::Err(#exec::Mismatch),
                        },
                        _ => ::core::result::Result::Err(#exec::Mismatch),
                    }
                }
            }

            impl #exec::FromOutput for #name {
                fn from_output(output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                    match output {
                        #exec::Output::Scalar(value) => <Self as #exec::FromWire>::from_wire(value),
                        _ => ::core::result::Result::Err(#exec::Mismatch),
                    }
                }
            }

            fn schema() -> ::std::string::String {
                ::std::string::String::from(#text)
            }

            #register
        });
    }
    let mut fill = Vec::new();
    let mut from_wire = Vec::new();
    let mut from_output = Vec::new();
    let mut lines = Vec::new();
    for case in &cases {
        let ident = &case.ident;
        let tag = &case.tag;
        let Some(members) = &case.members else {
            let line = format!("  {tag}\n");
            lines.push(quote!(out.push_str(#line);));
            fill.push(quote! {
                Self::#ident => #exec::Output::Enum {
                    tag: ::std::string::String::from(#tag),
                    body: ::std::vec::Vec::new(),
                }
            });
            from_wire.push(quote! {
                (#tag, #wire::Value::Null) => ::core::result::Result::Ok(Self::#ident)
            });
            from_output.push(quote!(#tag => ::core::result::Result::Ok(Self::#ident)));
            continue;
        };
        let shown = members
            .iter()
            .filter(|member| !member.skip)
            .collect::<Vec<_>>();
        let names = shown
            .iter()
            .map(|member| &member.schema)
            .collect::<Vec<_>>();
        let binds = shown.iter().map(|member| &member.ident).collect::<Vec<_>>();
        fill.push(quote! {
            Self::#ident { #(#binds,)* .. } => #exec::Output::Enum {
                tag: ::std::string::String::from(#tag),
                body: ::std::vec![
                    #((::std::string::String::from(#names), #exec::Fill::fill(#binds))),*
                ],
            }
        });
        let wire_inits = inits(
            members,
            &quote!(#exec::macros::wire_member),
            &quote!(entries),
        );
        from_wire.push(quote! {
            (#tag, #wire::Value::Map(entries)) => {
                ::core::result::Result::Ok(Self::#ident { #(#wire_inits),* })
            }
        });
        let output_inits = inits(
            members,
            &quote!(#exec::macros::output_member),
            &quote!(body),
        );
        from_output.push(quote! {
            #tag => ::core::result::Result::Ok(Self::#ident { #(#output_inits),* })
        });
        let open = format!("  {tag} {{ ");
        lines.push(quote!(out.push_str(#open);));
        for (index, member) in shown.iter().enumerate() {
            let ty = &member.ty;
            let head = format!("{}{}: ", if index > 0 { ", " } else { "" }, member.schema);
            let tail = &member.annotations;
            lines.push(quote! {
                out.push_str(#head);
                out.push_str(&<#ty as #exec::SchemaType>::schema_type());
                out.push_str(#tail);
            });
        }
        lines.push(quote!(out.push_str(" }\n");));
    }
    let head = format!("enum {schema} {{\n");
    Ok(quote! {
        impl #exec::Fill for #name {
            fn fill(&self) -> #exec::Output {
                match self {
                    #(#fill,)*
                }
            }
        }

        impl #exec::FromWire for #name {
            #[allow(unused_variables)]
            fn from_wire(value: &#wire::Value) -> ::core::result::Result<Self, #exec::Mismatch> {
                let #wire::Value::Map(outer) = value else {
                    return ::core::result::Result::Err(#exec::Mismatch);
                };
                let [(tag, body)] = outer.as_slice() else {
                    return ::core::result::Result::Err(#exec::Mismatch);
                };
                match (tag.as_str(), body) {
                    #(#from_wire,)*
                    _ => ::core::result::Result::Err(#exec::Mismatch),
                }
            }
        }

        impl #exec::FromOutput for #name {
            #[allow(unused_variables)]
            fn from_output(output: &#exec::Output) -> ::core::result::Result<Self, #exec::Mismatch> {
                match output {
                    #exec::Output::Enum { tag, body } => match tag.as_str() {
                        #(#from_output,)*
                        _ => ::core::result::Result::Err(#exec::Mismatch),
                    },
                    #exec::Output::Scalar(value) => <Self as #exec::FromWire>::from_wire(value),
                    _ => ::core::result::Result::Err(#exec::Mismatch),
                }
            }
        }

        fn schema() -> ::std::string::String {
            let mut out = ::std::string::String::from(#head);
            #(#lines)*
            out.push_str("}\n");
            out
        }

        #register
    })
}
