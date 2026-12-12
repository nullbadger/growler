use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{Claim, Key, Lookup, NotStored, Returns, Store};

const DEFAULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_MAX_ENTRIES: usize = 4_096;
const DEFAULT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// In-memory records for one process.
///
/// A full store does not refuse writes. It forgets the oldest completed key.
/// A caller that holds more than its share, half of the entries or half of the
/// bytes, gives up its own oldest keys first, and a record that does not fit
/// that share is not stored. So one caller cannot push out the keys of the
/// others. A forgotten key is a miss, like an expired one.
#[derive(Clone)]
pub struct Memory {
    records: Arc<Mutex<Records>>,
}

struct Records {
    entries: HashMap<Place, Entry>,
    ttl: Duration,
    max_entries: usize,
    max_bytes: usize,
    bytes: usize,
    /// Counts claims. It is the id of a claim and the age of an entry.
    tick: u64,
}

/// Caller id and token.
type Place = (String, String);

struct Entry {
    hash: String,
    returns: Returns,
    phase: Phase,
    refreshed: Instant,
    bytes: usize,
    used: u64,
}

enum Phase {
    /// A call holds the key, under the claim with this id.
    InFlight(u64),
    /// No call holds the key.
    Settled,
}

impl Default for Memory {
    fn default() -> Self {
        Self::with_ttl(DEFAULT_TTL)
    }
}

impl Memory {
    /// The default limits, with keys that live for `ttl`.
    pub fn with_ttl(ttl: Duration) -> Self {
        Self::with_limits(ttl, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_BYTES)
    }

    /// `max_bytes` bounds the stored return records, measured, not estimated.
    /// One caller may hold half of `max_entries` and half of `max_bytes`
    /// before its own oldest key is forgotten.
    pub fn with_limits(ttl: Duration, max_entries: usize, max_bytes: usize) -> Self {
        Self {
            records: Arc::new(Mutex::new(Records {
                entries: HashMap::new(),
                ttl,
                max_entries,
                max_bytes,
                bytes: 0,
                tick: 0,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Records> {
        self.records
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl Store for Memory {
    fn claim(&self, key: &Key) -> Lookup {
        let mut records = self.lock();
        let now = Instant::now();
        records.sweep(now);
        let Some(tick) = records.tick.checked_add(1) else {
            return Lookup::Unavailable;
        };
        records.tick = tick;
        let place = (key.caller.clone(), key.token.clone());
        let returns = if let Some(entry) = records.entries.get_mut(&place) {
            if entry.hash != key.hash {
                return Lookup::Conflict;
            }
            if matches!(entry.phase, Phase::InFlight(_)) {
                return Lookup::InFlight;
            }
            // Exclusive: a second retry is in flight, instead of running a
            // write the first retry is about to run.
            entry.phase = Phase::InFlight(tick);
            entry.refreshed = now;
            entry.used = tick;
            entry.returns.clone()
        } else {
            let bytes = key.len();
            if !records.make_room(&key.caller, true, bytes) {
                return Lookup::Unavailable;
            }
            records.bytes += bytes;
            records.entries.insert(
                place.clone(),
                Entry {
                    hash: key.hash.clone(),
                    returns: Returns::new(),
                    phase: Phase::InFlight(tick),
                    refreshed: now,
                    bytes,
                    used: tick,
                },
            );
            Returns::new()
        };
        let store = self.clone();
        Lookup::Claimed {
            claim: Claim::new(move |returns| store.lock().settle(place, tick, returns)),
            returns,
        }
    }
}

impl Records {
    fn settle(&mut self, place: Place, tick: u64, returns: Returns) -> Result<(), NotStored> {
        let held = self
            .entries
            .get_mut(&place)
            .filter(|entry| matches!(entry.phase, Phase::InFlight(id) if id == tick));
        let Some(entry) = held else {
            // The key expired, or another claim holds it. There is nothing to release.
            return if returns.is_empty() {
                Ok(())
            } else {
                Err(NotStored)
            };
        };
        if returns.is_empty() {
            if entry.returns.is_empty() {
                self.remove(&place);
            } else {
                entry.phase = Phase::Settled;
            }
            return Ok(());
        }
        let before = entry.bytes;
        let mut next = entry.returns.clone();
        next.extend(returns);
        let bytes = place.0.len()
            + place.1.len()
            + entry.hash.len()
            + next
                .iter()
                .map(|(id, value)| id.len() + value.encoded_len())
                .sum::<usize>();
        // This entry is in flight, so making room never removes it.
        if !self.make_room(&place.0, false, bytes.saturating_sub(before)) {
            return Err(NotStored);
        }
        self.bytes = self.bytes - before + bytes;
        let entry = self.entries.get_mut(&place).ok_or(NotStored)?;
        entry.returns = next;
        entry.phase = Phase::Settled;
        entry.refreshed = Instant::now();
        entry.bytes = bytes;
        Ok(())
    }

    fn sweep(&mut self, now: Instant) {
        let expired = self
            .entries
            .iter()
            .filter(|(_, entry)| now.saturating_duration_since(entry.refreshed) >= self.ttl)
            .map(|(place, _)| place.clone())
            .collect::<Vec<_>>();
        for place in expired {
            self.remove(&place);
        }
    }

    fn remove(&mut self, place: &Place) {
        if let Some(entry) = self.entries.remove(place) {
            self.bytes = self.bytes.saturating_sub(entry.bytes);
        }
    }

    /// Room for `bytes` more of `caller`, and for one more of its keys when
    /// `key` is set. The caller gives up its own oldest keys while it is over
    /// its share. False when what would have to go is in flight.
    fn make_room(&mut self, caller: &str, key: bool, bytes: usize) -> bool {
        let entries = usize::from(key);
        while self.over_share(caller, entries, bytes) {
            if !self.evict(Some(caller)) {
                return false;
            }
        }
        while self.entries.len() + entries > self.max_entries
            || self.bytes.saturating_add(bytes) > self.max_bytes
        {
            if !self.evict(None) {
                return false;
            }
        }
        true
    }

    /// True when `entries` more keys and `bytes` more bytes put `caller` over
    /// half of the store.
    fn over_share(&self, caller: &str, entries: usize, bytes: usize) -> bool {
        let own = || {
            self.entries
                .iter()
                .filter(|((owner, _), _)| owner == caller)
        };
        let held = own().map(|(_, entry)| entry.bytes).sum::<usize>();
        own().count() + entries > (self.max_entries / 2).max(1)
            || held.saturating_add(bytes) > self.max_bytes / 2
    }

    /// Forget the completed key that was used longest ago.
    // ponytail: a scan of every entry per eviction. Fine for thousands of
    // keys; an index ordered by use if the store is ever sized for millions.
    fn evict(&mut self, caller: Option<&str>) -> bool {
        let oldest = self
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry.phase, Phase::Settled))
            .filter(|((owner, _), _)| caller.is_none_or(|caller| owner == caller))
            .min_by_key(|(_, entry)| entry.used)
            .map(|(place, _)| place.clone());
        match oldest {
            Some(place) => {
                self.remove(&place);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Output;
    use crate::wire::Value;

    fn claimed(store: &Memory, key: &Key) -> (Claim, HashMap<String, Output>) {
        match store.claim(key) {
            Lookup::Claimed { claim, returns } => (claim, returns),
            other => panic!("not claimed: {other:?}"),
        }
    }

    fn one(text: &str) -> HashMap<String, Output> {
        HashMap::from([(
            "root:add:".to_owned(),
            Output::Scalar(Value::Text(text.to_owned())),
        )])
    }

    /// Run a first call of `token` that stores a return of `size` bytes of text.
    fn write(store: &Memory, caller: &str, token: &str, size: usize) -> Result<(), NotStored> {
        let key = Key::new(caller, token, "hash");
        let (claim, _) = claimed(store, &key);
        claim.settle(one(&"x".repeat(size)))
    }

    /// True when the store answers a retry of `token` with a stored return.
    fn remembers(store: &Memory, caller: &str, token: &str) -> bool {
        let key = Key::new(caller, token, "hash");
        let (claim, returns) = claimed(store, &key);
        claim.settle(Returns::new()).unwrap();
        !returns.is_empty()
    }

    #[test]
    fn a_claim_is_exclusive_and_a_stale_one_settles_nothing() {
        let store = Memory::with_ttl(Duration::from_secs(60));
        let key = Key::new("ada", "k", "hash");
        let (first, returns) = claimed(&store, &key);
        assert!(returns.is_empty());
        assert!(matches!(store.claim(&key), Lookup::InFlight));
        assert_eq!(first.settle(one("a")), Ok(()));
        // The retry holds the key now, with what the first run stored.
        let (second, returns) = claimed(&store, &key);
        assert_eq!(returns, one("a"));
        assert!(matches!(store.claim(&key), Lookup::InFlight));
        // Sweep at the exact TTL boundary. The expired holder cannot overwrite
        // or release a later hold on the same key, even with the same hash.
        let refreshed = store.lock().entries.values().next().unwrap().refreshed;
        store.lock().sweep(refreshed + Duration::from_secs(59));
        assert!(matches!(store.claim(&key), Lookup::InFlight));
        store.lock().sweep(refreshed + Duration::from_secs(60));
        let (third, returns) = claimed(&store, &key);
        assert!(returns.is_empty());
        assert_eq!(second.settle(one("b")), Err(NotStored));
        assert!(matches!(store.claim(&key), Lookup::InFlight));
        assert_eq!(third.settle(one("c")), Ok(()));
        let (_, returns) = claimed(&store, &key);
        assert_eq!(returns, one("c"));
    }

    #[test]
    fn a_key_whose_writes_did_not_return_is_forgotten() {
        let store = Memory::with_ttl(Duration::from_secs(60));
        let key = Key::new("ada", "k", "hash");
        let (claim, _) = claimed(&store, &key);
        assert_eq!(claim.settle(Returns::new()), Ok(()));
        // Nothing is kept, so the same token may come with another selection.
        let other = Key::new("ada", "k", "another hash");
        assert!(matches!(store.claim(&other), Lookup::Claimed { .. }));
        assert!(matches!(store.claim(&key), Lookup::Conflict));
    }

    #[test]
    fn a_retry_adds_to_what_the_key_holds() {
        let store = Memory::with_ttl(Duration::from_secs(60));
        let key = Key::new("ada", "k", "hash");
        let (claim, _) = claimed(&store, &key);
        claim.settle(one("first")).unwrap();
        let (claim, _) = claimed(&store, &key);
        let later = HashMap::from([("root:sub:".to_owned(), Output::Null)]);
        claim.settle(later).unwrap();
        let (_, returns) = claimed(&store, &key);
        assert_eq!(returns.len(), 2);
        assert_eq!(returns["root:add:"], one("first")["root:add:"]);
    }

    #[test]
    fn a_full_store_forgets_the_oldest_key_instead_of_refusing() {
        let store = Memory::with_limits(Duration::from_secs(60), 4, 1 << 20);
        for index in 0..32 {
            assert_eq!(write(&store, "ada", &format!("k{index}"), 1), Ok(()));
        }
        assert!(remembers(&store, "ada", "k31"));
        assert!(!remembers(&store, "ada", "k0"));
    }

    #[test]
    fn one_caller_cannot_push_out_another_callers_keys() {
        let store = Memory::with_limits(Duration::from_secs(60), 8, 1 << 20);
        write(&store, "grace", "payment", 1).unwrap();
        for index in 0..64 {
            assert_eq!(write(&store, "mallory", &format!("k{index}"), 1), Ok(()));
        }
        assert!(remembers(&store, "grace", "payment"));
    }

    /// The share is also one of bytes: many entries are allowed here, and
    /// what fills the store is the size of the records.
    #[test]
    fn one_caller_cannot_push_out_another_callers_keys_with_large_records() {
        let store = Memory::with_limits(Duration::from_secs(60), 1024, 4096);
        write(&store, "grace", "payment", 16).unwrap();
        for index in 0..64 {
            assert_eq!(write(&store, "mallory", &format!("k{index}"), 512), Ok(()));
        }
        assert!(remembers(&store, "grace", "payment"));
        // Mallory keeps her newest keys, and has given up her oldest.
        assert!(remembers(&store, "mallory", "k63"));
        assert!(!remembers(&store, "mallory", "k0"));
        let records = store.lock();
        let held = |caller: &str| {
            records
                .entries
                .iter()
                .filter(|((owner, _), _)| owner == caller)
                .map(|(_, entry)| entry.bytes)
                .sum::<usize>()
        };
        assert!(held("mallory") <= 2048, "{}", held("mallory"));
        assert_eq!(records.bytes, held("mallory") + held("grace"));
    }

    #[test]
    fn a_record_over_the_share_of_its_caller_is_not_stored() {
        let store = Memory::with_limits(Duration::from_secs(60), 1024, 4096);
        write(&store, "grace", "payment", 16).unwrap();
        // 3000 bytes fit the store and not half of it.
        assert_eq!(write(&store, "mallory", "big", 3000), Err(NotStored));
        assert!(remembers(&store, "grace", "payment"));
        // The key stays in flight: a retry does not run the write again.
        let big = Key::new("mallory", "big", "hash");
        assert!(matches!(store.claim(&big), Lookup::InFlight));
    }

    #[test]
    fn in_flight_keys_are_never_forgotten() {
        // Four entries: one caller may hold two.
        let store = Memory::with_limits(Duration::from_secs(60), 4, 1 << 20);
        let first = Key::new("ada", "a", "hash");
        let second = Key::new("ada", "b", "hash");
        assert!(matches!(store.claim(&first), Lookup::Claimed { .. }));
        assert!(matches!(store.claim(&second), Lookup::Claimed { .. }));
        let third = Key::new("ada", "c", "hash");
        assert!(matches!(store.claim(&third), Lookup::Unavailable));
        assert!(matches!(store.claim(&first), Lookup::InFlight));
    }

    #[test]
    fn the_byte_limit_counts_the_stored_record() {
        let store = Memory::with_limits(Duration::from_secs(60), 16, 256);
        assert_eq!(write(&store, "ada", "big", 1024), Err(NotStored));
        assert_eq!(write(&store, "ada", "small", 16), Ok(()));
        assert!(store.lock().bytes <= 256);
    }

    /// Random claims and settles from several callers. After every step the
    /// store is within its limits, counts what it holds, no caller is over
    /// its share, and every claim that is still open holds its key.
    #[test]
    fn the_store_stays_within_its_limits_whatever_is_claimed_and_settled() {
        let store = Memory::with_limits(Duration::from_secs(60), 16, 2048);
        let callers = ["ada", "bob", "eve"];
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound as u64) as usize
        };
        let mut open: Vec<(Key, Claim)> = Vec::new();
        let (mut claimed, mut kept, mut lost, mut full) = (0, 0, 0, 0);
        for _ in 0..6000 {
            if next(3) < 2 {
                let key = Key::new(callers[next(3)], format!("k{}", next(24)), "hash");
                match store.claim(&key) {
                    Lookup::Claimed { claim, .. } => {
                        claimed += 1;
                        open.push((key, claim));
                    }
                    Lookup::Unavailable => full += 1,
                    Lookup::InFlight => {}
                    Lookup::Conflict => panic!("one hash is in use"),
                }
            } else if !open.is_empty() {
                let (_, claim) = open.swap_remove(next(open.len()));
                let returns = match next(4) {
                    0 => HashMap::new(),
                    _ => one(&"x".repeat(next(700))),
                };
                match claim.settle(returns) {
                    Ok(()) => kept += 1,
                    Err(NotStored) => lost += 1,
                }
            }
            let records = store.lock();
            let held = records
                .entries
                .values()
                .map(|entry| entry.bytes)
                .sum::<usize>();
            assert_eq!(records.bytes, held);
            assert!(records.bytes <= records.max_bytes);
            assert!(records.entries.len() <= records.max_entries);
            for caller in callers {
                let own = records
                    .entries
                    .iter()
                    .filter(|((owner, _), _)| owner == caller)
                    .map(|(_, entry)| entry.bytes)
                    .collect::<Vec<_>>();
                assert!(own.len() <= 8, "{caller} holds {} keys", own.len());
                assert!(own.iter().sum::<usize>() <= 1024, "{caller} holds {own:?}");
            }
            for (key, _) in &open {
                let place = (key.caller.clone(), key.token.clone());
                let phase = records.entries.get(&place).map(|entry| &entry.phase);
                assert!(
                    matches!(phase, Some(Phase::InFlight(_))),
                    "an open claim lost its key"
                );
            }
        }
        // Every outcome was reached, so the limits above were under pressure.
        assert!(claimed > 500 && kept > 500 && lost > 0 && full > 0);
    }

    #[test]
    fn an_expired_key_is_a_miss() {
        let store = Memory::with_ttl(Duration::from_secs(60));
        write(&store, "ada", "k", 1).unwrap();
        let refreshed = store.lock().entries.values().next().unwrap().refreshed;
        store.lock().sweep(refreshed + Duration::from_secs(59));
        assert_ne!(store.lock().bytes, 0);
        store.lock().sweep(refreshed + Duration::from_secs(60));
        assert_eq!(store.lock().bytes, 0);
        assert!(!remembers(&store, "ada", "k"));
    }
}
