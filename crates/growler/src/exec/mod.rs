//! Selection executor.
//!
//! The checker turns a selection into a plan. This module runs the plan:
//! wave by wave, slot failures in place, `@batch` fields grouped, and no
//! resolver for a refused node or for a child of null or `$error`.

mod auth;
mod call;
mod data;
mod engine;
mod error;
mod fill;
pub mod idempotency;
pub mod live;
mod registry;
mod walk;

pub use crate::wire::ErrorCode;
pub use auth::{AllowAll, Authorize, DenyFields};
pub use call::{Budget, Ctx, FieldCall, ObjectKey, Output, Parent, Window};
pub use data::{data, scope};
pub use engine::{Config, Engine};
pub use error::Error;
pub use fill::{Fill, FromOutput, FromWire, Mismatch, Resolved, SchemaType, Timestamp, ToWire};
pub use registry::Registered;

/// Support for the code-first macros. Not a stable interface.
#[doc(hidden)]
pub mod macros {
    pub use super::fill::{output_member, wire_member};
    pub use super::registry::{
        linkme, ObjectReg, Receiver, Record, TypeKind, TypeReg, OBJECTS, TYPES,
    };
}

/// Application resolvers. One call is one field or method. The engine owns the walk.
///
/// Methods are async so a resolver can await a database. A resolver that does not
/// await is still an `async fn` with no `.await`.
pub trait Resolve {
    /// Resolve one field or method. `call` says which, on what parent, with what arguments.
    fn resolve(
        &mut self,
        call: &FieldCall,
    ) -> impl std::future::Future<Output = Result<Output, Error>>;

    /// All calls of one `@batch` member in one wave. Return one result per call, in order.
    ///
    /// The default resolves them one after another. Override it to load the
    /// group in one query: the annotation groups calls, it does not write the loader.
    fn resolve_batch(
        &mut self,
        calls: &[FieldCall],
    ) -> impl std::future::Future<Output = Vec<Result<Output, Error>>> {
        async move {
            let mut results = Vec::with_capacity(calls.len());
            for call in calls {
                results.push(self.resolve(call).await);
            }
            results
        }
    }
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

/// A future panicked. The panic message went to the panic hook, not to the client.
#[derive(Debug)]
pub(crate) struct Panicked;

impl From<Panicked> for Error {
    fn from(_: Panicked) -> Self {
        Self::new(ErrorCode::Internal, "panicked")
    }
}

/// Poll a future and turn a panic in it into `Err`.
pub(crate) async fn guarded<F: std::future::Future>(future: F) -> Result<F::Output, Panicked> {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        let polled =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| future.as_mut().poll(cx)));
        match polled {
            Ok(std::task::Poll::Ready(value)) => std::task::Poll::Ready(Ok(value)),
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Err(_) => std::task::Poll::Ready(Err(Panicked)),
        }
    })
    .await
}

/// The id every anonymous request runs under. An authenticated caller cannot take it.
pub(crate) const ANONYMOUS: &str = "anonymous";

/// An authenticated caller, or the anonymous one. Its id scopes idempotency keys and live caps.
#[derive(Clone)]
pub struct Caller {
    id: String,
}

impl Caller {
    /// An authenticated caller. The id is 1 to 128 bytes and is not `anonymous`.
    pub fn new(id: impl Into<String>) -> Result<Self, Error> {
        let id = id.into();
        if id.is_empty() || id.len() > 128 || id == ANONYMOUS {
            return Err(Error::new(ErrorCode::BadRequest, "caller id"));
        }
        Ok(Self { id })
    }

    pub(crate) fn anonymous() -> Self {
        Self {
            id: ANONYMOUS.to_owned(),
        }
    }

    /// The caller id. `anonymous` for the anonymous caller.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// True for a request the authenticator let through without a caller.
    /// No authenticated caller has the id `anonymous`.
    pub fn is_anonymous(&self) -> bool {
        self.id == ANONYMOUS
    }
}

impl std::fmt::Debug for Caller {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Caller")
    }
}

/// What an authenticator found in the request headers.
#[derive(Clone, Debug)]
pub enum Identity {
    /// No credentials. The call runs only where anonymous calls are allowed.
    Anonymous,
    /// An authenticated caller.
    Caller(Caller),
}

impl Identity {
    /// The caller, when there is one.
    pub fn caller(&self) -> Option<&Caller> {
        match self {
            Self::Anonymous => None,
            Self::Caller(caller) => Some(caller),
        }
    }
}
