use crate::schema::{
    checked::Schema,
    model::{Bound, Literal, ResolvedType, TypeDef, TypeId},
    Field,
};

impl Schema {
    /// Canonical runtime metadata for introspection. Parsing it produces the same schema.
    pub fn print(&self) -> String {
        let mut out = String::new();
        for ty in self.types() {
            if matches!(ty, TypeDef::Scalar { .. }) {
                out.push_str(&print_scalar(ty));
            }
        }
        if !out.is_empty() {
            out.push('\n');
        }
        for ty in self.types() {
            if matches!(ty, TypeDef::Enum { .. }) {
                out.push_str(&print_enum(self, ty));
            }
        }
        for ty in self.types() {
            if matches!(ty, TypeDef::Struct { .. }) {
                out.push_str(&print_record(self, ty, "struct"));
            }
        }
        for ty in self.types() {
            if matches!(ty, TypeDef::Object { .. }) {
                out.push_str(&print_record(self, ty, "object"));
            }
        }
        if !self.root_methods().is_empty() {
            out.push_str("$root {\n");
            for method in self.root_methods() {
                out.push_str(&print_member(self, method));
            }
            out.push_str("}\n");
        }
        out
    }
}

fn print_scalar(ty: &TypeDef) -> String {
    let TypeDef::Scalar { name, builtin } = ty else {
        return String::new();
    };
    format!("scalar {name} = {}\n", builtin.name())
}

fn print_enum(schema: &Schema, ty: &TypeDef) -> String {
    let TypeDef::Enum { name, variants, .. } = ty else {
        return String::new();
    };
    let mut out = format!("enum {name} {{\n");
    for variant in variants {
        if variant.fields().is_empty() {
            out.push_str(&format!("  {}\n", variant.name()));
            continue;
        }
        out.push_str(&format!("  {} {{ ", variant.name()));
        for (index, field) in variant.fields().iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!(
                "{}: {}{}",
                field.name(),
                ty_text(schema, field.ty()),
                annotations(field)
            ));
        }
        out.push_str(" }\n");
    }
    out.push_str("}\n\n");
    out
}

fn print_record(schema: &Schema, ty: &TypeDef, kind: &str) -> String {
    let mut out = format!("{kind} {} {{\n", ty.name());
    for field in ty.fields() {
        out.push_str(&print_member(schema, field));
    }
    out.push_str("}\n\n");
    out
}

fn print_member(schema: &Schema, field: &Field) -> String {
    let ann = annotations(field);
    if field.is_method() {
        let mut args = String::new();
        for (index, arg) in field.args().iter().enumerate() {
            if index > 0 {
                args.push_str(", ");
            }
            args.push_str(&format!("{}: {}", arg.name(), ty_text(schema, arg.ty())));
            if let Some(default) = arg.default() {
                args.push_str(" = ");
                args.push_str(&print_literal(default));
            }
        }
        return format!(
            "  {}({args}) -> {}{ann}\n",
            field.name(),
            ty_text(schema, field.ty())
        );
    }
    format!("  {}: {}{ann}\n", field.name(), ty_text(schema, field.ty()))
}

fn annotations(field: &Field) -> String {
    let mut out = String::new();
    if let Some(Bound::AtMost(bound)) = field.ty().list_bound() {
        out.push_str(&format!(" @bounded({bound})"));
    }
    if field.is_key() {
        out.push_str(" @key");
    }
    if field.is_mutate() {
        out.push_str(" @mutate");
    }
    if field.is_batch() {
        out.push_str(" @batch");
    }
    out
}

fn ty_text(schema: &Schema, ty: &ResolvedType) -> String {
    let name = match ty.id() {
        TypeId::Builtin(builtin) => builtin.name(),
        // A type of a schema names only types of that schema.
        id @ TypeId::Defined(_) => schema.get(id).map_or("", |def| def.name().as_str()),
    };
    let mut out = if ty.is_list() {
        format!("list<{name}>")
    } else {
        name.to_owned()
    };
    if ty.is_optional() {
        out.push('?');
    }
    out
}

fn print_literal(literal: &Literal) -> String {
    match literal {
        Literal::Bool(value) => value.to_string(),
        Literal::Int(value) => value.to_string(),
        Literal::Float(value) => {
            let text = value.to_string();
            if text.contains('.') {
                text
            } else {
                format!("{text}.0")
            }
        }
        Literal::Text(value) => {
            let mut out = String::with_capacity(value.len() + 2);
            out.push('"');
            for ch in value.chars() {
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
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::schema::{Limits, Schema};

    #[test]
    fn library_print_round_trips() {
        let source = r#"
            scalar Id = bytes
            enum State { ready checkedOut { due: timestamp } }
            object Book { id: Id @key title: string state: State }
            $root { book(id: Id) -> Book }
        "#;
        let schema = Schema::parse(source, &Limits::new()).unwrap();
        let printed = schema.print();
        let again = Schema::parse(&printed, &Limits::new()).unwrap().print();
        assert_eq!(printed, again);
    }

    #[test]
    fn enum_member_annotations_round_trip() {
        let source = "enum Names { ready, listed { names: list<string> @bounded(2) } }\n$root { ping() -> bool }\n";
        let schema = Schema::parse(source, &Limits::new()).unwrap();
        let printed = schema.print();
        assert!(printed.contains("@bounded(2)"), "{printed}");
        let again = Schema::parse(&printed, &Limits::new()).unwrap().print();
        assert_eq!(printed, again);
    }
}
