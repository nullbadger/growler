use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};

use crate::schema::{Schema, TypeId};
use crate::wire::{head_len, selection::Checker, text_len, ErrorCode, Value};

use crate::exec::{Error, FromWire};

pub use crate::wire::selection::Window;

/// Shared cancel flag and scan budget for one call. Dropping the HTTP body cancels it.
#[derive(Debug)]
pub struct Budget {
    scans: AtomicU32,
    max: u32,
    cancel: Arc<AtomicBool>,
}

impl Budget {
    /// A budget of `max` units: one per resolver invocation, plus what resolvers report with `Ctx::spend`.
    pub fn new(max: u32) -> Arc<Self> {
        Arc::new(Self {
            scans: AtomicU32::new(0),
            max,
            cancel: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Fresh spend counter. Cancellation is shared with `self`.
    pub fn fresh(self: &Arc<Self>) -> Arc<Self> {
        Arc::new(Self {
            scans: AtomicU32::new(0),
            max: self.max,
            cancel: Arc::clone(&self.cancel),
        })
    }

    /// Tell the call to stop. Resolvers see it through `Ctx::cancelled`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// True when the call was cancelled: the client left, or the server gave up on it.
    /// A resolver that loops or waits should check this and return.
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Take `rows` units. False, and nothing is taken, when that would go over the budget.
    pub fn spend(&self, rows: u32) -> bool {
        let mut current = self.scans.load(Ordering::SeqCst);
        loop {
            let Some(next) = current.checked_add(rows) else {
                return false;
            };
            if next > self.max {
                return false;
            }
            match self
                .scans
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }
}

/// The identity of an object, checked against its `@key` declaration.
///
/// ```compile_fail,E0308
/// use growler::{exec::Parent, Value};
/// let parent = Parent::Entity { ty: "Book".into(), key: Some(Value::Null) };
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectKey(Arc<Value>);

impl ObjectKey {
    pub(super) fn checked(schema: &Schema, id: TypeId, value: Value) -> Option<Self> {
        if value.duplicate_key().is_some() {
            return None;
        }
        let checker = Checker::new(schema);
        let mut fields = schema.get(id)?.fields().iter().filter(|f| f.is_key());
        let first = fields.next()?;
        let Some(second) = fields.next() else {
            return checker
                .ty_matches(first.ty(), &value)
                .then(|| Self(Arc::new(value)));
        };
        let Value::Map(mut entries) = value else {
            return None;
        };
        let mut ordered = Vec::with_capacity(entries.len());
        for field in [first, second].into_iter().chain(fields) {
            let index = entries
                .iter()
                .position(|(name, _)| name == field.name().as_str())?;
            let (name, part) = entries.swap_remove(index);
            if !checker.ty_matches(field.ty(), &part) {
                return None;
            }
            ordered.push((name, part));
        }
        entries
            .is_empty()
            .then(|| Self(Arc::new(Value::Map(ordered))))
    }

    /// A single value or a composite key in declaration order.
    pub fn value(&self) -> &Value {
        &self.0
    }
}

/// Who the field hangs off. The engine sets this. Resolvers match it.
#[derive(Clone, Debug, PartialEq)]
pub enum Parent {
    /// A function of `$root`.
    Root,
    /// A method of an object that has no record: a compartment. The text is its schema name.
    Scope(String),
    /// A field or method of an object that a resolver returned.
    Entity {
        /// The schema name of the object type.
        ty: String,
        /// Its `@key`: the value of one key field, or a map of several.
        /// `None` for an object without a key: nothing can be resolved on it.
        key: Option<ObjectKey>,
    },
}

impl Parent {
    /// The schema name of the parent type. `None` at the root.
    pub(crate) fn ty(&self) -> Option<&str> {
        match self {
            Self::Root => None,
            Self::Scope(ty) | Self::Entity { ty, .. } => Some(ty),
        }
    }
}

/// One resolver invocation. Owned so a wave can batch it.
#[derive(Clone, Debug)]
pub struct FieldCall {
    caller_id: String,
    field_name: String,
    parent: Parent,
    record: Option<Arc<Output>>,
    args: Vec<(String, Value)>,
    window: Option<Window>,
    watches: Arc<Mutex<Vec<Vec<u8>>>>,
    budget: Arc<Budget>,
}

pub(crate) struct CallParts {
    pub caller_id: String,
    pub field_name: String,
    pub parent: Parent,
    pub record: Option<Arc<Output>>,
    pub args: Vec<(String, Value)>,
    pub window: Option<Window>,
    pub budget: Arc<Budget>,
}

impl FieldCall {
    pub(crate) fn new(parts: CallParts) -> Self {
        Self {
            caller_id: parts.caller_id,
            field_name: parts.field_name,
            parent: parts.parent,
            record: parts.record,
            args: parts.args,
            window: parts.window,
            watches: Arc::new(Mutex::new(Vec::new())),
            budget: parts.budget,
        }
    }

    /// The id of the caller. `anonymous` for an anonymous request.
    pub fn caller_id(&self) -> &str {
        &self.caller_id
    }

    /// The schema name of the field or method to resolve.
    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    /// What the field hangs off.
    pub fn parent(&self) -> &Parent {
        &self.parent
    }

    /// The record the parent resolver returned, when the parent is a keyed object.
    /// It is the `Output::Object` itself: the key and the fields that were filled.
    pub fn record(&self) -> Option<&Output> {
        self.record.as_deref()
    }

    /// Arguments as sent, plus schema defaults for the ones that were omitted.
    pub fn args(&self) -> &[(String, Value)] {
        &self.args
    }

    /// The part of a list this call may load. `None` when the field is not a list.
    pub fn window(&self) -> Option<Window> {
        self.window
    }

    /// One argument as a wire value. `None` when it was omitted and has no default.
    pub fn arg(&self, name: &str) -> Option<&Value> {
        self.args
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// Decode one argument. An omitted argument is `None` for an `Option` and
    /// `bad_request` otherwise.
    pub fn decode<T: FromWire>(&self, name: &str) -> Result<T, Error> {
        let decoded = match self.arg(name) {
            Some(value) => T::from_wire(value).ok(),
            None => T::absent(),
        };
        decoded.ok_or_else(|| Error::new(ErrorCode::BadRequest, name))
    }

    /// The view of this call that resolver methods get.
    pub fn ctx(&self) -> Ctx<'_> {
        Ctx { call: self }
    }

    pub(crate) fn take_watches(&self) -> Vec<Vec<u8>> {
        self.watches
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drain(..)
            .collect()
    }
}

/// What a method sees. The engine picked the method. The method does not route.
pub struct Ctx<'a> {
    call: &'a FieldCall,
}

impl<'a> Ctx<'a> {
    /// The id of the caller. `anonymous` for an anonymous request.
    pub fn caller_id(&self) -> &str {
        self.call.caller_id()
    }

    /// Request data of type `T`, as given to `Service::with_data` or [`scope`](crate::exec::scope).
    /// `internal` when there is none.
    pub fn data<T: std::any::Any + Send + Sync>(&self) -> Result<Arc<T>, Error> {
        crate::exec::data::<T>()
    }

    /// The `@key` of the parent object. `None` at the root, in a compartment, and for an object without a key.
    pub fn parent_key(&self) -> Option<&'a Value> {
        match self.call.parent() {
            Parent::Entity { key, .. } => key.as_ref().map(ObjectKey::value),
            Parent::Root | Parent::Scope(_) => None,
        }
    }

    /// The part of a list this call may load. A resolver of an unbounded list
    /// must not return more. `None` when the member is not a list.
    pub fn window(&self) -> Option<Window> {
        self.call.window()
    }

    /// One argument as a wire value. `None` when it was omitted and has no default.
    pub fn arg(&self, name: &str) -> Option<&Value> {
        self.call.arg(name)
    }

    /// Every argument, with schema defaults filled in.
    pub fn args(&self) -> &[(String, Value)] {
        self.call.args()
    }

    /// Re-execute this live call when `topic` is notified. Ignored on a unary call.
    /// A live call must watch at least one topic.
    pub fn watch(&self, topic: &[u8]) {
        self.call
            .watches
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(topic.to_vec());
    }

    /// True when the call was cancelled: the client left, or the server gave up on it.
    /// A resolver that loops or waits should check this and return.
    pub fn cancelled(&self) -> bool {
        self.call.budget.cancelled()
    }

    /// Charge rows this resolver examined against the budget of the call.
    /// `Err` is `too_large`: the rows do not fit what is left. Return it, and
    /// this slot is `too_large`.
    pub fn spend(&self, rows: u32) -> Result<(), Error> {
        if self.call.budget.spend(rows) {
            Ok(())
        } else {
            Err(Error::new(ErrorCode::TooLarge, "scan budget"))
        }
    }
}

/// What a resolver returns. The engine binds it to the selection.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// An absent optional. Children are not resolved.
    Null,
    /// A scalar, or a unit enum as its variant name.
    Scalar(Value),
    /// A struct: its members by schema name.
    Struct(Vec<(String, Value)>),
    /// A data enum.
    Enum {
        /// The active variant.
        tag: String,
        /// Its fields. An object-typed field may be left out; it is then resolved on the owning object.
        body: Vec<(String, Output)>,
    },
    /// An object record.
    Object {
        /// The `@key`: the value of one key field, or a map of several.
        /// `None` for an object without a key.
        key: Option<Value>,
        /// The members this resolver already has, by schema name. A member
        /// that is left out is resolved when it is selected.
        filled: Vec<(String, Output)>,
    },
    /// An object without a record: only its methods can be selected.
    Scope,
    /// A list. An element may be `Error`; the rest of the list is kept.
    List(Vec<Output>),
    /// This slot failed. Siblings are not affected.
    Error(Error),
}

impl Output {
    /// This output as one value: what a struct member or a `@key` holds. An
    /// object has no value form and is null.
    pub fn into_wire(self) -> Value {
        match self {
            Self::Null | Self::Object { .. } | Self::Scope => Value::Null,
            Self::Scalar(value) => value,
            Self::Struct(fields) => Value::Map(fields),
            Self::Enum { tag, body } => {
                let value = if body.is_empty() {
                    Value::Null
                } else {
                    Value::Map(
                        body.into_iter()
                            .map(|(key, value)| (key, value.into_wire()))
                            .collect(),
                    )
                };
                Value::Map(vec![(tag, value)])
            }
            Self::List(items) => Value::Array(items.into_iter().map(Self::into_wire).collect()),
            Self::Error(error) => error.wire(),
        }
    }

    /// Bytes this value takes on the wire when all of it is selected.
    pub(crate) fn encoded_len(&self) -> usize {
        let members = |members: &[(String, Output)]| {
            head_len(members.len() as u64)
                + members
                    .iter()
                    .map(|(key, value)| text_len(key) + value.encoded_len())
                    .sum::<usize>()
        };
        match self {
            Self::Null | Self::Scope => 1,
            Self::Scalar(value) => value.encoded_len(),
            Self::Struct(fields) => {
                head_len(fields.len() as u64)
                    + fields
                        .iter()
                        .map(|(key, value)| text_len(key) + value.encoded_len())
                        .sum::<usize>()
            }
            Self::Enum { tag, body } => {
                1 + text_len(tag) + if body.is_empty() { 1 } else { members(body) }
            }
            Self::Object { key, filled } => {
                key.as_ref().map_or(1, Value::encoded_len) + members(filled)
            }
            Self::List(items) => {
                head_len(items.len() as u64) + items.iter().map(Self::encoded_len).sum::<usize>()
            }
            Self::Error(error) => error.wire().encoded_len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Budget;

    #[test]
    fn fresh_budget_resets_spend_and_shares_cancel() {
        let budget = Budget::new(2);
        assert!(budget.spend(2));
        assert!(!budget.spend(1));
        let again = budget.fresh();
        assert!(again.spend(2));
        assert!(!budget.cancelled());
        budget.cancel();
        assert!(again.cancelled());
    }

    #[test]
    fn spend_does_not_wrap_the_cap_open() {
        let budget = Budget::new(1);
        assert!(!budget.spend(u32::MAX));
        assert!(budget.spend(1));
        assert!(!budget.spend(1));
    }
}
