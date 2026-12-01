use std::{
    any::{Any, TypeId},
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::OnceLock,
};

use tokio::task_local;

use crate::exec::{ErrorCode, ExecError, FieldCall, Output, Parent};

pub use linkme;

#[linkme::distributed_slice]
pub static TYPES: [TypeReg];

#[linkme::distributed_slice]
pub static OBJECTS: [ObjectReg];

pub struct TypeReg {
    pub schema: &'static str,
}

pub struct ObjectReg {
    pub name: &'static str,
    pub schema: &'static str,
    #[allow(clippy::type_complexity)]
    pub call: for<'a> fn(
        &'a FieldCall,
    )
        -> Pin<Box<dyn Future<Output = Result<Output, ExecError>> + Send + 'a>>,
}

task_local! {
    static CURRENT: HashMap<TypeId, std::sync::Arc<dyn Any + Send + Sync>>;
}

pub async fn scope<F>(values: Vec<std::sync::Arc<dyn Any + Send + Sync>>, future: F) -> F::Output
where
    F: Future,
{
    let mut map = HashMap::new();
    for value in values {
        map.insert((*value).type_id(), value);
    }
    CURRENT.scope(map, future).await
}

pub fn data<T: Any + Send + Sync>() -> Result<std::sync::Arc<T>, ExecError> {
    CURRENT
        .try_with(|map| {
            map.get(&TypeId::of::<T>())
                .cloned()
                .and_then(|value| value.downcast::<T>().ok())
                .ok_or_else(|| ExecError::new(ErrorCode::Internal, "missing request data"))
        })
        .unwrap_or_else(|_| Err(ExecError::new(ErrorCode::Internal, "missing request data")))
}

pub fn schema_source() -> String {
    let mut parts = Vec::new();
    for item in TYPES {
        parts.push(item.schema);
    }
    for item in OBJECTS {
        parts.push(item.schema);
    }
    crate::schema::Schema::document(&parts)
}

/// Build the checked runtime schema from registered Rust types and object impls.
pub fn registered_schema(
    limits: &crate::schema::Limits,
) -> Result<crate::schema::Schema, crate::schema::SchemaError> {
    crate::schema::Schema::parse(&schema_source(), limits)
}

pub async fn dispatch(call: &FieldCall) -> Result<Output, ExecError> {
    let name = match call.parent() {
        Parent::Root => "$root",
        Parent::Scope(name) | Parent::Entity { ty: name, .. } => name.as_str(),
    };
    let Some(object) = objects().get(name) else {
        return Err(ExecError::new(ErrorCode::BadSelection, "unknown field"));
    };
    (object.call)(call).await
}

fn objects() -> &'static HashMap<&'static str, &'static ObjectReg> {
    static TABLE: OnceLock<HashMap<&'static str, &'static ObjectReg>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = HashMap::new();
        for item in OBJECTS {
            if map.insert(item.name, item).is_some() {
                panic!("duplicate growler object `{}`", item.name);
            }
        }
        map
    })
}
