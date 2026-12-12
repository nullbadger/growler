use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::wire::{selection, ErrorCode, Mode, Response, Value};

use crate::exec::{
    auth::Authorize,
    call::Budget,
    idempotency::{self, fingerprint, Lookup},
    walk::{Outcome, Setup, Walk, Writes},
    Caller, Identity, Resolve,
};

/// The execution settings of one engine.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// One deadline for the whole call. It does not stack per resolver.
    pub deadline: Duration,
    /// Resolver invocations charged per unary call and per live snapshot.
    pub max_invocations: u32,
    /// Let requests without a caller run, under the caller id `anonymous`. Off by default.
    pub allow_anonymous: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(5),
            max_invocations: 1000,
            allow_anonymous: false,
        }
    }
}

/// Runs checked selections against a resolver, an authorizer, and an idempotency store.
///
/// An engine is cheap to build: make one per call. It has no schema of its
/// own. A checked selection carries the schema it was planned against, and
/// that is the schema the engine runs.
pub struct Engine<R, A, I> {
    resolver: R,
    authorizer: A,
    idempotency: I,
    config: Config,
    topics: Vec<Vec<u8>>,
}

impl<R, A, I> Engine<R, A, I>
where
    R: Resolve,
    A: Authorize,
    I: idempotency::Store,
{
    /// An engine for one call, or for the snapshots of one live call.
    pub fn new(resolver: R, authorizer: A, idempotency: I, config: Config) -> Self {
        Self {
            resolver,
            authorizer,
            idempotency,
            config,
            topics: Vec::new(),
        }
    }

    /// Topics the last live execution watched.
    pub fn topics(&self) -> &[Vec<u8>] {
        &self.topics
    }

    /// Run a checked selection. Nothing that the checker did not plan is executed.
    ///
    /// A unary call that has started always answers with data. When the
    /// deadline, the invocation cap, or the scan budget stops it, the slots
    /// that did not run are `$error` and the status is `partial`. When the
    /// response passes the byte limit, `data.$root` is `$error` / `too_large`.
    /// A write that already happened is never hidden behind an envelope
    /// failure. A live snapshot that stops is an envelope failure and ends
    /// the stream.
    pub async fn execute(
        &mut self,
        checked: &selection::Checked,
        identity: &Identity,
        budget: &Arc<Budget>,
    ) -> Response {
        let id = checked.id();
        self.topics.clear();
        let caller = match identity {
            Identity::Caller(caller) => caller.clone(),
            Identity::Anonymous if self.config.allow_anonymous => Caller::anonymous(),
            Identity::Anonymous => {
                return Response::failure(id, ErrorCode::Unauthorized, "missing caller");
            }
        };
        let mode = match checked.mode() {
            Mode::Live => Mode::Live,
            Mode::Unary { key: None } => Mode::Unary { key: None },
            Mode::Unary { key: Some(_) } if caller.is_anonymous() => {
                return Response::failure(
                    id,
                    ErrorCode::BadRequest,
                    "anonymous cannot set idempotency",
                );
            }
            Mode::Unary { key: Some(keyed) } => match self.idempotency.claim(
                &idempotency::Key::new(caller.id(), &keyed.key, fingerprint(&keyed.selection)),
            ) {
                Lookup::Conflict => {
                    return Response::failure(id, ErrorCode::Conflict, "idempotency key");
                }
                Lookup::InFlight => {
                    return Response::failure(id, ErrorCode::Conflict, "idempotency in flight");
                }
                Lookup::Unavailable => {
                    let message = "idempotency store is full";
                    return Response::failure(id, ErrorCode::Unavailable, message);
                }
                Lookup::Claimed { claim, returns } => Mode::Unary {
                    key: Some(Writes::new(claim, returns)),
                },
            },
        };
        let walk = Walk::new(Setup {
            schema: checked.schema(),
            resolver: &mut self.resolver,
            authorizer: &self.authorizer,
            caller: &caller,
            mode,
            deadline: Instant::now().checked_add(self.config.deadline),
            max_invocations: self.config.max_invocations,
            budget: Arc::clone(budget),
        });
        let (value, stopped, errors, topics) = match walk.run(checked.root()).await {
            Err(_) => {
                return Response::failure(
                    id,
                    ErrorCode::Unavailable,
                    "idempotency record was not stored",
                )
            }
            Ok(Outcome::Built {
                value,
                stopped,
                errors,
                topics,
            }) => (value, stopped, errors, topics),
            Ok(Outcome::Oversize) if checked.is_live() => {
                return Response::failure(id, ErrorCode::TooLarge, "response is too large");
            }
            Ok(Outcome::Oversize) => return Response::too_large(id),
        };
        self.topics = topics;
        if checked.is_live() {
            if let Some(error) = stopped {
                return Response::failure(id, error.code(), error.message());
            }
            if self.topics.is_empty() {
                return Response::failure(id, ErrorCode::Internal, "live request did not watch");
            }
        }
        let data = Value::Map(vec![("$root".into(), value)]);
        if errors {
            Response::partial(id, data)
        } else {
            Response::ok(id, data)
        }
    }
}
