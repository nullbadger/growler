use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use crate::schema::ResolvedType;
use crate::schema::{Field, Schema, TypeDef, TypeId};
use crate::wire::{
    CheckedSelection, Codec, ErrorCode, Node, Request, Response, Selected, Selection, WireValue,
};

use crate::exec::{
    auth::Authorize,
    call::{FieldCall, Output, Parent, Window},
    error::ExecError,
    idempotency::{Claim, IdemKey, IdemLookup, Idempotency},
    parse_name, type_name, Caller, Identity, Resolve,
};

#[derive(Clone, Copy, Debug)]
pub struct ExecConfig {
    pub deadline: Duration,
    /// Resolver invocations charged per unary call and per live snapshot.
    pub max_invocations: u32,
    pub allow_anonymous: bool,
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(5),
            max_invocations: 1000,
            allow_anonymous: false,
        }
    }
}

pub struct Engine<R, A, I> {
    schema: Schema,
    resolver: R,
    authorizer: A,
    idempotency: I,
    config: ExecConfig,
    topics: Vec<Vec<u8>>,
}

impl<R, A, I> Engine<R, A, I>
where
    R: Resolve,
    A: Authorize,
    I: Idempotency,
{
    pub fn new(
        schema: Schema,
        resolver: R,
        authorizer: A,
        idempotency: I,
        config: ExecConfig,
    ) -> Self {
        Self {
            schema,
            resolver,
            authorizer,
            idempotency,
            config,
            topics: Vec::new(),
        }
    }

    pub fn topics(&self) -> &[Vec<u8>] {
        &self.topics
    }

    pub async fn execute(
        &mut self,
        request: &Request,
        checked: &CheckedSelection,
        identity: &Identity,
        budget: &std::sync::Arc<crate::exec::Budget>,
    ) -> Response {
        let caller = match identity.caller() {
            Some(caller) => caller.clone(),
            None if self.config.allow_anonymous => {
                Caller::new("anonymous").expect("anonymous is a valid caller id")
            }
            None => {
                return Response::failure(request.id(), ErrorCode::Unauthorized, "missing caller");
            }
        };
        let failed = checked
            .slots()
            .iter()
            .map(|slot| (slot.path().to_owned(), slot.message().to_owned()))
            .collect::<HashMap<_, _>>();
        if request.idempotency().is_some() && matches!(identity, Identity::Anonymous) {
            return Response::failure(
                request.id(),
                ErrorCode::BadRequest,
                "anonymous cannot set idempotency",
            );
        }
        let hash = match fingerprint(&self.schema, request.select()) {
            Ok(hash) => hash,
            Err(message) => {
                return Response::failure(request.id(), ErrorCode::Internal, message);
            }
        };
        let idem = request
            .idempotency()
            .map(|token| IdemKey::new(caller.id(), token, hash));
        let mut is_replay = false;
        let mut claim = None;
        let replay = if let Some(key) = &idem {
            match self.idempotency.claim(key) {
                IdemLookup::Conflict => {
                    return Response::failure(request.id(), ErrorCode::Conflict, "idempotency key");
                }
                IdemLookup::InFlight => {
                    return Response::failure(
                        request.id(),
                        ErrorCode::Conflict,
                        "idempotency in flight",
                    );
                }
                IdemLookup::Unavailable => {
                    return Response::failure(
                        request.id(),
                        ErrorCode::Unavailable,
                        "idempotency store is full",
                    );
                }
                IdemLookup::Replay(ticket, returns) => {
                    is_replay = true;
                    claim = Some(ticket);
                    Some(returns)
                }
                IdemLookup::Miss(ticket) => {
                    claim = Some(ticket);
                    None
                }
            }
        } else {
            None
        };
        let started = Instant::now();
        let stored = Arc::new(Mutex::new(HashMap::new()));
        let unsettled = Arc::new(AtomicBool::new(false));
        let (value, stop, topics) = {
            // Drop commits a mutate that already returned Ok, including when the
            // caller drops this future after a timeout or disconnect.
            let _flight = Flight {
                store: &self.idempotency,
                key: idem,
                claim,
                replay: is_replay,
                stored: Arc::clone(&stored),
                unsettled: Arc::clone(&unsettled),
            };
            let mut walk = Walk {
                schema: &self.schema,
                resolver: &mut self.resolver,
                authorizer: &self.authorizer,
                caller: &caller,
                failed,
                replay: replay.unwrap_or_default(),
                idempotent: claim.is_some(),
                stored,
                invocations: 0,
                deadline: started + self.config.deadline,
                max_invocations: self.config.max_invocations,
                stop: None,
                live: checked.is_live(),
                topics: Vec::new(),
                budget: std::sync::Arc::clone(budget),
            };
            let value = walk.root(request.select()).await;
            (value, walk.stop.clone(), walk.topics.clone())
        };
        if unsettled.load(Ordering::SeqCst) {
            return Response::failure(
                request.id(),
                ErrorCode::Unavailable,
                "idempotency record was not stored",
            );
        }
        self.topics = topics;
        let stop = if checked.is_live() && self.topics.is_empty() && stop.is_none() {
            Some((ErrorCode::Internal, "live request did not watch".into()))
        } else {
            stop
        };
        if let Some((code, message)) = stop {
            return Response::failure(request.id(), code, message);
        }
        let data = WireValue::Map(vec![("$root".into(), value)]);
        if has_error(&data) {
            Response::partial(request.id(), data)
        } else {
            Response::ok(request.id(), data)
        }
    }
}

struct Walk<'a, R, A> {
    schema: &'a Schema,
    resolver: &'a mut R,
    authorizer: &'a A,
    caller: &'a Caller,
    failed: HashMap<String, String>,
    replay: HashMap<String, Output>,
    idempotent: bool,
    stored: Arc<Mutex<HashMap<String, Output>>>,
    invocations: u32,
    deadline: Instant,
    max_invocations: u32,
    stop: Option<(ErrorCode, String)>,
    live: bool,
    topics: Vec<Vec<u8>>,
    budget: std::sync::Arc<crate::exec::Budget>,
}

/// Settles an in-flight idempotency key when the call future drops.
struct Flight<'a, I: Idempotency> {
    store: &'a I,
    key: Option<IdemKey>,
    claim: Option<Claim>,
    replay: bool,
    stored: Arc<Mutex<HashMap<String, Output>>>,
    unsettled: Arc<AtomicBool>,
}

impl<I: Idempotency> Drop for Flight<'_, I> {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let Some(claim) = self.claim.take() else {
            return;
        };
        let stored = std::mem::take(
            &mut *self
                .stored
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        );
        let stored_ok = if self.replay {
            if stored.is_empty() {
                self.store.release(&key, claim);
                true
            } else {
                self.store.merge(&key, claim, stored)
            }
        } else if stored.is_empty() {
            self.store.abort(&key, claim);
            true
        } else {
            self.store.commit(&key, claim, stored)
        };
        if !stored_ok {
            self.unsettled.store(true, Ordering::SeqCst);
        }
    }
}

struct EnumView<'a> {
    tag: &'a str,
    body: &'a [(String, Output)],
    key: &'a str,
    branch: &'a Selected,
    path: &'a str,
}

struct Job {
    key: String,
    path: String,
    parent_node: usize,
    parent: Parent,
    selected: Selected,
    preset: Option<Output>,
}

struct Frame {
    key: String,
    body: Body,
}

enum Body {
    Error(WireValue),
    Scalar(WireValue),
    Null,
    Map(Vec<usize>),
    List(Vec<usize>),
}

impl<R: Resolve, A: Authorize> Walk<'_, R, A> {
    async fn root(&mut self, select: &Selection) -> WireValue {
        let mut nodes = vec![Frame {
            key: String::new(),
            body: Body::Map(Vec::new()),
        }];
        let mut queue = select
            .fields()
            .iter()
            .map(|selected| Job {
                key: selected.key().to_owned(),
                path: selected.key().to_owned(),
                parent_node: 0,
                parent: Parent::Root,
                selected: selected.clone(),
                preset: None,
            })
            .collect::<Vec<_>>();
        while !queue.is_empty() && self.stop.is_none() {
            let wave = std::mem::take(&mut queue);
            let outputs = self.wave(&wave).await;
            for (job, output) in wave.into_iter().zip(outputs) {
                self.attach(&mut nodes, &mut queue, job, output);
            }
        }
        render(&nodes, 0)
    }

    async fn wave(&mut self, jobs: &[Job]) -> Vec<Result<Output, ExecError>> {
        let mut results = vec![None; jobs.len()];
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (index, job) in jobs.iter().enumerate() {
            if let Some(message) = self.failed.get(&job.path) {
                results[index] = Some(Err(ExecError::new(
                    ErrorCode::BadSelection,
                    message.clone(),
                )));
                continue;
            }
            if let Some(preset) = &job.preset {
                let Some(field) = self.lookup(&job.parent, job.selected.schema_name()) else {
                    results[index] = Some(Err(ExecError::new(
                        ErrorCode::BadSelection,
                        "unknown field",
                    )));
                    continue;
                };
                if let Err(error) = self.authorizer.allow(self.caller, &field, &job.parent) {
                    results[index] = Some(Err(error));
                    continue;
                }
                results[index] = Some(Ok(apply_window(preset.clone(), &job.selected)));
                continue;
            }
            let Some(field) = self.lookup(&job.parent, job.selected.schema_name()) else {
                results[index] = Some(Err(ExecError::new(
                    ErrorCode::BadSelection,
                    "unknown field",
                )));
                continue;
            };
            if let Err(error) = self.authorizer.allow(self.caller, &field, &job.parent) {
                results[index] = Some(Err(error));
                continue;
            }
            if field.is_mutate() {
                match effect_id(job) {
                    None if self.idempotent => {
                        results[index] = Some(Err(ExecError::new(
                            ErrorCode::Conflict,
                            "mutate parent has no key",
                        )));
                        continue;
                    }
                    Some(id) => {
                        if let Some(stored) = self.replay.get(&id) {
                            results[index] = Some(Ok(stored.clone()));
                            continue;
                        }
                    }
                    None => {}
                }
            }
            if field.is_batch() {
                let group = groups.iter_mut().find(|group| {
                    let other = &jobs[group[0]];
                    other.selected.schema_name() == job.selected.schema_name()
                        && parent_key(&other.parent) == parent_key(&job.parent)
                });
                if let Some(group) = group {
                    group.push(index);
                } else {
                    groups.push(vec![index]);
                }
                continue;
            }
            results[index] = Some(self.invoke(&field, job).await);
        }
        for group in groups {
            let count = u32::try_from(group.len()).unwrap_or(u32::MAX);
            if self.invocations.saturating_add(count) > self.max_invocations {
                self.stop = Some((ErrorCode::BadSelection, "resolver invocation cap".into()));
                break;
            }
            if !self.budget.spend(count) {
                self.stop = Some((ErrorCode::BadSelection, "scan budget".into()));
                break;
            }
            self.invocations = self.invocations.saturating_add(count);
            if self.timed_out() {
                break;
            }
            let calls = group
                .iter()
                .map(|index| self.field_call(&jobs[*index]))
                .collect::<Vec<_>>();
            let mut outputs = self.await_batch(&calls).await;
            for (output, index) in outputs.iter_mut().zip(group.iter()) {
                if let Ok(value) = output {
                    let field = self
                        .lookup(&jobs[*index].parent, jobs[*index].selected.schema_name())
                        .expect("batch field was looked up");
                    *value = project_loaded(&field, value.clone(), &jobs[*index].selected);
                }
            }
            if self.budget.cancelled() {
                self.stop = Some((ErrorCode::Unavailable, "cancelled".into()));
            } else if Instant::now() >= self.deadline {
                self.stop = Some((ErrorCode::Timeout, "deadline".into()));
            }
            let field = self
                .lookup(
                    &jobs[group[0]].parent,
                    jobs[group[0]].selected.schema_name(),
                )
                .expect("batch field was looked up");
            for ((slot, output), call) in group.iter().zip(outputs).zip(calls.iter()) {
                self.note_watch(call, &output);
                results[*slot] = Some(self.finish(&field, &jobs[*slot], output));
            }
        }
        results
            .into_iter()
            .map(|item| item.unwrap_or_else(|| Err(ExecError::new(ErrorCode::Internal, "wave"))))
            .collect()
    }

    async fn invoke(&mut self, field: &Field, job: &Job) -> Result<Output, ExecError> {
        if self.stopped_before_call() {
            return Err(self.stop_error());
        }
        if !self.budget.spend(1) {
            self.stop = Some((ErrorCode::BadSelection, "scan budget".into()));
            return Err(ExecError::new(ErrorCode::BadSelection, "scan budget"));
        }
        self.invocations += 1;
        let call = self.field_call(job);
        let output = self
            .await_resolve(&call)
            .await
            .map(|value| project_loaded(field, value, &job.selected));
        self.note_watch(&call, &output);
        let finished = self.finish(field, job, output);
        if self.budget.cancelled() {
            self.stop = Some((ErrorCode::Unavailable, "cancelled".into()));
        } else if Instant::now() >= self.deadline {
            self.stop = Some((ErrorCode::Timeout, "deadline".into()));
        }
        finished
    }

    async fn await_resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.stop = Some((ErrorCode::Timeout, "deadline".into()));
            return Err(ExecError::new(ErrorCode::Timeout, "deadline"));
        }
        let timed = tokio::runtime::Handle::try_current().is_ok();
        let fut = self.resolver.resolve(call);
        if !timed {
            return fut.await;
        }
        match tokio::time::timeout(remaining, fut).await {
            Ok(output) => output,
            Err(_) => {
                self.stop = Some((ErrorCode::Timeout, "deadline".into()));
                Err(ExecError::new(ErrorCode::Timeout, "deadline"))
            }
        }
    }

    async fn await_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.stop = Some((ErrorCode::Timeout, "deadline".into()));
            return calls
                .iter()
                .map(|_| Err(ExecError::new(ErrorCode::Timeout, "deadline")))
                .collect();
        }
        let timed = tokio::runtime::Handle::try_current().is_ok();
        let fut = self.resolver.resolve_batch(calls);
        if !timed {
            return fut.await;
        }
        match tokio::time::timeout(remaining, fut).await {
            Ok(output) => output,
            Err(_) => {
                self.stop = Some((ErrorCode::Timeout, "deadline".into()));
                calls
                    .iter()
                    .map(|_| Err(ExecError::new(ErrorCode::Timeout, "deadline")))
                    .collect()
            }
        }
    }

    fn timed_out(&mut self) -> bool {
        if self.stop.is_some() {
            return true;
        }
        if Instant::now() >= self.deadline {
            self.stop = Some((ErrorCode::Timeout, "deadline".into()));
            true
        } else {
            false
        }
    }

    fn over_cap(&mut self) -> bool {
        if self.stop.is_some() {
            return true;
        }
        if self.invocations >= self.max_invocations {
            self.stop = Some((ErrorCode::BadSelection, "resolver invocation cap".into()));
            true
        } else {
            false
        }
    }

    fn stopped_before_call(&mut self) -> bool {
        if self.budget.cancelled() {
            self.stop = Some((ErrorCode::Unavailable, "cancelled".into()));
            return true;
        }
        self.timed_out() || self.over_cap()
    }

    fn stop_error(&self) -> ExecError {
        let (code, message) = self
            .stop
            .clone()
            .unwrap_or((ErrorCode::Internal, "stopped".into()));
        ExecError::new(code, message)
    }

    fn note_watch(&mut self, call: &FieldCall, output: &Result<Output, ExecError>) {
        if !self.live || output.is_err() {
            return;
        }
        self.topics.extend(call.take_watches());
    }

    fn finish(
        &mut self,
        field: &Field,
        job: &Job,
        output: Result<Output, ExecError>,
    ) -> Result<Output, ExecError> {
        if field.is_mutate() {
            if let (Some(id), Ok(value)) = (effect_id(job), &output) {
                self.stored
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .insert(id, value.clone());
            }
        }
        if let Ok(Output::List(items)) = &output {
            check_window(window_of(field, &job.selected), items.len())?;
        }
        output
    }

    fn field_call(&self, job: &Job) -> FieldCall {
        let field = self
            .lookup(&job.parent, job.selected.schema_name())
            .expect("field exists");
        FieldCall::new(
            self.caller.id().to_owned(),
            field.name().as_str().to_owned(),
            job.parent.clone(),
            job.selected.args().to_vec(),
            window_of(&field, &job.selected),
            std::sync::Arc::clone(&self.budget),
        )
    }

    fn lookup(&self, parent: &Parent, name: &str) -> Option<Field> {
        if let Some(field) = self.lookup_direct(parent, name) {
            return Some(field);
        }
        let Parent::Entity { ty, .. } = parent else {
            return None;
        };
        self.variant_resolver(ty, name)
    }

    fn lookup_direct(&self, parent: &Parent, name: &str) -> Option<Field> {
        let parsed = parse_name(name)?;
        match parent {
            Parent::Root => self.schema.root_method(&parsed).cloned(),
            Parent::Scope(ty) | Parent::Entity { ty, .. } => {
                let id = self.schema.lookup(&parse_name(ty)?)?;
                self.schema.field(id, &parsed).cloned()
            }
        }
    }

    fn variant_resolver(&self, ty: &str, name: &str) -> Option<Field> {
        let id = self.schema.lookup(&parse_name(ty)?)?;
        let def = self.schema.get(id)?;
        let mut found = None;
        for field in def.fields() {
            let Some(variants) = self.schema.get(field.ty().id()).and_then(TypeDef::variants)
            else {
                continue;
            };
            for variant in variants {
                let Some(item) = variant
                    .fields()
                    .iter()
                    .find(|item| item.name().as_str() == name)
                else {
                    continue;
                };
                if !self.schema.is_object(item.ty().id()) {
                    continue;
                }
                found = Some(item.clone());
            }
        }
        found
    }

    fn attach(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: Job,
        output: Result<Output, ExecError>,
    ) {
        let node_id = nodes.len();
        nodes.push(Frame {
            key: job.key.clone(),
            body: Body::Null,
        });
        let body = match output {
            Err(error) => {
                if error.code() == ErrorCode::Internal {
                    eprintln!("growler path={} code=internal", job.path);
                }
                Body::Error(error.wire())
            }
            Ok(Output::Null) => Body::Null,
            Ok(Output::Scalar(value)) => Body::Scalar(value),
            Ok(Output::Struct(fields)) => {
                let ty = self
                    .lookup(&job.parent, job.selected.schema_name())
                    .map(|field| field.ty().id());
                Body::Scalar(self.project_struct(
                    &fields,
                    &job.selected,
                    &job.path,
                    ty,
                    &job.parent,
                ))
            }
            Ok(Output::Enum { tag, body }) => {
                self.bind_enum(nodes, queue, &job, &tag, &body, node_id)
            }
            Ok(Output::Scope) => {
                let ty = self
                    .lookup(&job.parent, job.selected.schema_name())
                    .map(|field| type_name(self.schema, field.ty().id()))
                    .unwrap_or_default();
                self.enqueue_children(queue, node_id, &job, Parent::Scope(ty), &job.selected);
                Body::Map(Vec::new())
            }
            Ok(Output::Object { id, filled }) => {
                let ty = self
                    .lookup(&job.parent, job.selected.schema_name())
                    .map(|field| type_name(self.schema, field.ty().id()))
                    .unwrap_or_default();
                self.enqueue_object(queue, node_id, &job, &ty, id, &filled);
                Body::Map(Vec::new())
            }
            Ok(Output::List(items)) => self.attach_list(nodes, queue, &job, items, node_id),
            Ok(Output::Error(error)) => Body::Error(error.wire()),
        };
        nodes[node_id].body = body;
        if let Body::Map(children) | Body::List(children) = &mut nodes[job.parent_node].body {
            children.push(node_id);
        }
    }

    fn attach_list(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: &Job,
        items: Vec<Output>,
        node_id: usize,
    ) -> Body {
        let field = self.lookup(&job.parent, job.selected.schema_name());
        let window = field
            .as_ref()
            .map(|field| window_of(field, &job.selected))
            .unwrap_or(Window::Scalar);
        let ty = field
            .as_ref()
            .map(|field| type_name(self.schema, field.ty().id()))
            .unwrap_or_default();
        if matches!(window, Window::At(_)) {
            let Some(item) = items.into_iter().next() else {
                return Body::Error(ExecError::new(ErrorCode::OutOfRange, "index").wire());
            };
            return self.element_body(nodes, queue, job, item, &ty, node_id);
        }
        let mut child_ids = Vec::new();
        for (index, item) in items.into_iter().enumerate() {
            let element_id = nodes.len();
            nodes.push(Frame {
                key: index.to_string(),
                body: Body::Null,
            });
            let body = self.element_body(nodes, queue, job, item, &ty, element_id);
            nodes[element_id].body = body;
            child_ids.push(element_id);
        }
        let _ = node_id;
        Body::List(child_ids)
    }

    fn element_body(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: &Job,
        item: Output,
        ty: &str,
        node_id: usize,
    ) -> Body {
        match item {
            Output::Null => Body::Null,
            Output::Scalar(value) => Body::Scalar(value),
            Output::Struct(fields) => {
                let type_id = parse_name(ty).and_then(|name| self.schema.lookup(&name));
                Body::Scalar(self.project_struct(
                    &fields,
                    &job.selected,
                    &job.path,
                    type_id,
                    &job.parent,
                ))
            }
            Output::Object { id, filled } => {
                self.enqueue_object(queue, node_id, job, ty, id, &filled);
                Body::Map(Vec::new())
            }
            Output::Enum { tag, body } => self.bind_enum(nodes, queue, job, &tag, &body, node_id),
            Output::Error(error) => Body::Error(error.wire()),
            Output::List(_) | Output::Scope => {
                Body::Error(ExecError::new(ErrorCode::Internal, "list element").wire())
            }
        }
    }

    fn enqueue_object(
        &mut self,
        queue: &mut Vec<Job>,
        node_id: usize,
        job: &Job,
        ty: &str,
        id: WireValue,
        filled: &[(String, Output)],
    ) {
        let keyed = !self.schema.keys(ty).is_empty() && id != WireValue::Null;
        self.enqueue_fields(
            queue,
            node_id,
            &job.path,
            Parent::Entity {
                ty: ty.to_owned(),
                id: if keyed { id } else { WireValue::Null },
            },
            &job.selected,
            filled,
            keyed,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_fields(
        &mut self,
        queue: &mut Vec<Job>,
        node_id: usize,
        path: &str,
        parent: Parent,
        selected: &Selected,
        filled: &[(String, Output)],
        resolvable: bool,
    ) {
        let Node::Fields(children) = selected.node() else {
            return;
        };
        for child in children {
            let child_path = join_path(path, child.key());
            let preset = filled
                .iter()
                .find(|(name, _)| name == child.schema_name())
                .map(|(_, output)| output.clone());
            if preset.is_none() && !resolvable {
                self.failed
                    .insert(child_path.clone(), "not resolvable".into());
            }
            queue.push(Job {
                key: child.key().to_owned(),
                path: child_path,
                parent_node: node_id,
                parent: parent.clone(),
                selected: child.clone(),
                preset,
            });
        }
    }

    fn bind_enum(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: &Job,
        tag: &str,
        body: &[(String, Output)],
        _node_id: usize,
    ) -> Body {
        if matches!(job.selected.node(), Node::Leaf) && job.selected.on().is_empty() {
            return Body::Scalar(WireValue::Text(tag.to_owned()));
        }
        if !enum_needs_walk(tag, body, &job.selected) {
            let ty = self
                .lookup(&job.parent, job.selected.schema_name())
                .map(|field| field.ty().id());
            return Body::Scalar(self.project_enum(
                tag,
                body,
                &job.selected,
                &job.path,
                ty,
                &job.parent,
            ));
        }
        self.walk_enum(nodes, queue, job, tag, body)
    }

    fn walk_enum(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: &Job,
        tag: &str,
        body: &[(String, Output)],
    ) -> Body {
        if !job.selected.on().is_empty() {
            let mut ids = Vec::new();
            if let Some((_, branch)) = job.selected.on().iter().find(|(name, _)| name == tag) {
                let path = join_path(&job.path, tag);
                ids.push(self.push_variant(
                    nodes,
                    queue,
                    job,
                    EnumView {
                        tag,
                        body,
                        key: tag,
                        branch,
                        path: &path,
                    },
                ));
            } else {
                ids.push(self.push_scalar(nodes, tag, WireValue::Null));
            }
            self.push_failed(nodes, &job.path, &mut ids);
            return Body::Map(ids);
        }
        let Node::Fields(children) = job.selected.node() else {
            return Body::Error(ExecError::new(ErrorCode::BadSelection, "data enum").wire());
        };
        let mut ids = Vec::new();
        for child in children {
            if child.schema_name() != tag {
                ids.push(self.push_error(
                    nodes,
                    child.key(),
                    ExecError::new(ErrorCode::Conflict, "variant"),
                ));
                continue;
            }
            let path = join_path(&job.path, child.key());
            ids.push(self.push_variant(
                nodes,
                queue,
                job,
                EnumView {
                    tag,
                    body,
                    key: child.key(),
                    branch: child,
                    path: &path,
                },
            ));
        }
        self.push_failed(nodes, &job.path, &mut ids);
        Body::Map(ids)
    }

    fn push_variant(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: &Job,
        view: EnumView<'_>,
    ) -> usize {
        let id = nodes.len();
        nodes.push(Frame {
            key: view.key.to_owned(),
            body: Body::Map(Vec::new()),
        });
        self.variant_fields(nodes, queue, job, &view, id);
        id
    }

    fn variant_fields(
        &mut self,
        nodes: &mut Vec<Frame>,
        queue: &mut Vec<Job>,
        job: &Job,
        view: &EnumView<'_>,
        frame_id: usize,
    ) {
        let Node::Fields(children) = view.branch.node() else {
            nodes[frame_id].body = Body::Scalar(WireValue::Null);
            return;
        };
        for child in children {
            let here = join_path(view.path, child.key());
            if let Some(message) = self.failed.get(&here).cloned() {
                self.push_child(
                    nodes,
                    frame_id,
                    child.key(),
                    Body::Error(ExecError::new(ErrorCode::BadSelection, message).wire()),
                );
                continue;
            }
            if view
                .body
                .iter()
                .all(|(name, _)| name != child.schema_name())
                && self.enqueue_variant_resolver(queue, job, view.tag, child, &here, frame_id)
            {
                continue;
            }
            let schema_field = self.variant_field(job, view.tag, child.schema_name());
            if let Some(field) = &schema_field {
                if let Err(error) = self.authorizer.allow(self.caller, field, &job.parent) {
                    self.push_child(nodes, frame_id, child.key(), Body::Error(error.wire()));
                    continue;
                }
            }
            let field_ty = schema_field.as_ref().map(|field| field.ty().id());
            let found = view
                .body
                .iter()
                .find(|(name, _)| name == child.schema_name());
            let child_id = nodes.len();
            nodes.push(Frame {
                key: child.key().to_owned(),
                body: Body::Null,
            });
            let child_body = match found {
                Some((_, Output::Object { id, filled })) => {
                    let ty = self
                        .variant_type_name(job, view.tag, child.schema_name())
                        .unwrap_or_default();
                    let keyed = !self.schema.keys(&ty).is_empty() && id != &WireValue::Null;
                    self.enqueue_fields(
                        queue,
                        child_id,
                        &here,
                        Parent::Entity {
                            ty,
                            id: if keyed { id.clone() } else { WireValue::Null },
                        },
                        child,
                        filled,
                        keyed,
                    );
                    Body::Map(Vec::new())
                }
                Some((_, Output::Null)) => Body::Null,
                Some((_, Output::Scalar(value))) => Body::Scalar(value.clone()),
                Some((_, Output::Struct(fields))) => {
                    Body::Scalar(self.project_struct(fields, child, &here, field_ty, &job.parent))
                }
                Some((_, other)) => {
                    Body::Scalar(self.render_output(other, child, &here, field_ty, &job.parent))
                }
                None => {
                    Body::Error(ExecError::new(ErrorCode::BadSelection, "unknown field").wire())
                }
            };
            nodes[child_id].body = child_body;
            if let Body::Map(children) = &mut nodes[frame_id].body {
                children.push(child_id);
            }
        }
    }

    fn push_child(&mut self, nodes: &mut Vec<Frame>, frame_id: usize, key: &str, body: Body) {
        let id = nodes.len();
        nodes.push(Frame {
            key: key.to_owned(),
            body,
        });
        if let Body::Map(children) = &mut nodes[frame_id].body {
            children.push(id);
        }
    }

    fn enqueue_variant_resolver(
        &mut self,
        queue: &mut Vec<Job>,
        job: &Job,
        variant: &str,
        child: &Selected,
        path: &str,
        frame_id: usize,
    ) -> bool {
        let Parent::Entity { .. } = &job.parent else {
            return false;
        };
        let Some(field) = self.variant_field(job, variant, child.schema_name()) else {
            return false;
        };
        if !self.schema.is_object(field.ty().id()) {
            return false;
        }
        queue.push(Job {
            key: child.key().to_owned(),
            path: path.to_owned(),
            parent_node: frame_id,
            parent: job.parent.clone(),
            selected: child.clone(),
            preset: None,
        });
        true
    }

    fn variant_field(&self, job: &Job, variant: &str, field: &str) -> Option<Field> {
        let declared = self.lookup_direct(&job.parent, job.selected.schema_name())?;
        let def = self.schema.get(declared.ty().id())?;
        let variants = def.variants()?;
        let variant = variants
            .iter()
            .find(|item| item.name().as_str() == variant)?;
        variant
            .fields()
            .iter()
            .find(|item| item.name().as_str() == field)
            .cloned()
    }

    fn variant_type_name(&self, job: &Job, variant: &str, field: &str) -> Option<String> {
        let declared = self.lookup(&job.parent, job.selected.schema_name())?;
        let def = self.schema.get(declared.ty().id())?;
        let variants = def.variants()?;
        let variant = variants
            .iter()
            .find(|item| item.name().as_str() == variant)?;
        let field = variant
            .fields()
            .iter()
            .find(|item| item.name().as_str() == field)?;
        Some(type_name(self.schema, field.ty().id()))
    }

    fn push_scalar(&self, nodes: &mut Vec<Frame>, key: &str, value: WireValue) -> usize {
        let id = nodes.len();
        nodes.push(Frame {
            key: key.to_owned(),
            body: Body::Scalar(value),
        });
        id
    }

    fn push_error(&self, nodes: &mut Vec<Frame>, key: &str, error: ExecError) -> usize {
        let id = nodes.len();
        nodes.push(Frame {
            key: key.to_owned(),
            body: Body::Error(error.wire()),
        });
        id
    }

    fn push_failed(&self, nodes: &mut Vec<Frame>, path: &str, ids: &mut Vec<usize>) {
        for (key, value) in self.failed_siblings(path) {
            if ids.iter().any(|id| nodes[*id].key == key) {
                continue;
            }
            let id = nodes.len();
            nodes.push(Frame {
                key,
                body: Body::Scalar(value),
            });
            ids.push(id);
        }
    }

    fn failed_siblings(&self, path: &str) -> Vec<(String, WireValue)> {
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}.")
        };
        self.failed
            .iter()
            .filter_map(|(slot, message)| {
                let rest = slot.strip_prefix(&prefix)?;
                if rest.is_empty() || rest.contains('.') {
                    return None;
                }
                Some((
                    rest.to_owned(),
                    ExecError::new(ErrorCode::BadSelection, message.clone()).wire(),
                ))
            })
            .collect()
    }

    fn enqueue_children(
        &mut self,
        queue: &mut Vec<Job>,
        node_id: usize,
        job: &Job,
        parent: Parent,
        selected: &Selected,
    ) {
        let Node::Fields(children) = selected.node() else {
            return;
        };
        for child in children {
            queue.push(Job {
                key: child.key().to_owned(),
                path: join_path(&job.path, child.key()),
                parent_node: node_id,
                parent: parent.clone(),
                selected: child.clone(),
                preset: None,
            });
        }
    }

    fn project_struct(
        &self,
        fields: &[(String, WireValue)],
        selected: &Selected,
        path: &str,
        ty: Option<TypeId>,
        parent: &Parent,
    ) -> WireValue {
        self.project_wire(
            &WireValue::Map(fields.to_vec()),
            selected,
            path,
            ty,
            None,
            parent,
        )
    }

    fn project_wire(
        &self,
        value: &WireValue,
        selected: &Selected,
        path: &str,
        ty: Option<TypeId>,
        variant: Option<&str>,
        parent: &Parent,
    ) -> WireValue {
        if let Some(message) = self.failed.get(path) {
            return ExecError::new(ErrorCode::BadSelection, message.clone()).wire();
        }
        if !selected.on().is_empty() {
            return self.project_wire_on(value, selected, path, ty, parent);
        }
        if let WireValue::Array(items) = value {
            if matches!(selected.node(), Node::Fields(_)) || selected.at().is_some() {
                return WireValue::Array(
                    items
                        .iter()
                        .map(|item| self.project_wire(item, selected, path, ty, variant, parent))
                        .collect(),
                );
            }
        }
        match selected.node() {
            Node::Leaf => value.clone(),
            Node::Fields(children) => {
                let WireValue::Map(entries) = value else {
                    return value.clone();
                };
                WireValue::Map(
                    children
                        .iter()
                        .map(|child| {
                            let here = join_path(path, child.key());
                            let projected = if let Some(message) = self.failed.get(&here) {
                                ExecError::new(ErrorCode::BadSelection, message.clone()).wire()
                            } else if let Some(error) =
                                self.denied(ty, variant, child.schema_name(), parent)
                            {
                                error
                            } else {
                                let child_ty = self
                                    .named_field(ty, variant, child.schema_name())
                                    .map(|field| field.ty().id());
                                entries
                                    .iter()
                                    .find(|(name, _)| name == child.schema_name())
                                    .map(|(_, nested)| {
                                        self.project_wire(
                                            nested, child, &here, child_ty, None, parent,
                                        )
                                    })
                                    .unwrap_or_else(|| {
                                        ExecError::new(ErrorCode::BadSelection, "unknown field")
                                            .wire()
                                    })
                            };
                            (child.key().to_owned(), projected)
                        })
                        .collect(),
                )
            }
        }
    }

    fn project_wire_on(
        &self,
        value: &WireValue,
        selected: &Selected,
        path: &str,
        ty: Option<TypeId>,
        parent: &Parent,
    ) -> WireValue {
        let WireValue::Map(entries) = value else {
            return value.clone();
        };
        let Some((tag, body)) = entries.first() else {
            return WireValue::Map(vec![]);
        };
        if entries.len() != 1 {
            return value.clone();
        }
        let branch = selected.on().iter().find(|(name, _)| name == tag);
        let projected = match branch {
            None => WireValue::Null,
            Some((_, branch)) if matches!(branch.node(), Node::Leaf) && branch.on().is_empty() => {
                WireValue::Null
            }
            Some((_, branch)) => self.project_wire(
                body,
                branch,
                &join_path(path, tag),
                ty,
                Some(tag.as_str()),
                parent,
            ),
        };
        let mut map = vec![(tag.clone(), projected)];
        for (key, error) in self.failed_siblings(path) {
            if map.iter().all(|(name, _)| name != &key) {
                map.push((key, error));
            }
        }
        WireValue::Map(map)
    }

    fn project_enum(
        &self,
        tag: &str,
        body: &[(String, Output)],
        selected: &Selected,
        path: &str,
        ty: Option<TypeId>,
        parent: &Parent,
    ) -> WireValue {
        if matches!(selected.node(), Node::Leaf) && selected.on().is_empty() {
            return WireValue::Text(tag.to_owned());
        }
        if !selected.on().is_empty() {
            let branch = selected.on().iter().find(|(name, _)| name == tag);
            let value = match branch {
                None => WireValue::Null,
                Some((_, branch)) if matches!(branch.node(), Node::Leaf) => WireValue::Null,
                Some((_, branch)) => {
                    self.project_outputs(body, branch, &join_path(path, tag), ty, Some(tag), parent)
                }
            };
            let mut map = vec![(tag.to_owned(), value)];
            for (key, error) in self.failed_siblings(path) {
                if map.iter().all(|(name, _)| name != &key) {
                    map.push((key, error));
                }
            }
            return WireValue::Map(map);
        }
        let Node::Fields(children) = selected.node() else {
            return ExecError::new(ErrorCode::BadSelection, "data enum").wire();
        };
        let mut map = Vec::new();
        for child in children {
            if child.schema_name() != tag {
                map.push((
                    child.key().to_owned(),
                    ExecError::new(ErrorCode::Conflict, "variant").wire(),
                ));
                continue;
            }
            map.push((
                child.key().to_owned(),
                self.project_outputs(body, child, &join_path(path, tag), ty, Some(tag), parent),
            ));
        }
        WireValue::Map(map)
    }

    fn named_field(&self, ty: Option<TypeId>, variant: Option<&str>, name: &str) -> Option<Field> {
        let ty = ty?;
        let def = self.schema.get(ty)?;
        if let Some(variant) = variant {
            let variant = def
                .variants()?
                .iter()
                .find(|item| item.name().as_str() == variant)?;
            return variant
                .fields()
                .iter()
                .find(|field| field.name().as_str() == name)
                .cloned();
        }
        let parsed = parse_name(name)?;
        self.schema.field(ty, &parsed).cloned()
    }

    /// Denied selected fields are not rendered. Missing schema fields are not an auth decision.
    fn denied(
        &self,
        ty: Option<TypeId>,
        variant: Option<&str>,
        name: &str,
        parent: &Parent,
    ) -> Option<WireValue> {
        let field = self.named_field(ty, variant, name)?;
        match self.authorizer.allow(self.caller, &field, parent) {
            Ok(()) => None,
            Err(error) => Some(error.wire()),
        }
    }
}

fn render(nodes: &[Frame], id: usize) -> WireValue {
    match &nodes[id].body {
        Body::Error(value) | Body::Scalar(value) => value.clone(),
        Body::Null => WireValue::Null,
        Body::Map(children) => WireValue::Map(
            children
                .iter()
                .map(|child| (nodes[*child].key.clone(), render(nodes, *child)))
                .collect(),
        ),
        Body::List(children) => {
            WireValue::Array(children.iter().map(|child| render(nodes, *child)).collect())
        }
    }
}

fn window_of(field: &Field, selected: &Selected) -> Window {
    if let Some(at) = selected.at() {
        return Window::At(at);
    }
    if let Some(slice) = selected.slice() {
        return Window::Slice {
            start: slice.start,
            end: slice.end,
        };
    }
    if field.ty().is_list() {
        if let Some(bound) = field.ty().list_bound().flatten() {
            return Window::All { bound };
        }
    }
    Window::Scalar
}

fn check_window(window: Window, len: usize) -> Result<(), ExecError> {
    match window {
        Window::At(_) if len == 0 => Err(ExecError::new(ErrorCode::OutOfRange, "index")),
        Window::At(_) if len > 1 => Err(ExecError::new(ErrorCode::Internal, "index")),
        Window::Slice { start, end } if (len as u64) > end.saturating_sub(start) => {
            Err(ExecError::new(ErrorCode::Internal, "slice"))
        }
        Window::All { bound } if len > usize::try_from(bound).unwrap_or(usize::MAX) => {
            Err(ExecError::new(ErrorCode::Internal, "bounded list"))
        }
        _ => Ok(()),
    }
}

fn parent_key(parent: &Parent) -> String {
    match parent {
        Parent::Root => "root".into(),
        Parent::Scope(ty) => format!("scope:{ty}"),
        Parent::Entity { ty, .. } => format!("entity:{ty}"),
    }
}

fn join_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_owned()
    } else {
        format!("{parent}.{key}")
    }
}

fn fingerprint(schema: &Schema, select: &Selection) -> Result<String, String> {
    let value = selection_map(schema, &Parent::Root, select.fields());
    let bytes = Codec::new(schema.limits().clone())
        .encode_value(&value)
        .map_err(|error| error.to_string())?;
    Ok(hex(&Sha256::digest(bytes)))
}

fn effect_id(job: &Job) -> Option<String> {
    let parent = match &job.parent {
        Parent::Root => "root".to_owned(),
        Parent::Scope(ty) => format!("scope:{ty}"),
        Parent::Entity { ty, id } => {
            if matches!(id, WireValue::Null) {
                return None;
            }
            format!("entity:{ty}:{}", wire_token(id))
        }
    };
    Some(format!(
        "{parent}:{}:{}",
        job.selected.schema_name(),
        args_token(job.selected.args())
    ))
}

fn args_token(args: &[(String, WireValue)]) -> String {
    args.iter()
        .map(|(key, value)| format!("{}={}", hex(key.as_bytes()), wire_token(value)))
        .collect::<Vec<_>>()
        .join(",")
}

fn wire_token(value: &WireValue) -> String {
    match value {
        WireValue::Null => "n".into(),
        WireValue::Bool(value) => format!("b{value}"),
        WireValue::Int(value) => format!("i{value}"),
        WireValue::Float(value) => format!("f{}", value.to_bits()),
        WireValue::Text(value) => format!("t{}", hex(value.as_bytes())),
        WireValue::Bytes(value) => format!("y{}", hex(value)),
        WireValue::Array(items) => {
            let parts = items.iter().map(wire_token).collect::<Vec<_>>().join(",");
            format!("a[{parts}]")
        }
        WireValue::Map(entries) => {
            let parts = entries
                .iter()
                .map(|(key, value)| format!("{}={}", hex(key.as_bytes()), wire_token(value)))
                .collect::<Vec<_>>()
                .join(",");
            format!("m[{parts}]")
        }
    }
}

fn selection_map(schema: &Schema, parent: &Parent, fields: &[Selected]) -> WireValue {
    WireValue::Map(
        ordered(schema, parent, fields)
            .into_iter()
            .map(|field| (field.key().to_owned(), node_value(schema, parent, field)))
            .collect(),
    )
}

fn node_value(schema: &Schema, parent: &Parent, field: &Selected) -> WireValue {
    let declared = lookup_field(schema, parent, field.schema_name());
    let children = match field.node() {
        Node::Fields(children) => children.as_slice(),
        Node::Leaf => &[],
    };
    let bare = field.args().is_empty()
        && field.target().is_none()
        && field.at().is_none()
        && field.slice().is_none()
        && field.on().is_empty()
        && children.is_empty();
    if bare {
        return WireValue::Bool(true);
    }
    let mut entries = Vec::new();
    if !field.args().is_empty() {
        entries.push(("$args".into(), args_value(schema, declared.as_ref(), field)));
    }
    if let Some(target) = field.target() {
        entries.push(("$field".into(), WireValue::Text(target.to_owned())));
    }
    if let Some(index) = field.at() {
        entries.push((
            "$at".into(),
            WireValue::Int(i64::try_from(index).unwrap_or(i64::MAX)),
        ));
    }
    if let Some(slice) = field.slice() {
        entries.push((
            "$slice".into(),
            WireValue::Array(vec![
                WireValue::Int(i64::try_from(slice.start).unwrap_or(i64::MAX)),
                WireValue::Int(i64::try_from(slice.end).unwrap_or(i64::MAX)),
            ]),
        ));
    }
    if !field.on().is_empty() {
        let branches = field
            .on()
            .iter()
            .map(|(name, selected)| (name.clone(), node_value(schema, parent, selected)))
            .collect();
        entries.push(("$on".into(), WireValue::Map(branches)));
    }
    if !children.is_empty() {
        let next = declared
            .as_ref()
            .map(|item| Parent::Scope(schema.type_name(item.ty().id())))
            .unwrap_or_else(|| Parent::Scope(field.schema_name().to_owned()));
        if let WireValue::Map(nested) = selection_map(schema, &next, children) {
            entries.extend(nested);
        }
    }
    WireValue::Map(entries)
}

fn args_value(schema: &Schema, declared: Option<&Field>, field: &Selected) -> WireValue {
    let mut args = field.args().to_vec();
    let _ = declared;
    args.sort_by(|left, right| left.0.cmp(&right.0));
    WireValue::Map(
        args.into_iter()
            .map(|(name, value)| {
                let ty = declared.and_then(|declared| {
                    declared
                        .args()
                        .iter()
                        .find(|arg| arg.name().as_str() == name)
                        .map(|arg| arg.ty())
                });
                (name, canon_value(schema, ty, &value))
            })
            .collect(),
    )
}

fn canon_value(schema: &Schema, ty: Option<&ResolvedType>, value: &WireValue) -> WireValue {
    match value {
        WireValue::Array(items) => WireValue::Array(
            items
                .iter()
                .map(|item| canon_value(schema, ty.filter(|ty| ty.is_list()), item))
                .collect(),
        ),
        WireValue::Map(entries) => {
            let mut ordered = entries
                .iter()
                .map(|(key, item)| {
                    let child_ty = ty.and_then(|ty| {
                        schema.get(ty.id()).and_then(|def| {
                            def.fields()
                                .iter()
                                .find(|field| field.name().as_str() == key)
                                .map(|field| field.ty().clone())
                        })
                    });
                    (key.clone(), canon_value(schema, child_ty.as_ref(), item))
                })
                .collect::<Vec<_>>();
            ordered.sort_by(|left, right| left.0.cmp(&right.0));
            WireValue::Map(ordered)
        }
        other => other.clone(),
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn ordered<'a>(schema: &Schema, parent: &Parent, fields: &'a [Selected]) -> Vec<&'a Selected> {
    let _ = (schema, parent);
    let mut fields = fields.iter().collect::<Vec<_>>();
    fields.sort_by(|left, right| {
        left.schema_name()
            .cmp(right.schema_name())
            .then_with(|| left.key().cmp(right.key()))
    });
    fields
}

fn lookup_field(schema: &Schema, parent: &Parent, name: &str) -> Option<Field> {
    let parsed = crate::exec::parse_name(name)?;
    match parent {
        Parent::Root => schema.root_method(&parsed).cloned(),
        Parent::Scope(ty) | Parent::Entity { ty, .. } => {
            let id = schema.lookup(&crate::exec::parse_name(ty)?)?;
            schema.field(id, &parsed).cloned()
        }
    }
}

fn project_loaded(field: &Field, output: Output, selected: &Selected) -> Output {
    if matches!(field.ty().list_bound(), Some(Some(_))) {
        apply_window(output, selected)
    } else {
        output
    }
}

fn enum_needs_walk(tag: &str, _body: &[(String, Output)], selected: &Selected) -> bool {
    let branch = if !selected.on().is_empty() {
        selected
            .on()
            .iter()
            .find(|(name, _)| name == tag)
            .map(|(_, branch)| branch)
    } else if let Node::Fields(children) = selected.node() {
        children.iter().find(|child| child.schema_name() == tag)
    } else {
        None
    };
    let Some(branch) = branch else {
        return false;
    };
    matches!(branch.node(), Node::Fields(_))
}

fn apply_window(output: Output, selected: &Selected) -> Output {
    let Output::List(items) = output else {
        return output;
    };
    let items = if let Some(index) = selected.at() {
        items
            .get(index as usize)
            .cloned()
            .into_iter()
            .collect::<Vec<_>>()
    } else if let Some(slice) = selected.slice() {
        items
            .into_iter()
            .skip(slice.start as usize)
            .take((slice.end - slice.start) as usize)
            .collect()
    } else {
        items
    };
    Output::List(items)
}

impl<R: Resolve, A: Authorize> Walk<'_, R, A> {
    fn project_outputs(
        &self,
        fields: &[(String, Output)],
        selected: &Selected,
        path: &str,
        ty: Option<TypeId>,
        variant: Option<&str>,
        parent: &Parent,
    ) -> WireValue {
        match selected.node() {
            Node::Leaf => WireValue::Map(
                fields
                    .iter()
                    .filter_map(|(name, output)| {
                        if let Some(error) = self.denied(ty, variant, name, parent) {
                            return Some((name.clone(), error));
                        }
                        self.render_whole(output).map(|value| (name.clone(), value))
                    })
                    .collect(),
            ),
            Node::Fields(children) => WireValue::Map(
                children
                    .iter()
                    .map(|child| {
                        let here = join_path(path, child.key());
                        let value = if let Some(message) = self.failed.get(&here) {
                            ExecError::new(ErrorCode::BadSelection, message.clone()).wire()
                        } else if let Some(error) =
                            self.denied(ty, variant, child.schema_name(), parent)
                        {
                            error
                        } else if let Some((_, output)) =
                            fields.iter().find(|(name, _)| name == child.schema_name())
                        {
                            let child_ty = self
                                .named_field(ty, variant, child.schema_name())
                                .map(|field| field.ty().id());
                            self.render_output(output, child, &here, child_ty, parent)
                        } else {
                            ExecError::new(ErrorCode::BadSelection, "unknown field").wire()
                        };
                        (child.key().to_owned(), value)
                    })
                    .collect(),
            ),
        }
    }

    fn render_output(
        &self,
        output: &Output,
        selected: &Selected,
        path: &str,
        ty: Option<TypeId>,
        parent: &Parent,
    ) -> WireValue {
        match output {
            Output::Null => WireValue::Null,
            Output::Scalar(value) => value.clone(),
            Output::Struct(fields) => self.project_struct(fields, selected, path, ty, parent),
            Output::Object { filled, .. } => {
                self.project_outputs(filled, selected, path, ty, None, parent)
            }
            Output::Enum { tag, body } => self.project_enum(tag, body, selected, path, ty, parent),
            Output::List(items) => WireValue::Array(
                items
                    .iter()
                    .map(|item| self.render_output(item, selected, path, ty, parent))
                    .collect(),
            ),
            Output::Scope => ExecError::new(ErrorCode::Internal, "scope").wire(),
            Output::Error(error) => error.wire(),
        }
    }

    fn render_whole(&self, output: &Output) -> Option<WireValue> {
        match output {
            Output::Null => Some(WireValue::Null),
            Output::Scalar(value) => Some(value.clone()),
            Output::Struct(fields) => Some(WireValue::Map(fields.clone())),
            Output::Error(error) => Some(error.wire()),
            _ => None,
        }
    }
}

fn has_error(value: &WireValue) -> bool {
    match value {
        WireValue::Map(entries) => entries
            .iter()
            .any(|(key, value)| key == "$error" || has_error(value)),
        WireValue::Array(items) => items.iter().any(has_error),
        _ => false,
    }
}
