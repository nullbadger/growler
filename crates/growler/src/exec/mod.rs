//! Selection executor.
//!
//! The checker decides which nodes are legal. This module is the only walker.
//! It runs a wave, applies slot failures, batches `@batch` fields, and does
//! not call a resolver for a failed node or for a child of null or `$error`.

mod auth;
mod call;
mod engine;
mod error;
mod fill;
mod idempotency;
mod live;
mod registry;

pub use crate::wire::ErrorCode;
pub use auth::{AllowAll, Authorize, DenyFields};
pub use call::{Budget, Ctx, FieldCall, Output, Parent, Window};
pub use engine::{Engine, ExecConfig};
pub use error::ExecError;
pub use fill::{output_wire, Fill, FromWire, ToWire};
pub use idempotency::{Claim, IdemKey, IdemLookup, Idempotency, MemoryIdempotency};
pub use live::{LiveWait, MemoryNotifier, Notify, Subscription, Wait};
#[doc(hidden)]
pub use registry::linkme;
pub use registry::{
    data, dispatch, registered_schema, schema_source, scope, ObjectReg, TypeReg, OBJECTS, TYPES,
};

use crate::schema::Name;

/// Application resolvers. One call is one field or method. The engine owns the walk.
///
/// Methods are async so a resolver can await a database. A resolver that does not
/// await is still an `async fn` with no `.await`.
pub trait Resolve {
    fn resolve(
        &mut self,
        call: &FieldCall,
    ) -> impl std::future::Future<Output = Result<Output, ExecError>>;

    fn resolve_batch(
        &mut self,
        calls: &[FieldCall],
    ) -> impl std::future::Future<Output = Vec<Result<Output, ExecError>>>;
}

/// Poll a resolver that does not wait. Tests and tools use this. A pending resolver
/// must be awaited on a runtime instead.
pub fn drive<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(value) => value,
        std::task::Poll::Pending => panic!("growler resolver is pending; await it on a runtime"),
    }
}

#[derive(Clone)]
pub struct Caller {
    id: String,
}

impl Caller {
    pub fn new(id: impl Into<String>) -> Result<Self, ExecError> {
        let id = id.into();
        if id.is_empty() || id.len() > 128 {
            return Err(ExecError::new(ErrorCode::BadRequest, "caller id"));
        }
        Ok(Self { id })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl std::fmt::Debug for Caller {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Caller")
    }
}

#[derive(Clone, Debug)]
pub enum Identity {
    Anonymous,
    Caller(Caller),
}

impl Identity {
    pub fn caller(&self) -> Option<&Caller> {
        match self {
            Self::Anonymous => None,
            Self::Caller(caller) => Some(caller),
        }
    }
}

pub(crate) fn type_name(schema: &crate::schema::Schema, id: crate::schema::TypeId) -> String {
    schema.type_name(id)
}

pub(crate) fn parse_name(raw: &str) -> Option<Name> {
    Name::parse(raw).ok()
}
