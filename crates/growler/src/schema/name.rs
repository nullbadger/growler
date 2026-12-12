use crate::schema::error::Error;

/// Schema identifier. Does not start with `$` and matches `[A-Za-z_][A-Za-z0-9_]*`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(String);

impl Name {
    /// Check and wrap an identifier.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        if !Self::is_valid(raw) {
            return Err(Error::invalid(format!("invalid name `{raw}`")));
        }
        Ok(Self(raw.to_owned()))
    }

    /// The identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True when `raw` matches `[A-Za-z_][A-Za-z0-9_]*`.
    pub fn is_valid(raw: &str) -> bool {
        let mut chars = raw.chars();
        match chars.next() {
            Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
            _ => return false,
        }
        chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
