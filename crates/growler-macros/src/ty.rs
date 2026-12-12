use syn::{Attribute, Expr, ExprLit, ExprUnary, Lit, LitInt, LitStr, Type, UnOp};

#[derive(Default)]
pub struct Meta {
    pub object: bool,
    pub scalar: bool,
    pub name: Option<String>,
    pub bounded: Option<u32>,
    pub mutate: bool,
    pub batch: bool,
    pub skip: bool,
    pub field: bool,
    pub key: bool,
    pub default: Option<Expr>,
}

/// Where a `#[growl(...)]` attribute stands. Each place takes its own keys:
/// a key that means nothing there is an error, not a key that is ignored.
#[derive(Clone, Copy)]
pub enum Place {
    Type,
    Field,
    Variant,
    Method,
    Argument,
}

impl Place {
    fn takes(self) -> &'static [&'static str] {
        match self {
            Self::Type => &["name", "object", "scalar"],
            Self::Field => &["name", "key", "bounded", "skip"],
            Self::Variant => &["name"],
            Self::Method => &["name", "mutate", "batch", "bounded", "field", "skip"],
            Self::Argument => &["name", "default"],
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Type => "a type",
            Self::Field => "a field",
            Self::Variant => "a variant",
            Self::Method => "a method",
            Self::Argument => "an argument",
        }
    }
}

const KEYS: &[&str] = &[
    "object", "scalar", "name", "bounded", "mutate", "batch", "skip", "field", "key", "default",
];

pub fn meta(attrs: &[Attribute], place: Place) -> syn::Result<Meta> {
    let mut out = Meta::default();
    let mut seen = Vec::new();
    let mut last = None;
    for attr in attrs {
        if !attr.path().is_ident("growl") {
            continue;
        }
        last = Some(attr);
        attr.parse_nested_meta(|nested| {
            let key = nested
                .path
                .get_ident()
                .map(ToString::to_string)
                .filter(|key| KEYS.contains(&key.as_str()))
                .ok_or_else(|| nested.error("unknown growl attribute"))?;
            if !place.takes().contains(&key.as_str()) {
                return Err(nested.error(format!(
                    "`{key}` does not go on {}, which takes: {}",
                    place.noun(),
                    place.takes().join(", ")
                )));
            }
            if seen.contains(&key) {
                return Err(nested.error(format!("`{key}` is given twice")));
            }
            match key.as_str() {
                "object" => out.object = true,
                "scalar" => out.scalar = true,
                "mutate" => out.mutate = true,
                "batch" => out.batch = true,
                "skip" => out.skip = true,
                "field" => out.field = true,
                "key" => out.key = true,
                "name" => out.name = Some(nested.value()?.parse::<LitStr>()?.value()),
                "bounded" => {
                    out.bounded = Some(nested.value()?.parse::<LitInt>()?.base10_parse()?);
                }
                _ => out.default = Some(nested.value()?.parse()?),
            }
            seen.push(key);
            Ok(())
        })?;
    }
    let contradiction = if out.skip && seen.len() > 1 {
        Some("`skip` keeps it out of the API, so it takes no other key")
    } else if out.object && out.scalar {
        Some("a scalar is a value, not an object: `object` and `scalar` do not go together")
    } else if out.field && out.mutate {
        Some("a write is a method: `field` and `mutate` do not go together")
    } else {
        None
    };
    match (contradiction, last) {
        (Some(message), Some(attr)) => Err(syn::Error::new_spanned(attr, message)),
        _ => Ok(out),
    }
}

pub fn drop_growl(attrs: &mut Vec<Attribute>) {
    attrs.retain(|attr| !attr.path().is_ident("growl"));
}

/// `flight_id` is `flightId` in the schema.
pub fn camel(name: &str) -> String {
    let name = name.strip_prefix("r#").unwrap_or(name);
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

/// The schema text of an argument default. Only literals have one.
pub fn default_literal(expr: &Expr) -> syn::Result<String> {
    let unsupported = || {
        syn::Error::new_spanned(
            expr,
            "a default must be a literal: an integer, a float, a bool, or a string",
        )
    };
    match expr {
        Expr::Lit(ExprLit { lit, .. }) => literal(lit).ok_or_else(unsupported),
        Expr::Unary(ExprUnary {
            op: UnOp::Neg(_),
            expr: inner,
            ..
        }) => match inner.as_ref() {
            Expr::Lit(ExprLit {
                lit: lit @ (Lit::Int(_) | Lit::Float(_)),
                ..
            }) => literal(lit)
                .map(|text| format!("-{text}"))
                .ok_or_else(unsupported),
            _ => Err(unsupported()),
        },
        _ => Err(unsupported()),
    }
}

fn literal(lit: &Lit) -> Option<String> {
    match lit {
        Lit::Int(value) => Some(value.base10_digits().to_owned()),
        Lit::Float(value) => {
            // The schema text has no exponent form.
            let number = value.base10_parse::<f64>().ok().filter(|n| n.is_finite())?;
            let text = number.to_string();
            Some(if text.contains('.') {
                text
            } else {
                format!("{text}.0")
            })
        }
        Lit::Bool(value) => Some(value.value.to_string()),
        Lit::Str(value) => {
            let mut out = String::from("\"");
            for ch in value.value().chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    other => out.push(other),
                }
            }
            out.push('"');
            Some(out)
        }
        _ => None,
    }
}
