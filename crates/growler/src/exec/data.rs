//! Request data: values a resolver reaches by type while its call runs.

use std::{
    any::{Any, TypeId},
    collections::HashMap,
    future::Future,
    sync::Arc,
};

use tokio::task_local;

use crate::exec::{Error, ErrorCode};

task_local! {
    static CURRENT: HashMap<TypeId, Arc<dyn Any + Send + Sync>>;
}

/// Run `future` with request data in reach of [`data`] and `Ctx::data`.
///
/// The data lives in a task local. A resolver that spawns its own task must
/// carry what it needs into that task.
pub async fn scope<F>(values: Vec<Arc<dyn Any + Send + Sync>>, future: F) -> F::Output
where
    F: Future,
{
    let mut map = HashMap::new();
    for value in values {
        map.insert((*value).type_id(), value);
    }
    CURRENT.scope(map, future).await
}

/// The request data of type `T` for the call that is running. `internal` outside a [`scope`].
pub fn data<T: Any + Send + Sync>() -> Result<Arc<T>, Error> {
    let missing = || Error::new(ErrorCode::Internal, "missing request data");
    CURRENT
        .try_with(|map| {
            map.get(&TypeId::of::<T>())
                .cloned()
                .and_then(|value| value.downcast::<T>().ok())
        })
        .ok()
        .flatten()
        .ok_or_else(missing)
}
