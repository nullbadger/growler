use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};

use crate::wire::WireValue;

use crate::exec::FromWire;

/// Shared cancel flag and scan budget for one call. Dropping the HTTP body cancels it.
#[derive(Debug)]
pub struct Budget {
    scans: AtomicU32,
    max: u32,
    cancel: Arc<AtomicBool>,
}

impl Budget {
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

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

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

/// Who the field hangs off. The engine sets this. Resolvers match it.
#[derive(Clone, Debug, PartialEq)]
pub enum Parent {
    Root,
    Scope(String),
    Entity { ty: String, id: WireValue },
}

/// How much of a list the resolver may load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    Scalar,
    At(u64),
    Slice { start: u64, end: u64 },
    All { bound: u32 },
}

impl Window {
    pub fn limit(self) -> Option<u64> {
        match self {
            Self::Scalar => None,
            Self::At(_) => Some(1),
            Self::Slice { start, end } => Some(end.saturating_sub(start)),
            Self::All { bound } => Some(u64::from(bound)),
        }
    }
}

/// One resolver invocation. Owned so a wave can batch it.
#[derive(Clone, Debug)]
pub struct FieldCall {
    caller_id: String,
    field_name: String,
    parent: Parent,
    args: Vec<(String, WireValue)>,
    window: Window,
    watches: Arc<Mutex<Vec<Vec<u8>>>>,
    budget: Arc<Budget>,
}

impl FieldCall {
    pub(crate) fn new(
        caller_id: String,
        field_name: String,
        parent: Parent,
        args: Vec<(String, WireValue)>,
        window: Window,
        budget: Arc<Budget>,
    ) -> Self {
        Self {
            caller_id,
            field_name,
            parent,
            args,
            window,
            watches: Arc::new(Mutex::new(Vec::new())),
            budget,
        }
    }

    pub fn caller_id(&self) -> &str {
        &self.caller_id
    }

    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    pub fn parent(&self) -> &Parent {
        &self.parent
    }

    pub fn args(&self) -> &[(String, WireValue)] {
        &self.args
    }

    pub fn window(&self) -> Window {
        self.window
    }

    pub fn arg(&self, name: &str) -> Option<&WireValue> {
        self.args
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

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

    pub fn text_arg(
        &self,
        name: &str,
        default: Option<&str>,
    ) -> Result<String, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => default.map(str::to_owned).ok_or_else(|| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
            Some(WireValue::Text(value)) => Ok(value.clone()),
            Some(_) => Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            )),
        }
    }

    pub fn text_opt(
        &self,
        name: &str,
        default: Option<&str>,
    ) -> Result<Option<String>, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => Ok(default.map(str::to_owned)),
            Some(WireValue::Text(value)) => Ok(Some(value.clone())),
            Some(_) => Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            )),
        }
    }

    pub fn int_arg(&self, name: &str, default: Option<i64>) -> Result<i64, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => default.ok_or_else(|| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
            Some(value) => value.as_int().ok_or_else(|| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
        }
    }

    pub fn int_opt(
        &self,
        name: &str,
        default: Option<i64>,
    ) -> Result<Option<i64>, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => Ok(default),
            Some(value) => value.as_int().map(Some).ok_or_else(|| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
        }
    }

    pub fn bool_arg(
        &self,
        name: &str,
        default: Option<bool>,
    ) -> Result<bool, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => default.ok_or_else(|| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
            Some(WireValue::Bool(value)) => Ok(*value),
            Some(_) => Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            )),
        }
    }

    pub fn float_arg(
        &self,
        name: &str,
        default: Option<f64>,
    ) -> Result<f64, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => default.ok_or_else(|| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
            Some(WireValue::Float(value)) => Ok(*value),
            Some(WireValue::Int(value)) => Ok(*value as f64),
            Some(_) => Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            )),
        }
    }

    pub fn float_opt(
        &self,
        name: &str,
        default: Option<f64>,
    ) -> Result<Option<f64>, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => Ok(default),
            Some(WireValue::Float(value)) => Ok(Some(*value)),
            Some(WireValue::Int(value)) => Ok(Some(*value as f64)),
            Some(_) => Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            )),
        }
    }

    pub fn text_list(&self, name: &str) -> Result<Vec<String>, crate::exec::ExecError> {
        let Some(WireValue::Array(items)) = self.arg(name) else {
            return Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            ));
        };
        items
            .iter()
            .map(|item| {
                item.as_text().map(str::to_owned).ok_or_else(|| {
                    crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
                })
            })
            .collect()
    }

    pub fn text_list_opt(&self, name: &str) -> Result<Option<Vec<String>>, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => Ok(None),
            Some(_) => self.text_list(name).map(Some),
        }
    }

    pub fn wire_arg<T: FromWire>(&self, name: &str) -> Result<T, crate::exec::ExecError> {
        let Some(value) = self.arg(name) else {
            return Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            ));
        };
        T::from_wire(value)
            .map_err(|()| crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name))
    }

    pub fn wire_opt<T: FromWire>(&self, name: &str) -> Result<Option<T>, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => Ok(None),
            Some(value) => T::from_wire(value).map(Some).map_err(|()| {
                crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
            }),
        }
    }

    pub fn wire_list<T: FromWire>(&self, name: &str) -> Result<Vec<T>, crate::exec::ExecError> {
        let Some(WireValue::Array(items)) = self.arg(name) else {
            return Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadRequest,
                name,
            ));
        };
        items
            .iter()
            .map(|item| {
                T::from_wire(item).map_err(|()| {
                    crate::exec::ExecError::new(crate::wire::ErrorCode::BadRequest, name)
                })
            })
            .collect()
    }

    pub fn wire_list_opt<T: FromWire>(
        &self,
        name: &str,
    ) -> Result<Option<Vec<T>>, crate::exec::ExecError> {
        match self.arg(name) {
            None | Some(WireValue::Null) => Ok(None),
            Some(_) => self.wire_list(name).map(Some),
        }
    }
}

/// What a method sees. The engine picked the method. The method does not route.
pub struct Ctx<'a> {
    call: &'a FieldCall,
}

impl Ctx<'_> {
    pub fn caller_id(&self) -> &str {
        self.call.caller_id()
    }

    pub fn data<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<std::sync::Arc<T>, crate::exec::ExecError> {
        crate::exec::data::<T>()
    }

    pub fn parent_value(&self) -> WireValue {
        match self.call.parent() {
            crate::exec::Parent::Entity { id, .. } => id.clone(),
            _ => WireValue::Null,
        }
    }

    pub fn window(&self) -> Window {
        self.call.window()
    }

    pub fn arg(&self, name: &str) -> Option<&WireValue> {
        self.call.arg(name)
    }

    pub fn args(&self) -> &[(String, WireValue)] {
        self.call.args()
    }

    pub fn watch(&self, topic: &[u8]) {
        self.call
            .watches
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(topic.to_vec());
    }

    pub fn cancelled(&self) -> bool {
        self.call.budget.cancelled()
    }

    /// Charge rows this resolver examined. Over budget stops the call.
    pub fn spend(&self, rows: u32) -> Result<(), crate::exec::ExecError> {
        if self.call.budget.spend(rows) {
            Ok(())
        } else {
            Err(crate::exec::ExecError::new(
                crate::wire::ErrorCode::BadSelection,
                "scan budget",
            ))
        }
    }
}

/// What a resolver returns. The engine projects the selection. It does not clone a record to do that.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Null,
    Scalar(WireValue),
    Struct(Vec<(String, WireValue)>),
    Enum {
        tag: String,
        body: Vec<(String, Output)>,
    },
    Object {
        id: WireValue,
        filled: Vec<(String, Output)>,
    },
    Scope,
    List(Vec<Output>),
    Error(crate::exec::ExecError),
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
