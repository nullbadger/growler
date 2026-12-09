use crate::schema::{
    checked::Schema,
    model::{Literal, ResolvedType, TypeDef},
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

    /// Join code-first fragments. Two `object Name` blocks become one object.
    pub fn document(parts: &[&str]) -> String {
        let mut items = Vec::new();
        for part in parts {
            split_items(part, &mut items);
        }
        let mut objects: Vec<(String, String)> = Vec::new();
        let mut roots = String::new();
        let mut rest = String::new();
        for item in items {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(name) = object_name(trimmed) {
                if let Some((_, body)) = objects.iter_mut().find(|(existing, _)| existing == &name)
                {
                    body.push_str(&object_members(trimmed));
                } else {
                    objects.push((name, object_members(trimmed)));
                }
                continue;
            }
            if trimmed.starts_with("$root") {
                roots.push_str(&object_members(trimmed));
                continue;
            }
            rest.push_str(trimmed);
            if !trimmed.ends_with('\n') {
                rest.push('\n');
            }
            rest.push('\n');
        }
        let mut out = rest;
        if !roots.is_empty() {
            out.push_str("$root {\n");
            out.push_str(&roots);
            out.push_str("}\n\n");
        }
        for (name, members) in objects {
            out.push_str(&format!("object {name} {{\n{members}}}\n\n"));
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
    if let Some(Some(bound)) = field.ty().list_bound() {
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
    let name = schema.type_name(ty.id());
    let mut out = if ty.is_list() {
        format!("list<{name}>")
    } else {
        name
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
        Literal::Text(value) => format!("\"{value}\""),
    }
}

fn split_items(source: &str, out: &mut Vec<String>) {
    let mut current = String::new();
    let mut depth = 0i32;
    for line in source.lines() {
        let trimmed = line.trim();
        if depth == 0 && !current.trim().is_empty() && starts_item(trimmed) {
            out.push(std::mem::take(&mut current));
        }
        if !current.is_empty() || !trimmed.is_empty() {
            current.push_str(line);
            current.push('\n');
        }
        depth += brace_delta(line);
        if depth == 0
            && !current.trim().is_empty()
            && !trimmed.ends_with('{')
            && starts_item(trimmed)
        {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        out.push(current);
    }
}

fn starts_item(line: &str) -> bool {
    line.starts_with("scalar ")
        || line.starts_with("enum ")
        || line.starts_with("struct ")
        || line.starts_with("object ")
        || line.starts_with("$root")
}

fn brace_delta(line: &str) -> i32 {
    line.chars().filter(|ch| *ch == '{').count() as i32
        - line.chars().filter(|ch| *ch == '}').count() as i32
}

fn object_name(item: &str) -> Option<String> {
    let rest = item.trim().strip_prefix("object ")?;
    let name = rest.split_whitespace().next()?.trim_end_matches('{');
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

fn object_members(item: &str) -> String {
    let mut depth = 0i32;
    let mut members = String::new();
    let mut started = false;
    for line in item.lines() {
        if !started {
            if line.contains('{') {
                started = true;
                depth += brace_delta(line);
            }
            continue;
        }
        depth += brace_delta(line);
        if depth <= 0 && line.trim() == "}" {
            break;
        }
        members.push_str(line);
        members.push('\n');
    }
    members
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

    #[test]
    fn document_merges_object_parts() {
        let text = Schema::document(&[
            "scalar Id = string\n",
            "object Person {\n  id: Id\n}\n",
            "object Person {\n  name() -> string\n}\n",
            "$root {\n  ping() -> bool\n}\n",
        ]);
        let schema = Schema::parse(&text, &Limits::new()).unwrap();
        assert_eq!(schema.types().len(), 2);
        assert_eq!(schema.root_methods().len(), 1);
        let person = schema
            .types()
            .iter()
            .find(|ty| ty.name().as_str() == "Person")
            .unwrap();
        assert_eq!(person.fields().len(), 2);
    }
}
