use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

use crate::exec::call::Output;

const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_MAX_ENTRIES: usize = 4_096;
const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdemKey {
    caller: String,
    token: String,
    hash: String,
}

impl IdemKey {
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

    pub fn caller(&self) -> &str {
        &self.caller
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }
}

/// Ties `commit` / `abort` to the `claim` that won. A late call with another claim is a no-op.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim(u64);

pub enum IdemLookup {
    /// This caller won the claim. The entry is in-flight until `commit`, `merge`, or `abort`.
    Miss(Claim),
    /// Exclusive replay. The row is in-flight until `merge` or `release`.
    Replay(Claim, HashMap<String, Output>),
    Conflict,
    InFlight,
    /// The in-memory store is at its cap. Not a protocol conflict.
    Unavailable,
}

/// One-process retry records. `claim` is the only way to observe and insert.
///
/// Methods take `&self` so an embedder does not hold a process lock across resolver I/O.
/// A crash before `commit` drops the record. That is not exactly-once.
pub trait Idempotency: Send {
    fn claim(&self, key: &IdemKey) -> IdemLookup;
    fn commit(&self, key: &IdemKey, claim: Claim, returns: HashMap<String, Output>) -> bool;
    fn merge(&self, key: &IdemKey, claim: Claim, returns: HashMap<String, Output>) -> bool;
    fn abort(&self, key: &IdemKey, claim: Claim);
    /// Clear in-flight after a replay that stored nothing. Keeps the existing returns.
    fn release(&self, key: &IdemKey, claim: Claim);
}

#[derive(Clone)]
pub struct MemoryIdempotency {
    inner: std::sync::Arc<Mutex<Store>>,
    next_claim: std::sync::Arc<AtomicU64>,
}

struct Store {
    entries: HashMap<(String, String), Entry>,
    ttl: Duration,
    max_entries: usize,
    max_bytes: usize,
    bytes: usize,
}

struct Entry {
    hash: String,
    returns: HashMap<String, Output>,
    inflight: bool,
    claim: u64,
    expires: Instant,
    bytes: usize,
}

impl Default for MemoryIdempotency {
    fn default() -> Self {
        Self::with_ttl(DEFAULT_TTL)
    }
}

impl MemoryIdempotency {
    pub fn with_ttl(ttl: Duration) -> Self {
        Self::with_limits(ttl, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_BYTES)
    }

    pub fn with_limits(ttl: Duration, max_entries: usize, max_bytes: usize) -> Self {
        Self {
            inner: std::sync::Arc::new(Mutex::new(Store {
                entries: HashMap::new(),
                ttl,
                max_entries,
                max_bytes,
                bytes: 0,
            })),
            next_claim: std::sync::Arc::new(AtomicU64::new(1)),
        }
    }

    fn ticket(&self) -> Claim {
        Claim(self.next_claim.fetch_add(1, Ordering::SeqCst))
    }
}

impl Idempotency for MemoryIdempotency {
    fn claim(&self, key: &IdemKey) -> IdemLookup {
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        store.sweep();
        let ttl = store.ttl;
        let map_key = (key.caller.clone(), key.token.clone());
        if let Some(entry) = store.entries.get_mut(&map_key) {
            if entry.hash != key.hash {
                return IdemLookup::Conflict;
            }
            if entry.inflight {
                return IdemLookup::InFlight;
            }
            // Exclusive: a second retry waits as in-flight instead of running the missing mutate twice.
            let claim = self.ticket();
            entry.inflight = true;
            entry.claim = claim.0;
            entry.expires = Instant::now() + ttl;
            return IdemLookup::Replay(claim, entry.returns.clone());
        }
        let bytes = key.hash.len();
        if store.entries.len() >= store.max_entries
            || store.bytes.saturating_add(bytes) > store.max_bytes
        {
            return IdemLookup::Unavailable;
        }
        let claim = self.ticket();
        store.bytes = store.bytes.saturating_add(bytes);
        let expires = Instant::now() + store.ttl;
        store.entries.insert(
            map_key,
            Entry {
                hash: key.hash.clone(),
                returns: HashMap::new(),
                inflight: true,
                claim: claim.0,
                expires,
                bytes,
            },
        );
        IdemLookup::Miss(claim)
    }

    fn commit(&self, key: &IdemKey, claim: Claim, returns: HashMap<String, Output>) -> bool {
        self.settle(key, claim, returns, false)
    }

    fn merge(&self, key: &IdemKey, claim: Claim, returns: HashMap<String, Output>) -> bool {
        self.settle(key, claim, returns, true)
    }

    fn abort(&self, key: &IdemKey, claim: Claim) {
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let map_key = (key.caller.clone(), key.token.clone());
        let Some(entry) = store.entries.get(&map_key) else {
            return;
        };
        if entry.claim != claim.0 || !entry.inflight {
            return;
        }
        if let Some(entry) = store.entries.remove(&map_key) {
            store.bytes = store.bytes.saturating_sub(entry.bytes);
        }
    }

    fn release(&self, key: &IdemKey, claim: Claim) {
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let map_key = (key.caller.clone(), key.token.clone());
        let Some(entry) = store.entries.get_mut(&map_key) else {
            return;
        };
        if entry.claim != claim.0 {
            return;
        }
        entry.inflight = false;
    }
}

impl MemoryIdempotency {
    fn settle(
        &self,
        key: &IdemKey,
        claim: Claim,
        returns: HashMap<String, Output>,
        merge: bool,
    ) -> bool {
        let mut store = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let map_key = (key.caller.clone(), key.token.clone());
        let Some(existing) = store.entries.get(&map_key) else {
            return false;
        };
        if existing.claim != claim.0 || existing.hash != key.hash {
            return false;
        }
        let mut next = if merge {
            existing.returns.clone()
        } else {
            HashMap::new()
        };
        let added = returns.len();
        for (id, value) in returns {
            next.insert(id, value);
        }
        let bytes = key.hash.len().saturating_add(added.saturating_mul(64));
        if bytes > store.max_bytes {
            return false;
        }
        let without = store.bytes.saturating_sub(existing.bytes);
        if without.saturating_add(bytes) > store.max_bytes {
            return false;
        }
        let expires = Instant::now() + store.ttl;
        let Some(entry) = store.entries.get_mut(&map_key) else {
            return false;
        };
        entry.returns = next;
        entry.inflight = false;
        entry.expires = expires;
        entry.bytes = bytes;
        store.bytes = without.saturating_add(bytes);
        true
    }
}

impl Store {
    fn sweep(&mut self) {
        let now = Instant::now();
        let expired = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.expires <= now)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in expired {
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_claim_is_exclusive_and_a_stale_abort_does_not_clear_it() {
        let store = MemoryIdempotency::with_ttl(Duration::from_secs(60));
        let key = IdemKey::new("ada", "k", "hash");
        let IdemLookup::Miss(first) = store.claim(&key) else {
            panic!("miss");
        };
        assert!(store.commit(&key, first, HashMap::new()));
        let IdemLookup::Replay(second, _) = store.claim(&key) else {
            panic!("replay");
        };
        assert!(matches!(store.claim(&key), IdemLookup::InFlight));
        store.abort(&key, first);
        assert!(matches!(store.claim(&key), IdemLookup::InFlight));
        store.release(&key, second);
        assert!(matches!(store.claim(&key), IdemLookup::Replay(_, _)));
    }
}
