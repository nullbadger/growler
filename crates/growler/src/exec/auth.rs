use crate::schema::Field;
use crate::wire::ErrorCode;

use crate::exec::{call::Parent, error::Error, Caller};

/// Decides, per member, whether this caller may read or call it.
///
/// The engine asks before every resolver and before it renders any member a
/// parent record already holds, including the members of a struct selected
/// with `true`. [`Field::owner`] names the declaring type or variant.
/// `parent` is the object the selection hangs off; for a member of a struct
/// value it is the object that holds the struct.
pub trait Authorize {
    /// `Ok` lets the member through. `Err` becomes the `$error` of that slot: use
    /// `forbidden`, or `not_found` when the caller must not learn that the member exists.
    fn allow(&self, caller: &Caller, field: &Field, parent: &Parent) -> Result<(), Error>;
}

impl<T: Authorize + ?Sized> Authorize for &T {
    fn allow(&self, caller: &Caller, field: &Field, parent: &Parent) -> Result<(), Error> {
        (**self).allow(caller, field, parent)
    }
}

/// Allows every member. What an engine without an authorizer uses.
pub struct AllowAll;

impl Authorize for AllowAll {
    fn allow(&self, _caller: &Caller, _field: &Field, _parent: &Parent) -> Result<(), Error> {
        Ok(())
    }
}

/// Denies members by name, on every type. A denied member is a slot error and
/// its siblings still run. This is a demonstration, not tenant isolation.
pub struct DenyFields {
    names: Vec<String>,
}

impl DenyFields {
    /// Deny every member with one of these schema names.
    pub fn new(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            names: names.into_iter().map(Into::into).collect(),
        }
    }
}

impl Authorize for DenyFields {
    fn allow(&self, _caller: &Caller, field: &Field, _parent: &Parent) -> Result<(), Error> {
        if self.names.iter().any(|name| name == field.name().as_str()) {
            return Err(Error::new(ErrorCode::Forbidden, field.name().as_str()));
        }
        Ok(())
    }
}
