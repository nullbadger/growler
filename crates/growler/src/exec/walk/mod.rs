//! Runs a checked plan.
//!
//! Every selected key is a job. A job has a slot in the response before it
//! runs, so result order is selection order. A job either resolves (it calls
//! the application), or its value came with the parent record, or it is
//! refused. All three go through the same wave: refusal first, then the
//! authorizer, then the value. There is no second path that renders a member
//! without asking the authorizer.
//!
//! The response is weighed while it is built. When it passes the response
//! byte limit the walk ends and none of the data is kept.

mod bind;
mod writes;

pub(super) use writes::Writes;
use writes::{Effect, Running, Write};

use std::{future::Future, sync::Arc, time::Instant};

use crate::schema::Schema;
use crate::wire::{
    head_len,
    selection::plan::{self, Planned, Refused},
    text_len, ErrorCode, Mode, Value,
};

use crate::exec::{
    auth::Authorize,
    call::{Budget, CallParts, FieldCall, Output, Parent},
    error::Error,
    guarded,
    idempotency::NotStored,
    Caller, Resolve,
};

pub(crate) struct Setup<'a, R, A> {
    pub schema: &'a Schema,
    pub resolver: &'a mut R,
    pub authorizer: &'a A,
    pub caller: &'a Caller,
    pub mode: Mode<Writes>,
    pub deadline: Option<Instant>,
    pub max_invocations: u32,
    pub budget: Arc<Budget>,
}

/// Room for the envelope around `$root`: version, id, status, seq, and the map heads.
const ENVELOPE: usize = 128;

/// Why resolvers stopped being called.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Halt {
    Deadline,
    Cancelled,
    Invocations,
    Scans,
    /// The response passed the byte limit. None of its data is kept.
    Oversize,
}

impl Halt {
    fn error(self) -> Error {
        let (code, message) = match self {
            Self::Deadline => (ErrorCode::Timeout, "deadline"),
            Self::Cancelled => (ErrorCode::Unavailable, "cancelled"),
            Self::Invocations => (ErrorCode::TooLarge, "resolver invocation cap"),
            Self::Scans => (ErrorCode::TooLarge, "scan budget"),
            Self::Oversize => (ErrorCode::TooLarge, "response is too large"),
        };
        Error::new(code, message)
    }
}

pub(crate) enum Outcome {
    /// The response passed the byte limit. None of its data is kept.
    Oversize,
    Built {
        value: Value,
        /// Why resolvers stopped being called, if they did. The slots that
        /// did not run hold this error.
        stopped: Option<Error>,
        /// At least one slot is `$error`.
        errors: bool,
        topics: Vec<Vec<u8>>,
    },
}

pub(crate) struct Walk<'a, R, A> {
    setup: Setup<'a, R, A>,
    invocations: u32,
    halt: Option<Halt>,
    errors: bool,
    /// Bytes of the response so far.
    weight: usize,
    topics: Vec<Vec<u8>>,
    frames: Vec<Frame>,
    queue: Vec<Job<'a>>,
}

struct Job<'a> {
    planned: &'a Planned,
    frame: usize,
    anchor: Anchor,
    source: Source,
}

/// The object a job hangs off.
#[derive(Clone)]
struct Anchor {
    parent: Parent,
    /// The record of that object, for resolvers that rebuild `self` from it.
    record: Option<Arc<Output>>,
}

/// Where the value of a job comes from.
enum Source {
    /// The parent record holds it. Shared, because several keys may select one member.
    Held(Arc<Output>),
    /// A member that a value which is already here does not hold. It is null.
    Missing,
    /// The parent has no key. There is nothing to call a resolver on.
    Unaddressable,
    /// The application resolves it.
    Resolver,
}

/// Only a checked, authorized member can receive a value.
struct Target<'a> {
    frame: usize,
    field: &'a plan::Field,
    anchor: Anchor,
}

enum Input {
    Held(Arc<Output>),
    Loaded(Output),
}

/// A completed job carries its own destination. A refusal has no field to bind.
enum Completed<'a> {
    Failed { frame: usize, error: Error },
    Ready { target: Target<'a>, input: Input },
}

impl Completed<'_> {
    fn frame(&self) -> usize {
        match self {
            Self::Failed { frame, .. } => *frame,
            Self::Ready { target, .. } => target.frame,
        }
    }
}

impl<'a> Target<'a> {
    fn loaded(self, output: Result<Output, Error>) -> Completed<'a> {
        match output {
            Ok(value) => Completed::Ready {
                target: self,
                input: Input::Loaded(value),
            },
            Err(error) => Completed::Failed {
                frame: self.frame,
                error,
            },
        }
    }
}

/// How a call into the application ended.
enum Ended<T = Result<Output, Error>> {
    /// The resolver returned.
    Returned(T),
    /// It did not return: it was dropped at the deadline, or it panicked.
    /// What it did before that is not known.
    Cut(Error),
}

impl Ended {
    fn output(self) -> Result<Output, Error> {
        match self {
            Self::Returned(output) => output,
            Self::Cut(error) => Err(error),
        }
    }
}

/// One call of a `@batch` group.
struct Batched<'a> {
    target: Target<'a>,
    effect: Option<Effect>,
}

impl From<&Refused> for Error {
    fn from(refused: &Refused) -> Self {
        Self::new(refused.code(), refused.message())
    }
}

struct Frame {
    key: String,
    body: Body,
}

enum Body {
    Null,
    Error(Value),
    Scalar(Value),
    Map(Vec<usize>),
    List(Vec<usize>),
}

impl<'a, R: Resolve, A: Authorize> Walk<'a, R, A> {
    pub(crate) fn new(setup: Setup<'a, R, A>) -> Self {
        Self {
            setup,
            invocations: 0,
            halt: None,
            errors: false,
            weight: ENVELOPE,
            topics: Vec::new(),
            frames: Vec::new(),
            queue: Vec::new(),
        }
    }

    pub(crate) async fn run(mut self, root: &'a [Planned]) -> Result<Outcome, NotStored> {
        self.frames.push(Frame {
            key: String::new(),
            body: Body::Null,
        });
        let top = Anchor {
            parent: Parent::Root,
            record: None,
        };
        let ids = root
            .iter()
            .map(|planned| self.enqueue(planned, &top, Source::Resolver))
            .collect();
        self.frames[0].body = self.map(ids);
        while !self.queue.is_empty() && !self.oversize() {
            let wave = std::mem::take(&mut self.queue);
            for result in self.wave(wave).await {
                // Nothing of an oversize response is kept, so nothing more is built.
                if self.oversize() {
                    break;
                }
                let frame = result.frame();
                self.frames[frame].body = match result {
                    Completed::Failed { error, .. } => self.error(&error),
                    Completed::Ready { target, input } => {
                        self.bind(input, target.field, &target.anchor)
                    }
                };
            }
        }
        if let Mode::Unary { key: Some(writes) } = &mut self.setup.mode {
            writes.settle()?;
        }
        if self.oversize() {
            return Ok(Outcome::Oversize);
        }
        Ok(Outcome::Built {
            value: render(&mut self.frames, 0),
            stopped: self.halt.map(Halt::error),
            errors: self.errors,
            topics: self.topics,
        })
    }

    async fn wave(&mut self, jobs: Vec<Job<'a>>) -> Vec<Completed<'a>> {
        let mut results = Vec::with_capacity(jobs.len());
        let mut groups: Vec<Vec<Batched<'a>>> = Vec::new();
        for Job {
            planned,
            frame,
            anchor,
            source,
        } in jobs
        {
            let field = match &planned.node {
                plan::Node::Refused(refused) => {
                    results.push(Completed::Failed {
                        frame,
                        error: refused.into(),
                    });
                    continue;
                }
                plan::Node::Field(field) => field.as_ref(),
            };
            if let Err(error) =
                self.setup
                    .authorizer
                    .allow(self.setup.caller, &field.declared, &anchor.parent)
            {
                results.push(Completed::Failed { frame, error });
                continue;
            }
            let target = Target {
                frame,
                field,
                anchor,
            };
            match source {
                // Data that is already here is rendered even after resolvers have stopped.
                Source::Held(value) => {
                    results.push(Completed::Ready {
                        target,
                        input: Input::Held(value),
                    });
                    continue;
                }
                Source::Missing => {
                    results.push(target.loaded(Ok(Output::Null)));
                    continue;
                }
                Source::Unaddressable => {
                    let code = if field.declared.is_mutate()
                        && matches!(self.setup.mode, Mode::Unary { key: Some(_) })
                    {
                        ErrorCode::Conflict
                    } else {
                        ErrorCode::Internal
                    };
                    results.push(target.loaded(Err(Error::new(code, "not resolvable"))));
                    continue;
                }
                Source::Resolver => {}
            }
            if let Some(halt) = self.halted() {
                results.push(target.loaded(Err(halt.error())));
                continue;
            }
            // A keyed call does not repeat a `@mutate` that already returned `Ok`.
            let effect = match self.write(&target) {
                Err(error) => {
                    results.push(target.loaded(Err(error)));
                    continue;
                }
                Ok(Write::Replayed(stored)) => {
                    results.push(target.loaded(Ok(stored)));
                    continue;
                }
                Ok(Write::Plain) => None,
                Ok(Write::Fresh(effect)) => Some(effect),
            };
            if field.declared.is_batch() {
                let group = groups.iter_mut().find(|group| {
                    group[0].target.field.declared.name() == field.declared.name()
                        && group[0].target.anchor.parent.ty() == target.anchor.parent.ty()
                });
                let batched = Batched { target, effect };
                match group {
                    Some(group) => group.push(batched),
                    None => groups.push(vec![batched]),
                }
                continue;
            }
            let output = self.invoke(&target, effect).await;
            results.push(target.loaded(output));
        }
        if !groups.is_empty() {
            for group in groups {
                self.invoke_group(group, &mut results).await;
            }
            // Batch completion order is not the order in which responses are weighed.
            results.sort_unstable_by_key(Completed::frame);
        }
        results
    }

    fn charge(&mut self, count: usize) -> Result<(), Error> {
        let count = u32::try_from(count).map_err(|_| self.halt(Halt::Invocations))?;
        if count > self.setup.max_invocations - self.invocations {
            return Err(self.halt(Halt::Invocations));
        }
        if !self.setup.budget.spend(count) {
            return Err(self.halt(Halt::Scans));
        }
        self.invocations += count;
        Ok(())
    }

    async fn invoke(
        &mut self,
        target: &Target<'a>,
        effect: Option<Effect>,
    ) -> Result<Output, Error> {
        self.charge(1)?;
        let call = self.field_call(target);
        let running = effect.map(Effect::begin);
        let resolved = guarded(async { self.setup.resolver.resolve(&call).await });
        let ended = match within(self.setup.deadline, resolved).await {
            None => Ended::Cut(self.halt(Halt::Deadline)),
            Some(Err(panicked)) => Ended::Cut(panicked.into()),
            Some(Ok(output)) => Ended::Returned(output),
        };
        self.after_call();
        self.complete(&call, running, ended)
    }

    /// One `@batch` group. If the group does not fit the budget, none of it runs.
    async fn invoke_group(&mut self, group: Vec<Batched<'a>>, results: &mut Vec<Completed<'a>>) {
        let charged = match self.halted() {
            Some(halt) => Err(halt.error()),
            None => self.charge(group.len()),
        };
        if let Err(error) = charged {
            results.extend(
                group
                    .into_iter()
                    .map(|job| job.target.loaded(Err(error.clone()))),
            );
            return;
        }
        let calls = group
            .iter()
            .map(|batched| self.field_call(&batched.target))
            .collect::<Vec<_>>();
        let running = group
            .into_iter()
            .map(|batched| (batched.target, batched.effect.map(Effect::begin)))
            .collect::<Vec<_>>();
        let resolved = guarded(async { self.setup.resolver.resolve_batch(&calls).await });
        let mut batch = match within(self.setup.deadline, resolved).await {
            None => Ended::Cut(self.halt(Halt::Deadline)),
            Some(Err(panicked)) => Ended::Cut(panicked.into()),
            Some(Ok(outputs)) => Ended::Returned(outputs.into_iter()),
        };
        self.after_call();
        for (call, (target, running)) in calls.iter().zip(running) {
            let ended = match &mut batch {
                Ended::Cut(error) => Ended::Cut(error.clone()),
                Ended::Returned(outputs) => match outputs.next() {
                    Some(output) => Ended::Returned(output),
                    None => Ended::Cut(Error::new(
                        ErrorCode::Internal,
                        "batch returned too few results",
                    )),
                },
            };
            results.push(target.loaded(self.complete(call, running, ended)));
        }
    }

    /// The reason resolvers may no longer run, checked against the clock now.
    fn halted(&mut self) -> Option<Halt> {
        self.after_call();
        self.halt
    }

    fn halt(&mut self, halt: Halt) -> Error {
        self.halt.get_or_insert(halt);
        halt.error()
    }

    fn after_call(&mut self) {
        if self.halt.is_some() {
            return;
        }
        if self.setup.budget.cancelled() {
            self.halt = Some(Halt::Cancelled);
        } else if self.setup.deadline.is_some_and(|end| Instant::now() >= end) {
            self.halt = Some(Halt::Deadline);
        }
    }

    fn oversize(&self) -> bool {
        self.halt == Some(Halt::Oversize)
    }

    fn complete(
        &mut self,
        call: &FieldCall,
        running: Option<Running>,
        ended: Ended,
    ) -> Result<Output, Error> {
        if let Some(running) = running {
            running.settle(&ended);
        }
        let output = ended.output();
        if matches!(self.setup.mode, Mode::Live) && output.is_ok() {
            self.topics.extend(call.take_watches());
        }
        output
    }

    fn field_call(&self, target: &Target<'_>) -> FieldCall {
        let field = target.field;
        FieldCall::new(CallParts {
            caller_id: self.setup.caller.id().to_owned(),
            field_name: field.declared.name().as_str().to_owned(),
            parent: target.anchor.parent.clone(),
            record: target.anchor.record.clone(),
            args: field.args.clone(),
            window: field.window(),
            budget: Arc::clone(&self.setup.budget),
        })
    }

    /// A slot that is filled in a later wave.
    fn enqueue(&mut self, planned: &'a Planned, anchor: &Anchor, source: Source) -> usize {
        let frame = self.frame(planned.key.clone());
        self.queue.push(Job {
            planned,
            frame,
            anchor: anchor.clone(),
            source,
        });
        frame
    }

    /// A map entry. The key is weighed here, the body when it is set.
    fn frame(&mut self, key: String) -> usize {
        self.weigh(text_len(&key));
        self.slot(key)
    }

    /// A list element. It has no key.
    fn item(&mut self) -> usize {
        self.slot(String::new())
    }

    fn slot(&mut self, key: String) -> usize {
        self.frames.push(Frame {
            key,
            body: Body::Null,
        });
        self.frames.len() - 1
    }

    fn leaf(&mut self, key: String, body: Body) -> usize {
        let frame = self.frame(key);
        self.frames[frame].body = body;
        frame
    }

    /// Count bytes of the response. Past the limit, the walk is over.
    // ponytail: an oversize response keeps none of its data. Keeping the slots
    // that fit means holding room back for an error in every pending slot.
    fn weigh(&mut self, bytes: usize) {
        self.weight = self.weight.saturating_add(bytes);
        if self.weight > self.setup.schema.limits().response_bytes {
            self.halt = Some(Halt::Oversize);
        }
    }

    fn null(&mut self) -> Body {
        self.weigh(1);
        Body::Null
    }

    fn map(&mut self, ids: Vec<usize>) -> Body {
        self.weigh(head_len(ids.len() as u64));
        Body::Map(ids)
    }

    fn list(&mut self, ids: Vec<usize>) -> Body {
        self.weigh(head_len(ids.len() as u64));
        Body::List(ids)
    }

    fn error(&mut self, error: &Error) -> Body {
        self.errors = true;
        let wire = error.wire();
        self.weigh(wire.encoded_len());
        Body::Error(wire)
    }

    fn scalar(&mut self, value: Value) -> Body {
        self.weigh(value.encoded_len());
        Body::Scalar(value)
    }

    /// The resolver returned something the schema type cannot be.
    fn mismatch(&mut self, expected: &str) -> Body {
        self.error(&Error::new(
            ErrorCode::Internal,
            format!("resolver output is not {expected}"),
        ))
    }
}

/// `future`, unless the deadline passes first. Without a Tokio runtime there
/// is no timer: the deadline is then checked between resolver calls only.
async fn within<F: Future>(deadline: Option<Instant>, future: F) -> Option<F::Output> {
    let Some(deadline) = deadline else {
        return Some(future.await);
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return Some(future.await);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    tokio::time::timeout(remaining, future).await.ok()
}

/// Build the response tree. Values move out of their frames. Nothing is copied.
fn render(frames: &mut [Frame], id: usize) -> Value {
    match std::mem::replace(&mut frames[id].body, Body::Null) {
        Body::Error(value) | Body::Scalar(value) => value,
        Body::Null => Value::Null,
        Body::Map(children) => Value::Map(
            children
                .into_iter()
                .map(|child| {
                    let key = std::mem::take(&mut frames[child].key);
                    (key, render(frames, child))
                })
                .collect(),
        ),
        Body::List(children) => Value::Array(
            children
                .into_iter()
                .map(|child| render(frames, child))
                .collect(),
        ),
    }
}
