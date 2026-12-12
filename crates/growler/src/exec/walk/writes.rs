//! A keyed call owns the claim and all write records until settlement or drop.

use super::{Ended, Target, Walk};
use crate::exec::{
    idempotency::{effect_id, Claim, NotStored, Returns},
    Error, ErrorCode, Output,
};
use crate::wire::Mode;
use std::sync::{Arc, Mutex};

/// The `@mutate` calls of a keyed call, by the id each is stored under.
pub(in crate::exec) struct Writes {
    claim: Option<Claim>,
    /// What earlier runs of the key stored. A call that is found here does not run.
    replay: Returns,
    /// Returns of `@mutate` calls that succeeded in this run, and the mark of
    /// one that is running or did not return. Shared with the guard that
    /// settles the idempotency key when the call future drops.
    stored: Stored,
}

impl Writes {
    pub(in crate::exec) fn new(claim: Claim, replay: Returns) -> Self {
        Self {
            claim: Some(claim),
            replay,
            stored: Stored::default(),
        }
    }

    pub(super) fn settle(&mut self) -> Result<(), NotStored> {
        if let Some(claim) = self.claim.take() {
            let returns = std::mem::take(&mut *lock(&self.stored));
            claim.settle(returns)?;
        }
        Ok(())
    }
}

impl Drop for Writes {
    fn drop(&mut self) {
        // The caller disconnected. Keep completed and interrupted writes alike.
        let _ = self.settle();
    }
}

type Stored = Arc<Mutex<Returns>>;

fn lock(stored: &Stored) -> std::sync::MutexGuard<'_, Returns> {
    stored.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// What the idempotency key of the call means for one member.
pub(super) enum Write {
    /// Not a `@mutate` member of a keyed call. It runs like a read.
    Plain,
    /// An earlier run of the key stored this return. The member does not run.
    Replayed(Output),
    /// A `@mutate` member that has to run.
    Fresh(Effect),
}

/// One keyed `@mutate` call: the id its return is stored under, and where.
pub(super) struct Effect {
    id: String,
    stored: Stored,
}

impl Effect {
    /// File the call as running, before it runs. If the call is cut off, or
    /// the whole call future is dropped, this mark is what the store keeps,
    /// and a retry answers the slot with it instead of running the write a
    /// second time.
    pub(super) fn begin(self) -> Running {
        let mut stored = lock(&self.stored);
        // The same parent key can occur more than once under one list.
        let marked = !stored.contains_key(&self.id);
        if marked {
            stored.insert(self.id.clone(), Output::Error(unfinished()));
        }
        drop(stored);
        Running {
            effect: self,
            marked,
        }
    }
}

/// A keyed `@mutate` call that is running.
pub(super) struct Running {
    effect: Effect,
    /// True when this call placed the mark of the effect.
    marked: bool,
}

impl Running {
    /// File how the call ended. A return of `Ok` has happened: it is kept for
    /// a retry. A return of `Err` left nothing behind, so the mark goes and a
    /// retry runs the call again. A call that did not return keeps its mark:
    /// nobody knows what it did.
    pub(super) fn settle(self, ended: &Ended) {
        let mut stored = lock(&self.effect.stored);
        match ended {
            Ended::Returned(Ok(value)) => {
                stored.insert(self.effect.id, value.clone());
            }
            Ended::Returned(Err(_)) if self.marked => {
                stored.remove(&self.effect.id);
            }
            Ended::Returned(Err(_)) => {}
            Ended::Cut(_) => {
                // An earlier item of a short batch may have removed the mark.
                stored
                    .entry(self.effect.id)
                    .or_insert_with(|| Output::Error(unfinished()));
            }
        }
    }
}

/// What the store keeps for a keyed `@mutate` call that did not return. A
/// retry is answered with it, so the write does not run a second time.
fn unfinished() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "this write did not finish and its outcome is not known; it does not run again under this key",
    )
}

impl<R, A> Walk<'_, R, A> {
    /// What the idempotency key of the call means for this member. `Err` for
    /// a write whose parent has no `@key`: its return could not be told from
    /// that of the same write on another parent.
    pub(super) fn write(&self, target: &Target<'_>) -> Result<Write, Error> {
        let field = target.field;
        let Mode::Unary { key: Some(writes) } = &self.setup.mode else {
            return Ok(Write::Plain);
        };
        let Some(write) = &field.write else {
            return Ok(Write::Plain);
        };
        let name = field.declared.name().as_str();
        let Some(id) = effect_id(&target.anchor.parent, name, write) else {
            let message = "mutate parent has no key";
            return Err(Error::new(ErrorCode::Conflict, message));
        };
        Ok(match writes.replay.get(&id) {
            Some(stored) => Write::Replayed(stored.clone()),
            None => Write::Fresh(Effect {
                id,
                stored: Arc::clone(&writes.stored),
            }),
        })
    }
}
