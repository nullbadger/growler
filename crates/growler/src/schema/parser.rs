use crate::schema::{
    error::{Error, Location},
    model::Literal,
    name::Name,
};

#[derive(Clone, Debug)]
pub(crate) struct RawSchema {
    pub items: Vec<RawItem>,
}

#[derive(Clone, Debug)]
pub(crate) enum RawItem {
    /// A declared type.
    Type(RawType),
    /// `$root { ... }`. It has no name and is not a type.
    Root { methods: Vec<RawMember> },
}

#[derive(Clone, Debug)]
pub(crate) enum RawType {
    Scalar {
        name: Name,
        builtin: crate::schema::Builtin,
    },
    Enum {
        name: Name,
        variants: Vec<RawVariant>,
    },
    Struct {
        name: Name,
        fields: Vec<RawMember>,
    },
    Object {
        name: Name,
        fields: Vec<RawMember>,
    },
}

impl RawType {
    pub fn name(&self) -> &Name {
        match self {
            Self::Scalar { name, .. }
            | Self::Enum { name, .. }
            | Self::Struct { name, .. }
            | Self::Object { name, .. } => name,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RawVariant {
    pub name: Name,
    pub fields: Vec<RawMember>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawMember {
    pub name: Name,
    /// The argument list of a method. `None` for a field.
    pub args: Option<Vec<RawArg>>,
    pub ty: TypeExpr,
    pub batch: bool,
    pub mutate: bool,
    pub key: bool,
    pub bounded: Option<u32>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawArg {
    pub name: Name,
    pub ty: TypeExpr,
    pub default: Option<Literal>,
}

#[derive(Clone, Debug)]
pub(crate) enum TypeExpr {
    Named {
        name: Name,
        optional: bool,
    },
    List {
        inner: Box<TypeExpr>,
        optional: bool,
    },
}

pub(crate) struct Parser<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    column: u32,
}

impl<'a> Parser<'a> {
    pub(crate) fn parse(src: &'a str) -> Result<RawSchema, Error> {
        let mut parser = Self {
            src,
            pos: 0,
            line: 1,
            column: 1,
        };
        parser.parse_schema()
    }

    fn parse_schema(&mut self) -> Result<RawSchema, Error> {
        let mut items = Vec::new();
        self.skip();
        while !self.eof() {
            items.push(self.parse_item()?);
            self.skip();
        }
        if items.is_empty() {
            return Err(self.err("schema is empty"));
        }
        Ok(RawSchema { items })
    }

    fn parse_item(&mut self) -> Result<RawItem, Error> {
        self.skip();
        if self.consume('$') {
            return self.parse_root();
        }
        let keyword = self.ident()?;
        let ty = match keyword.as_str() {
            "scalar" => self.parse_scalar()?,
            "enum" => self.parse_enum()?,
            "struct" => self.parse_aggregate(AggregateKind::Struct)?,
            "object" => self.parse_aggregate(AggregateKind::Object)?,
            "service" => {
                return Err(self.err("there is no service kind; put entry functions on $root"));
            }
            other => {
                return Err(self.err(format!("expected type declaration, found `{other}`")));
            }
        };
        Ok(RawItem::Type(ty))
    }

    fn parse_root(&mut self) -> Result<RawItem, Error> {
        let name = self.ident()?;
        if name.as_str() != "root" {
            return Err(self.err("expected $root"));
        }
        self.skip();
        self.expect('{')?;
        Ok(RawItem::Root {
            methods: self.parse_members(false)?,
        })
    }

    fn parse_scalar(&mut self) -> Result<RawType, Error> {
        self.skip();
        let name = self.ident()?;
        self.skip();
        self.expect('=')?;
        self.skip();
        let builtin_name = self.ident()?;
        let builtin = crate::schema::Builtin::parse(builtin_name.as_str()).ok_or_else(|| {
            self.err(format!(
                "`{}` is not a builtin scalar",
                builtin_name.as_str()
            ))
        })?;
        Ok(RawType::Scalar { name, builtin })
    }

    fn parse_enum(&mut self) -> Result<RawType, Error> {
        self.skip();
        let name = self.ident()?;
        self.skip();
        self.expect('{')?;
        let mut variants = Vec::new();
        let mut seen = std::collections::HashSet::new();
        loop {
            self.skip();
            if self.consume('}') {
                break;
            }
            self.consume(',');
            self.skip();
            if self.consume('}') {
                break;
            }
            let variant_name = self.ident()?;
            if !seen.insert(variant_name.clone()) {
                return Err(self.err(format!("enum `{name}` declares `{variant_name}` twice")));
            }
            self.skip();
            let fields = if self.consume('{') {
                self.parse_members(true)?
            } else {
                Vec::new()
            };
            variants.push(RawVariant {
                name: variant_name,
                fields,
            });
        }
        if variants.is_empty() {
            return Err(self.err(format!("enum `{name}` has no variants")));
        }
        Ok(RawType::Enum { name, variants })
    }

    fn parse_aggregate(&mut self, kind: AggregateKind) -> Result<RawType, Error> {
        self.skip();
        let name = self.ident()?;
        self.skip();
        self.expect('{')?;
        let fields = self.parse_members(false)?;
        Ok(match kind {
            AggregateKind::Struct => RawType::Struct { name, fields },
            AggregateKind::Object => RawType::Object { name, fields },
        })
    }

    fn parse_members(&mut self, variant: bool) -> Result<Vec<RawMember>, Error> {
        let mut members = Vec::new();
        loop {
            self.skip();
            if self.consume('}') {
                break;
            }
            self.consume(',');
            self.skip();
            if self.consume('}') {
                break;
            }
            members.push(self.parse_member(variant)?);
        }
        Ok(members)
    }

    fn parse_member(&mut self, variant: bool) -> Result<RawMember, Error> {
        let name = self.ident()?;
        self.skip();
        let args = if self.consume('(') {
            if variant {
                return Err(self.err("variant fields cannot be methods"));
            }
            Some(self.parse_args()?)
        } else {
            None
        };
        self.skip();
        if self.consume_str("->") {
            if args.is_none() {
                return Err(self.err(format!("method `{name}` must declare arguments with `()`")));
            }
        } else if self.consume(':') {
            if args.is_some() {
                return Err(self.err("methods use `->`, not `:`"));
            }
        } else {
            return Err(self.err("expected `:` or `->`"));
        }
        self.skip();
        let ty = self.parse_type()?;
        self.skip();
        let ann = self.parse_annotations()?;
        Ok(RawMember {
            name,
            args,
            ty,
            batch: ann.batch,
            mutate: ann.mutate,
            key: ann.key,
            bounded: ann.bounded,
        })
    }

    fn parse_args(&mut self) -> Result<Vec<RawArg>, Error> {
        let mut args = Vec::new();
        loop {
            self.skip();
            if self.consume(')') {
                break;
            }
            self.consume(',');
            self.skip();
            if self.consume(')') {
                break;
            }
            let name = self.ident()?;
            self.skip();
            self.expect(':')?;
            self.skip();
            let ty = self.parse_type()?;
            self.skip();
            let default = if self.consume('=') {
                self.skip();
                Some(self.parse_literal()?)
            } else {
                None
            };
            args.push(RawArg { name, ty, default });
        }
        Ok(args)
    }

    fn parse_type(&mut self) -> Result<TypeExpr, Error> {
        self.parse_type_at(0)
    }

    fn parse_type_at(&mut self, depth: u32) -> Result<TypeExpr, Error> {
        // The checker allows one list layer. This only keeps a hostile text off the stack.
        if depth > 4 {
            return Err(self.err("type nests too deep"));
        }
        let name = self.ident()?;
        let mut expr = if name.as_str() == "list" {
            self.skip();
            self.expect('<')?;
            self.skip();
            let inner = self.parse_type_at(depth + 1)?;
            self.skip();
            self.expect('>')?;
            TypeExpr::List {
                inner: Box::new(inner),
                optional: false,
            }
        } else {
            TypeExpr::Named {
                name,
                optional: false,
            }
        };
        self.skip();
        if self.consume('?') {
            match &mut expr {
                TypeExpr::Named { optional, .. } | TypeExpr::List { optional, .. } => {
                    *optional = true;
                }
            }
        }
        Ok(expr)
    }

    fn parse_annotations(&mut self) -> Result<Annotations, Error> {
        let mut ann = Annotations::default();
        loop {
            self.skip();
            if !self.consume('@') {
                break;
            }
            let name = self.ident()?;
            self.skip();
            let has_args = self.consume('(');
            match name.as_str() {
                "batch" => {
                    self.reject_args(has_args, "batch")?;
                    ann.batch = true;
                }
                "live" => {
                    return Err(self.err("live is a request flag, not a field annotation"));
                }
                "mutate" => {
                    self.reject_args(has_args, "mutate")?;
                    ann.mutate = true;
                }
                "key" => {
                    self.reject_args(has_args, "key")?;
                    ann.key = true;
                }
                "bounded" => {
                    if !has_args {
                        return Err(self.err("@bounded requires an integer"));
                    }
                    self.skip();
                    let bound = self.parse_int()?;
                    if bound < 0 {
                        return Err(self.err("@bounded must be >= 0"));
                    }
                    self.skip();
                    self.expect(')')?;
                    ann.bounded = Some(u32::try_from(bound).unwrap_or(u32::MAX));
                }
                other => return Err(self.err(format!("unknown annotation `@{other}`"))),
            }
        }
        Ok(ann)
    }

    fn reject_args(&mut self, has_args: bool, name: &str) -> Result<(), Error> {
        if has_args {
            Err(self.err(format!("@{name} takes no arguments")))
        } else {
            Ok(())
        }
    }

    fn parse_literal(&mut self) -> Result<Literal, Error> {
        if self.consume('"') {
            let mut text = String::new();
            loop {
                let Some(ch) = self.bump() else {
                    return Err(self.err("unterminated string"));
                };
                match ch {
                    '"' => break,
                    '\\' => {
                        let Some(escaped) = self.bump() else {
                            return Err(self.err("unterminated string"));
                        };
                        text.push(match escaped {
                            '\\' | '"' => escaped,
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            other => {
                                return Err(self.err(format!("unknown string escape `{other}`")));
                            }
                        });
                    }
                    other => text.push(other),
                }
            }
            return Ok(Literal::Text(text));
        }
        if self.keyword("true") {
            return Ok(Literal::Bool(true));
        }
        if self.keyword("false") {
            return Ok(Literal::Bool(false));
        }
        let start = self.pos;
        self.consume('-');
        if !self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            return Err(self.err("expected scalar literal"));
        }
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.bump();
        }
        let float = if self.consume('.') {
            if !self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                return Err(self.err("expected digits after decimal point"));
            }
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
            }
            true
        } else {
            false
        };
        // The sign is part of the text, so `i64::MIN` parses.
        let raw = &self.src[start..self.pos];
        if float {
            let value: f64 = raw
                .parse()
                .ok()
                .filter(|value: &f64| value.is_finite())
                .ok_or_else(|| self.err(format!("float `{raw}` is out of range")))?;
            return Ok(Literal::Float(value));
        }
        let value: i64 = raw
            .parse()
            .map_err(|_| self.err(format!("integer `{raw}` is out of range")))?;
        Ok(Literal::Int(value))
    }

    fn parse_int(&mut self) -> Result<i64, Error> {
        let start = self.pos;
        self.consume('-');
        if !self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            return Err(self.err("expected integer"));
        }
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.bump();
        }
        let raw = &self.src[start..self.pos];
        raw.parse()
            .map_err(|_| self.err(format!("integer `{raw}` is out of range")))
    }

    fn ident(&mut self) -> Result<Name, Error> {
        self.skip();
        let start = self.pos;
        let start_loc = self.location();
        let Some(first) = self.peek() else {
            return Err(self.err("expected identifier"));
        };
        if !(first == '_' || first.is_ascii_alphabetic()) {
            return Err(self.err(format!("expected identifier, found `{first}`")));
        }
        self.bump();
        while self
            .peek()
            .is_some_and(|ch| ch == '_' || ch.is_ascii_alphanumeric())
        {
            self.bump();
        }
        let raw = &self.src[start..self.pos];
        Name::parse(raw).map_err(|_| Error::Parse {
            location: start_loc,
            message: format!("invalid name `{raw}`"),
        })
    }

    fn expect(&mut self, expected: char) -> Result<(), Error> {
        if self.consume(expected) {
            Ok(())
        } else {
            Err(self.err(format!("expected `{expected}`")))
        }
    }

    fn consume(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn keyword(&mut self, word: &str) -> bool {
        if !self.src[self.pos..].starts_with(word) {
            return false;
        }
        let after = self.pos + word.len();
        let continues = self.src[after..]
            .chars()
            .next()
            .is_some_and(|ch| ch == '_' || ch.is_ascii_alphanumeric());
        if continues {
            return false;
        }
        self.consume_str(word)
    }

    fn consume_str(&mut self, expected: &str) -> bool {
        if self.src[self.pos..].starts_with(expected) {
            for _ in expected.chars() {
                self.bump();
            }
            true
        } else {
            false
        }
    }

    fn skip(&mut self) {
        loop {
            while self.peek().is_some_and(|ch| ch.is_whitespace()) {
                self.bump();
            }
            if self.peek() == Some('#') {
                while self.peek().is_some_and(|ch| ch != '\n') {
                    self.bump();
                }
                continue;
            }
            break;
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(ch)
    }

    fn eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn location(&self) -> Location {
        Location {
            line: self.line,
            column: self.column,
        }
    }

    fn err(&self, message: impl Into<String>) -> Error {
        Error::Parse {
            location: self.location(),
            message: message.into(),
        }
    }
}

#[derive(Default)]
struct Annotations {
    batch: bool,
    mutate: bool,
    key: bool,
    bounded: Option<u32>,
}

enum AggregateKind {
    Struct,
    Object,
}
