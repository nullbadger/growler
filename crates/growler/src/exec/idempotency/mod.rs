//! Retry records for keyed `@mutate` calls: the store an engine files them in.
//!
//! An engine claims the key of a call, runs it, and settles the claim with
//! what the call's writes returned. A retry of the key is answered with those
//! returns instead of running the writes again.

mod fingerprint;
mod memory;

pub(super) use fingerprint::{effect_id, fingerprint};
pub use memory::Memory;

use std::collections::HashMap;

use crate::exec::call::Output;

/// What one keyed request is filed under: the caller, the key it sent, and the hash of its selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    caller: String,
    token: String,
    hash: String,
}

impl Key {
    /// Build a key. The engine does this; a store only reads it.
    pub fn new(
        caller: impl Into<String>,
        token: impl Into<String>,
        hash: impl Into<String>,
    ) -> Self {
        Self {
            caller: caller.into(),
            token: token.into(),
            hash: hash.into(),
        }
    }

    /// The caller id. Keys of different callers never meet.
    pub fn caller(&self) -> &str {
        &self.caller
    }

    /// The `idempotency` value of the request.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The digest of the selection. The same token with another hash is a conflict.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    fn len(&self) -> usize {
        self.caller.len() + self.token.len() + self.hash.len()
    }
}

/// One hold on one key. Only the issuing store knows how to settle it.
///
/// Settlement consumes the hold. There is no id to copy, key to substitute,
/// or second store to hand it to.
///
/// ```compile_fail,E0382
/// use std::collections::HashMap;
/// use growler::exec::idempotency::{Key, Lookup, Memory, Store};
///
/// let store = Memory::default();
/// let key = Key::new("ada", "pay-1", "hash");
/// let Lookup::Claimed { claim, .. } = store.claim(&key) else {
///     return;
/// };
/// let _ = claim.settle(HashMap::new());
/// let _ = claim.settle(HashMap::new()); // `claim` has moved
/// ```
pub struct Claim(Box<dyn FnOnce(Returns) -> Result<(), NotStored> + Send>);

/// The records of individual writes, indexed by the engine's opaque effect id.
pub type Returns = HashMap<String, Output>;

impl Claim {
    /// Capture the store, key and generation of this hold, without retaining a lock.
    pub fn new(settle: impl FnOnce(Returns) -> Result<(), NotStored> + Send + 'static) -> Self {
        Self(Box::new(settle))
    }

    /// Add the new returns and release the key. A stale claim must never
    /// change a later holder's record. Forget an empty record. If the new
    /// returns cannot be kept, leave the key in flight and return `Err`.
    pub fn settle(self, returns: Returns) -> Result<(), NotStored> {
        self.0(returns)
    }
}

impl std::fmt::Debug for Claim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Claim")
    }
}

/// What a store answers to [`Store::claim`].
#[derive(Debug)]
pub enum Lookup {
    /// The key belongs to this call until its claim is settled. Any other
    /// call that claims it meanwhile is answered [`Lookup::InFlight`].
    Claimed {
        /// The hold on the key. [`Claim::settle`] consumes it.
        claim: Claim,
        /// What earlier runs of the key stored, by call. Empty on a first run.
        returns: Returns,
    },
    /// The key is known with another request hash.
    Conflict,
    /// Another call holds the key right now.
    InFlight,
    /// The store cannot take another key. Not a protocol conflict.
    Unavailable,
}

/// The returns of a call could not be kept. Its writes may have happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the idempotency record was not stored")]
pub struct NotStored;

/// Retry records. `claim` is the only way to observe and insert.
///
/// Neither `claim` nor the settlement callback may hold a lock across resolver I/O.
/// A crash before `settle` drops the record. That is not exactly-once.
pub trait Store: Send {
    /// Look the key up and, if no other call holds it, take it. The returned
    /// [`Claim`] must implement the settlement rules in [`Claim::settle`].
    fn claim(&self, key: &Key) -> Lookup;
}

impl<I: Store + Sync + ?Sized> Store for &I {
    fn claim(&self, key: &Key) -> Lookup {
        (**self).claim(key)
    }
}
