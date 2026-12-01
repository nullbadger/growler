use crate::schema::Field;
use crate::wire::ErrorCode;

use crate::exec::{call::Parent, error::ExecError, Caller};

pub trait Authorize {
    fn allow(&self, caller: &Caller, field: &Field, parent: &Parent) -> Result<(), ExecError>;
}

pub struct AllowAll;

impl Authorize for AllowAll {
    fn allow(&self, _caller: &Caller, _field: &Field, _parent: &Parent) -> Result<(), ExecError> {
        Ok(())
    }
}

/// Denies named fields. Used so a secret field is a slot error and its siblings still run.
pub struct DenyFields {
    names: Vec<String>,
}

impl DenyFields {
    pub fn new(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            names: names.into_iter().map(Into::into).collect(),
        }
    }
}

impl Authorize for DenyFields {
    fn allow(&self, _caller: &Caller, field: &Field, _parent: &Parent) -> Result<(), ExecError> {
        if self.names.iter().any(|name| name == field.name().as_str()) {
            return Err(ExecError::new(ErrorCode::Forbidden, field.name().as_str()));
        }
        Ok(())
    }
}
