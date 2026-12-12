//! The executor for a code-first API: registered resolvers, request data,
//! an authorizer, and an idempotency store, behind [`Execute`].

use std::{any::Any, sync::Arc};

use crate::exec::idempotency;
use crate::exec::{self, scope, AllowAll, Authorize, Budget, Engine, Identity, Registered};
use crate::schema::{self, Limits, Schema};
use crate::wire::selection;

use crate::server::{CallFuture, Execute};

/// Serves the `#[object]` impls of this binary.
///
/// Each call gets its own [`Engine`], and runs with the request data in
/// reach of `Ctx::data`. Keys are kept in memory unless [`Service::with_store`]
/// supplies another store. A hand-written resolver implements [`Execute`].
pub struct Service<A = AllowAll, I = idempotency::Memory> {
    schema: Schema,
    authorizer: A,
    idempotency: I,
    config: exec::Config,
    data: Vec<Arc<dyn Any + Send + Sync>>,
}

impl Service {
    /// Build and check the schema of everything registered in this binary,
    /// and serve it with no authorizer.
    pub fn registered(limits: &Limits) -> Result<Self, schema::Error> {
        Ok(Self {
            schema: Schema::registered(limits)?,
            authorizer: AllowAll,
            idempotency: idempotency::Memory::default(),
            config: exec::Config::default(),
            data: Vec::new(),
        })
    }
}

impl<A, I> Service<A, I> {
    /// A value resolvers reach with `ctx.data::<T>()`. One value per type.
    pub fn with_data<T: Any + Send + Sync>(mut self, value: Arc<T>) -> Self {
        self.data.push(value);
        self
    }

    /// The field authorizer. Without one every field is allowed.
    pub fn with_authorizer<B>(self, authorizer: B) -> Service<B, I> {
        Service {
            schema: self.schema,
            authorizer,
            idempotency: self.idempotency,
            config: self.config,
            data: self.data,
        }
    }

    /// Share this store across calls. Claim and settlement are synchronous.
    pub fn with_store<S: idempotency::Store + Sync + 'static>(self, store: S) -> Service<A, S> {
        Service {
            schema: self.schema,
            authorizer: self.authorizer,
            idempotency: store,
            config: self.config,
            data: self.data,
        }
    }

    /// Deadline, invocation cap, and whether anonymous requests are allowed.
    pub fn with_config(mut self, config: exec::Config) -> Self {
        self.config = config;
        self
    }

    /// The schema this service runs.
    pub fn schema(&self) -> &Schema {
        &self.schema
    }
}

impl<A, I> Execute for Service<A, I>
where
    A: Authorize + Send + Sync + 'static,
    I: idempotency::Store + Sync + 'static,
{
    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn config(&self) -> exec::Config {
        self.config
    }

    fn call<'a>(
        &'a self,
        checked: &'a selection::Checked,
        identity: &'a Identity,
        budget: &'a Arc<Budget>,
    ) -> CallFuture<'a> {
        Box::pin(async move {
            let mut engine =
                Engine::new(Registered, &self.authorizer, &self.idempotency, self.config);
            let run = engine.execute(checked, identity, budget);
            let response = scope(self.data.clone(), run).await;
            (response, engine.topics().to_vec())
        })
    }
}
