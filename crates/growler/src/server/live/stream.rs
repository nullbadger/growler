//! Admission, subscriptions and termination of a live execution.

use super::{Frames, Mailbox};
use crate::exec::{
    guarded,
    live::{Notify, Wait, Waiter},
    Budget, Identity, ANONYMOUS,
};
use crate::server::{log, App, Authenticate, Execute};
use crate::wire::{selection, ErrorCode, Response, Status};
use std::{sync::Arc, time::Instant};

/// Bytes `seq` adds to a live item: the key and the largest integer.
const SEQ: usize = 13;

impl<E, A, N> App<E, A, N>
where
    E: Execute,
    A: Authenticate + 'static,
    N: Notify + 'static,
{
    /// Open a live call without HTTP, for a test or another transport.
    ///
    /// `checked` comes from [`selection::Checker`] over [`App::schema`]. Must be
    /// called inside a Tokio runtime. On refusal the envelope failure is
    /// returned instead.
    pub fn live(
        self: &Arc<Self>,
        identity: Identity,
        checked: selection::Checked,
    ) -> Result<Frames, Response> {
        let refuse = |code, message: &str| Err(Response::failure(checked.id(), code, message));
        if !checked.is_live() {
            return refuse(ErrorCode::BadRequest, "not a live request");
        }
        if self.stop.is_stopped() {
            return refuse(ErrorCode::Unavailable, "server is stopping");
        }
        let caller = identity.caller().map_or(ANONYMOUS, |caller| caller.id());
        let Some(lease) = self.posts.lease(caller, &self.live_limits) else {
            return refuse(ErrorCode::RateLimited, "too many live posts");
        };
        let mailbox = Mailbox::new(checked.id());
        let budget = Budget::new(self.execute.config().max_invocations);
        let frames = Frames::new(Arc::clone(&mailbox), Arc::clone(&budget));
        let app = Arc::clone(self);
        tokio::spawn(async move {
            let _lease = lease;
            let run = app.stream(&identity, &checked, &mailbox, &budget);
            if guarded(run).await.is_err() {
                mailbox.finish(Some(Response::failure(
                    checked.id(),
                    ErrorCode::Internal,
                    "internal",
                )));
            }
            mailbox.finish(None);
        });
        Ok(frames)
    }

    /// Execute snapshots until the client leaves, the server stops, or a snapshot fails.
    async fn stream(
        &self,
        identity: &Identity,
        checked: &selection::Checked,
        mailbox: &Mailbox,
        budget: &Arc<Budget>,
    ) {
        let config = self.execute.config();
        let caller = identity.caller().map(|caller| caller.id());
        let limit = self.limits().response_bytes;
        let id = checked.id();
        let mut watching: Option<Watching> = None;
        loop {
            // Let the transport take the last snapshot before the next one is made.
            tokio::task::yield_now().await;
            if mailbox.is_gone() {
                return;
            }
            if self.stop.is_stopped() {
                mailbox.finish(Some(stopping(id)));
                return;
            }
            let before = self.notifier.generation();
            let started = Instant::now();
            let snapshot = budget.fresh();
            let (response, mut topics) = match self.run(checked, identity, &snapshot, config).await
            {
                Ok(pair) => pair,
                Err(failure) => (failure, Vec::new()),
            };
            // The engine weighs what it builds. This holds any other executor to the same limit.
            let oversized = response.status() != Status::Error
                && response.encoded_len().saturating_add(SEQ) > limit;
            let response = if oversized {
                Response::failure(id, ErrorCode::TooLarge, "response is too large")
            } else {
                response
            };
            log::report(&self.log, &response, caller, started.elapsed(), true);
            if response.status() == Status::Error {
                mailbox.finish(Some(response));
                return;
            }
            if !mailbox.push(response) {
                return;
            }
            if topics.is_empty() {
                let unwatched =
                    Response::failure(id, ErrorCode::Internal, "live request did not watch");
                mailbox.finish(Some(unwatched));
                return;
            }
            topics.sort();
            topics.dedup();
            let watching = match &mut watching {
                Some(watching) if watching.topics == topics => watching,
                stale => {
                    // These topics had no subscription while the snapshot ran.
                    // A notify for one of them is only visible in the counter
                    // of the whole bus, so any notify runs the snapshot again.
                    // ponytail: at most one extra snapshot per change of
                    // topics; a per-topic counter in the bus would remove it.
                    let subscription = self.notifier.open(&topics);
                    let fresh = stale.insert(Watching {
                        topics,
                        subscription,
                    });
                    if self.notifier.generation() != before {
                        continue;
                    }
                    fresh
                }
            };
            if !self.wait(&mut watching.subscription, mailbox, id).await {
                return;
            }
        }
    }

    /// Wait for a notify. False when the stream is over.
    async fn wait(&self, subscription: &mut Box<dyn Waiter>, mailbox: &Mailbox, id: &str) -> bool {
        loop {
            tokio::select! {
                biased;
                () = mailbox.gone() => return false,
                () = self.stop.stopped() => {
                    mailbox.finish(Some(stopping(id)));
                    return false;
                }
                woke = subscription.wait(self.live_limits.ping) => match woke {
                    Wait::Notify => return true,
                    Wait::Closed => {
                        let closed =
                            Response::failure(id, ErrorCode::Unavailable, "notifier closed");
                        mailbox.finish(Some(closed));
                        return false;
                    }
                    Wait::Timeout => mailbox.ping(),
                },
            }
        }
    }
}

/// The topics of the last snapshot of a live call, and the subscription to
/// them. It stays open while the next snapshot executes: a notify for one of
/// these topics is kept, and a notify for any other topic does nothing.
struct Watching {
    topics: Vec<Vec<u8>>,
    subscription: Box<dyn Waiter>,
}

fn stopping(id: &str) -> Response {
    Response::failure(id, ErrorCode::Unavailable, "server is stopping")
}
