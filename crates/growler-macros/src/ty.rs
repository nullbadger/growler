use quote::quote;
use syn::{Attribute, Expr, ExprLit, GenericArgument, Lit, LitInt, LitStr, PathArguments, Type};

#[derive(Default)]
pub struct Meta {
    pub object: bool,
    pub root: bool,
    pub name: Option<String>,
    pub bounded: Option<u32>,
    pub mutate: bool,
    pub batch: bool,
    pub wire: bool,
    pub field: bool,
    pub key: bool,
    pub default: Option<Expr>,
}

pub fn must_meta(attrs: &[Attribute]) -> Meta {
    meta(attrs).unwrap_or_else(|error| panic!("invalid #[growl] attribute: {error}"))
}

pub fn meta(attrs: &[Attribute]) -> syn::Result<Meta> {
    let mut out = Meta::default();
    for attr in attrs {
        if !attr.path().is_ident("growl") {
            continue;
        }
        attr.parse_nested_meta(|nested| {
            if nested.path.is_ident("object") {
                out.object = true;
                return Ok(());
            }
            if nested.path.is_ident("root") {
                out.root = true;
                return Ok(());
            }
            if nested.path.is_ident("mutate") {
                out.mutate = true;
                return Ok(());
            }
            if nested.path.is_ident("batch") {
                out.batch = true;
                return Ok(());
            }
            if nested.path.is_ident("wire") {
                out.wire = true;
                return Ok(());
            }
            if nested.path.is_ident("field") {
                out.field = true;
                return Ok(());
            }
            if nested.path.is_ident("key") {
                out.key = true;
                return Ok(());
            }
            if nested.path.is_ident("name") {
                let value = nested.value()?;
                let lit: LitStr = value.parse()?;
                out.name = Some(lit.value());
                return Ok(());
            }
            if nested.path.is_ident("bounded") {
                let value = nested.value()?;
                let lit: LitInt = value.parse()?;
                out.bounded = Some(lit.base10_parse()?);
                return Ok(());
            }
            if nested.path.is_ident("default") {
                let value = nested.value()?;
                let expr: Expr = value.parse()?;
                out.default = Some(expr);
                return Ok(());
            }
            Err(nested.error("unknown growl attribute"))
        })?;
    }
    Ok(out)
}

pub fn growl_literal(expr: &Expr) -> String {
    let Expr::Lit(ExprLit { lit, .. }) = expr else {
        return quote!(#expr).to_string();
    };
    match lit {
        Lit::Int(value) => value.base10_digits().to_owned(),
        Lit::Float(value) => value.base10_digits().to_owned(),
        Lit::Bool(value) => value.value.to_string(),
        Lit::Str(value) => format!("\"{}\"", value.value()),
        _ => quote!(#expr).to_string(),
    }
}

pub fn pascal(name: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for ch in name.chars() {
        if ch == '_' || (ch.is_ascii_uppercase() && !out.is_empty()) {
            upper = true;
            if ch == '_' {
                continue;
            }
        }
        if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn camel(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for ch in name.chars() {
        if ch == '_' {
            upper = true;
            continue;
        }
        if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn schema_name(ident: &str, meta: &Meta) -> String {
    meta.name.clone().unwrap_or_else(|| camel(ident))
}

pub fn last_ident(ty: &Type) -> String {
    match ty {
        Type::Reference(inner) => last_ident(&inner.elem),
        Type::Path(path) => path
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

pub fn angle_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

pub fn strip_result(ty: &Type) -> &Type {
    if last_ident(ty) == "Result" {
        angle_inner(ty).map(strip_result).unwrap_or(ty)
    } else {
        ty
    }
}

pub fn is_stringish(ty: &Type) -> bool {
    matches!(
        last_ident(ty).as_str(),
        "String" | "str" | "Id" | "DateTime" | "Json"
    )
}

pub fn is_scalar(ty: &Type) -> bool {
    is_stringish(ty)
        || matches!(
            last_ident(ty).as_str(),
            "bool" | "i64" | "i32" | "u32" | "u64" | "f64" | "f32"
        )
        || (last_ident(ty) == "Vec"
            && angle_inner(ty).is_some_and(|inner| last_ident(inner) == "u8"))
}

pub fn schema_ty(ty: &Type) -> String {
    let ty = if let Type::Reference(inner) = ty {
        inner.elem.as_ref()
    } else {
        ty
    };
    let ident = last_ident(ty);
    if ident == "Option" {
        let inner = angle_inner(ty).expect("Option type");
        return format!("{}?", schema_ty(inner));
    }
    if ident == "Vec" {
        let inner = angle_inner(ty).expect("Vec type");
        if last_ident(inner) == "u8" {
            return "bytes".into();
        }
        return format!("list<{}>", schema_ty(inner));
    }
    if ident == "Result" {
        return schema_ty(strip_result(ty));
    }
    match ident.as_str() {
        "String" | "str" => "string".into(),
        "i64" | "i32" | "u32" | "u64" => "int".into(),
        "f64" | "f32" => "float".into(),
        "bool" => "bool".into(),
        other => other.to_owned(),
    }
}

pub fn drop_growl(attrs: &mut Vec<Attribute>) {
    attrs.retain(|attr| !attr.path().is_ident("growl"));
}
