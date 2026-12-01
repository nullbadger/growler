use std::time::Duration;

use growler::exec::{
    AllowAll, Caller, DenyFields, Engine, ExecConfig, ExecError, FieldCall, Identity,
    MemoryIdempotency, Output, Parent, Resolve,
};
use growler::schema::{Limits, Schema};
use growler::wire::{Codec, ErrorCode, Request, SelectionChecker, WireValue};

fn schema() -> Schema {
    Schema::parse(
        r#"
        object Pet { id: int @key name: string secret: string }
        $root {
          pet(id: int) -> Pet @batch
          add() -> int @mutate
          me() -> Pet?
          tags() -> list<string> @bounded(3)
        }
        "#,
        &Limits::new(),
    )
    .unwrap()
}

fn serde_json_to_wire(source: &str) -> WireValue {
    fn convert(value: &serde_json::Value) -> WireValue {
        match value {
            serde_json::Value::Null => WireValue::Null,
            serde_json::Value::Bool(value) => WireValue::Bool(*value),
            serde_json::Value::Number(value) => WireValue::Int(value.as_i64().unwrap()),
            serde_json::Value::String(value) => WireValue::Text(value.clone()),
            serde_json::Value::Array(items) => {
                WireValue::Array(items.iter().map(convert).collect())
            }
            serde_json::Value::Object(map) => WireValue::Map(
                map.iter()
                    .map(|(key, value)| (key.clone(), convert(value)))
                    .collect(),
            ),
        }
    }
    convert(&serde_json::from_str(source).unwrap())
}

#[test]
fn unknown_field_does_not_resolve_and_sibling_runs() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "pet": { "$args": { "id": 1 }, "name": true, "missing": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    assert!(!checked.is_clean());
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert_eq!(response.status(), growler::wire::Status::Partial);
    let calls = log.borrow().clone();
    assert!(calls.contains(&"pet".to_owned()), "{calls:?}");
    assert!(!calls.iter().any(|call| call == "missing"), "{calls:?}");
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("doggie"), "{rendered}");
    assert!(rendered.contains("bad_selection"), "{rendered}");
}

struct Recording<'a> {
    log: &'a std::cell::RefCell<Vec<String>>,
    hidden: bool,
}

fn exec<R: Resolve, A: growler::exec::Authorize, I: growler::exec::Idempotency>(
    engine: &mut growler::exec::Engine<R, A, I>,
    request: &Request,
    checked: &growler::wire::CheckedSelection,
    identity: &Identity,
) -> growler::wire::Response {
    growler::exec::drive(engine.execute(
        request,
        checked,
        identity,
        &growler::exec::Budget::new(10_000),
    ))
}

impl Resolve for Recording<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match (call.parent(), call.field_name()) {
            (Parent::Root, "pet") => {
                let id = call.arg("id").and_then(WireValue::as_int).unwrap_or(0);
                if self.hidden {
                    return Err(ExecError::new(ErrorCode::Forbidden, "pet"));
                }
                if id == 0 {
                    return Err(ExecError::new(ErrorCode::NotFound, "pet"));
                }
                Ok(Output::Object {
                    id: WireValue::Int(id),
                    filled: Vec::new(),
                })
            }
            (Parent::Root, "add") => Ok(Output::Scalar(WireValue::Int(1))),
            (Parent::Root, "me") => Ok(Output::Null),
            (Parent::Entity { .. }, "name") => Ok(Output::Scalar(WireValue::Text("doggie".into()))),
            (Parent::Entity { .. }, "secret") => Ok(Output::Scalar(WireValue::Text("nope".into()))),
            (Parent::Root, "tags") => {
                self.log.borrow_mut().push(format!("{:?}", call.window()));
                Ok(Output::List(vec![Output::Scalar(WireValue::Text(
                    "a".into(),
                ))]))
            }
            _ => Err(ExecError::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        self.log.borrow_mut().push(format!("batch:{}", calls.len()));
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

fn request(json: &str) -> Request {
    let codec = Codec::new(Limits::new());
    let bytes = codec.encode_value(&serde_json_to_wire(json)).unwrap();
    codec.decode_request(&bytes).unwrap()
}

#[test]
fn resolver_forbidden_is_not_rewritten() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "pet": { "$args": { "id": 1 }, "name": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: true,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("not_found"), "{rendered}");
    assert!(!log.borrow().iter().any(|call| call == "name"));
}

#[test]
fn batch_groups_aliases_in_one_wave() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": {
            "a": { "$field": "pet", "$args": { "id": 1 }, "name": true },
            "b": { "$field": "pet", "$args": { "id": 2 }, "name": true }
        } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert_eq!(response.status(), growler::wire::Status::Ok);
    assert!(
        log.borrow().iter().any(|call| call == "batch:2"),
        "{:?}",
        log.borrow()
    );
}

#[test]
fn batch_over_invocation_cap_runs_neither() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": {
            "a": { "$field": "pet", "$args": { "id": 1 }, "name": true },
            "b": { "$field": "pet", "$args": { "id": 2 }, "name": true }
        } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig {
            max_invocations: 1,
            ..ExecConfig::default()
        },
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert_eq!(response.status(), growler::wire::Status::Error);
    assert!(
        response.error().unwrap().message().contains("invocation"),
        "{}",
        response.error().unwrap().message()
    );
    assert!(log.borrow().is_empty(), "{:?}", log.borrow());
}

#[test]
fn fresh_budget_lets_later_snapshots_run() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let shared = growler::exec::Budget::new(2);
    assert_eq!(
        growler::exec::drive(engine.execute(&request, &checked, &caller, &shared)).status(),
        growler::wire::Status::Ok
    );
    assert_eq!(
        growler::exec::drive(engine.execute(&request, &checked, &caller, &shared)).status(),
        growler::wire::Status::Ok
    );
    assert_eq!(
        growler::exec::drive(engine.execute(&request, &checked, &caller, &shared)).status(),
        growler::wire::Status::Error
    );
    for _ in 0..3 {
        let budget = shared.fresh();
        assert_eq!(
            growler::exec::drive(engine.execute(&request, &checked, &caller, &budget)).status(),
            growler::wire::Status::Ok
        );
    }
}

#[test]
fn at_is_passed_as_a_window() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "tags": { "$at": 1 } } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        DenyFields::new(["secret"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let _ = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert!(
        log.borrow().iter().any(|call| call.contains("At(1)")),
        "{:?}",
        log.borrow()
    );
}

#[test]
fn denied_field_does_not_resolve() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "pet": { "$args": { "id": 1 }, "name": true, "secret": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        DenyFields::new(["secret"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert_eq!(response.status(), growler::wire::Status::Partial);
    assert!(log.borrow().iter().any(|call| call == "name"));
    assert!(!log.borrow().iter().any(|call| call == "secret"));
}

#[test]
fn null_parent_skips_children() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "me": { "name": true } } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert!(
        !log.borrow().iter().any(|call| call == "name"),
        "{:?}",
        log.borrow()
    );
    let rendered = format!("{:?}", response.data());
    assert!(
        rendered.contains("Null") || rendered.contains("null"),
        "{rendered}"
    );
}

#[test]
fn idempotent_mutate_does_not_run_twice() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request =
        request(r#"{ "v": 1, "id": "t", "idempotency": "k1", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let store = MemoryIdempotency::default();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        schema.clone(),
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        store,
        ExecConfig::default(),
    );
    let _ = exec(&mut engine, &request, &checked, &caller);
    let _ = exec(&mut engine, &request, &checked, &caller);
    let adds = log.borrow().iter().filter(|call| *call == "add").count();
    assert_eq!(adds, 1, "{:?}", log.borrow());
}

#[test]
fn idempotency_hash_ignores_selection_key_order() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let first = request(
        r#"{ "v": 1, "id": "a", "idempotency": "k", "$root": { "add": true, "me": { "name": true } } }"#,
    );
    let second = request(
        r#"{ "v": 1, "id": "b", "idempotency": "k", "$root": { "me": { "name": true }, "add": true } }"#,
    );
    let checked_first = SelectionChecker::new(&schema).check(&first).unwrap();
    let checked_second = SelectionChecker::new(&schema).check(&second).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let _ = exec(&mut engine, &first, &checked_first, &caller);
    let _ = exec(&mut engine, &second, &checked_second, &caller);
    let adds = log.borrow().iter().filter(|call| *call == "add").count();
    assert_eq!(adds, 1, "{:?}", log.borrow());
}

#[test]
fn anonymous_idempotency_is_rejected() {
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let config = ExecConfig {
        allow_anonymous: true,
        ..ExecConfig::default()
    };
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        config,
    );
    let response = exec(&mut engine, &request, &checked, &Identity::Anonymous);
    assert_eq!(response.status(), growler::wire::Status::Error);
    assert_eq!(response.error().unwrap().code(), ErrorCode::BadRequest);
    assert!(log.borrow().is_empty());
}

#[test]
fn expired_idempotency_key_runs_again() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request =
        request(r#"{ "v": 1, "id": "t", "idempotency": "k1", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::with_ttl(Duration::ZERO),
        ExecConfig::default(),
    );
    let _ = exec(&mut engine, &request, &checked, &caller);
    let _ = exec(&mut engine, &request, &checked, &caller);
    let adds = log.borrow().iter().filter(|call| *call == "add").count();
    assert_eq!(adds, 2, "{:?}", log.borrow());
}

#[test]
fn hidden_get_is_not_found_not_forbidden() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "pet": { "$args": { "id": 9 }, "name": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Hide { log: &log },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("not_found"), "{rendered}");
    assert!(!rendered.contains("forbidden"), "{rendered}");
    assert!(!log.borrow().iter().any(|call| call == "name"));
}

struct Hide<'a> {
    log: &'a std::cell::RefCell<Vec<String>>,
}

impl Resolve for Hide<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match call.field_name() {
            "pet" => Err(ExecError::new(ErrorCode::NotFound, "hidden")),
            "name" => Ok(Output::Scalar(WireValue::Text("doggie".into()))),
            _ => Err(ExecError::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn missing_caller_is_unauthorized() {
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(&mut engine, &request, &checked, &Identity::Anonymous);
    assert_eq!(response.status(), growler::wire::Status::Error);
    assert_eq!(response.error().unwrap().code(), ErrorCode::Unauthorized);
    assert!(log.borrow().is_empty());
}

#[test]
fn unbounded_at_is_not_indexed_twice() {
    let schema = Schema::parse(
        r#"
        $root { items() -> list<string> }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "items": { "$at": 2 } } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        schema,
        Windowed { log: &log },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("window"), "{rendered}");
    assert!(!rendered.contains("out_of_range"), "{rendered}");
}

#[test]
fn id_method_is_authorized() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "pet": { "$args": { "id": 1 }, "name": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        DenyFields::new(["pet"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(
        !log.borrow().iter().any(|call| call == "pet"),
        "{:?}",
        log.borrow()
    );
}

#[test]
fn filled_field_is_still_authorized() {
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "pet": { "$args": { "id": 1 }, "secret": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        schema,
        Filled { log: &log },
        DenyFields::new(["secret"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("nope"), "{rendered}");
}

#[test]
fn keyless_object_is_not_resolvable() {
    let schema = Schema::parse(
        r#"
        object Note { title: string body: string }
        $root { note() -> Note }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "note": { "body": true } } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        NoteStub,
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("not resolvable"), "{rendered}");
}

struct NoteStub;

impl Resolve for NoteStub {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        if call.field_name() == "note" {
            return Ok(Output::Object {
                id: WireValue::Null,
                filled: vec![("title".into(), Output::Scalar(WireValue::Text("hi".into())))],
            });
        }
        Err(ExecError::new(ErrorCode::BadSelection, "unknown field"))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn enum_object_field_resolves() {
    let schema = Schema::parse(
        r#"
        object Person { id: int @key name: string }
        enum State { ready checkedOut { by: Person } }
        object Book { id: int @key state: State }
        $root { book(id: int) -> Book }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "book": { "$args": { "id": 1 }, "state": { "checkedOut": { "by": { "name": true } } } } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        schema,
        EnumBook { log: &log },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("Ada"), "{rendered}");
    assert!(
        log.borrow().iter().any(|call| call == "name"),
        "{:?}",
        log.borrow()
    );
}

#[test]
fn completed_mutate_is_kept_when_a_later_resolver_stops_the_call() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(
        r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "add": true, "me": { "name": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        schema,
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = growler::exec::drive(engine.execute(
        &request,
        &checked,
        &caller,
        &growler::exec::Budget::new(1),
    ));
    assert_eq!(response.status(), growler::wire::Status::Error);
    let response = exec(&mut engine, &request, &checked, &caller);
    assert_ne!(response.status(), growler::wire::Status::Error);
    let adds = log.borrow().iter().filter(|call| *call == "add").count();
    assert_eq!(adds, 1, "{:?}", log.borrow());
}

#[test]
fn list_element_error_stays_aligned() {
    let schema = Schema::parse(
        r#"
        $root { tags() -> list<string> @bounded(3) }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "tags": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        Hole,
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("a"), "{rendered}");
    assert!(rendered.contains("not_found"), "{rendered}");
    assert!(rendered.contains("c"), "{rendered}");
}

#[test]
fn unfilled_enum_object_field_is_a_resolver() {
    let schema = Schema::parse(
        r#"
        object Person { id: int @key name: string }
        enum State { ready checkedOut { by: Person } }
        object Book { id: int @key state: State }
        $root { book(id: int) -> Book }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "book": { "$args": { "id": 1 }, "state": { "checkedOut": { "by": { "name": true } } } } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        schema,
        Unfilled { log: &log },
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("Ada"), "{rendered}");
    assert!(
        log.borrow().iter().any(|call| call == "by"),
        "{:?}",
        log.borrow()
    );
}

#[test]
fn slot_error_can_carry_details() {
    let error = ExecError::new(ErrorCode::Forbidden, "no").with_details([("field", "secret")]);
    let rendered = format!("{:?}", error.wire());
    assert!(rendered.contains("details"), "{rendered}");
    assert!(rendered.contains("secret"), "{rendered}");
}

struct Hole;

impl Resolve for Hole {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, ExecError> {
        Ok(Output::List(vec![
            Output::Scalar(WireValue::Text("a".into())),
            Output::Error(ExecError::new(ErrorCode::NotFound, "missing")),
            Output::Scalar(WireValue::Text("c".into())),
        ]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

struct Unfilled<'a> {
    log: &'a std::cell::RefCell<Vec<String>>,
}

impl Resolve for Unfilled<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match call.field_name() {
            "book" => Ok(Output::Object {
                id: WireValue::Int(1),
                filled: vec![(
                    "state".into(),
                    Output::Enum {
                        tag: "checkedOut".into(),
                        body: vec![],
                    },
                )],
            }),
            "by" => Ok(Output::Object {
                id: WireValue::Int(7),
                filled: vec![],
            }),
            "name" => Ok(Output::Scalar(WireValue::Text("Ada".into()))),
            _ => Err(ExecError::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

struct Windowed<'a> {
    log: &'a std::cell::RefCell<Vec<String>>,
}

impl Resolve for Windowed<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        self.log.borrow_mut().push(format!("{:?}", call.window()));
        Ok(Output::List(vec![Output::Scalar(WireValue::Text(
            "window".into(),
        ))]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

struct Filled<'a> {
    log: &'a std::cell::RefCell<Vec<String>>,
}

impl Resolve for Filled<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        Ok(Output::Object {
            id: WireValue::Int(1),
            filled: vec![(
                "secret".into(),
                Output::Scalar(WireValue::Text("nope".into())),
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn filled_enum_member_is_authorized() {
    let schema = Schema::parse(
        r#"
        enum State { active { secret: string } }
        object Item { id: int @key state: State }
        $root { item() -> Item }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "item": { "state": { "$on": { "active": { "secret": true } } } } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        EnumSecret,
        DenyFields::new(["secret"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("PRIVATE"), "{rendered}");
}

struct EnumSecret;

impl Resolve for EnumSecret {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        if call.field_name() == "secret" {
            return Ok(Output::Scalar(WireValue::Text("PRIVATE".into())));
        }
        Ok(Output::Object {
            id: WireValue::Int(1),
            filled: vec![(
                "state".into(),
                Output::Enum {
                    tag: "active".into(),
                    body: vec![(
                        "secret".into(),
                        Output::Scalar(WireValue::Text("PRIVATE".into())),
                    )],
                },
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn nested_struct_projection_omits_unselected_fields() {
    let schema = Schema::parse(
        r#"
        struct Inner { shown: string secret: string }
        struct Outer { inner: Inner }
        $root { outer() -> Outer }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request =
        request(r#"{ "v": 1, "id": "t", "$root": { "outer": { "inner": { "shown": true } } } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        NestedStruct,
        AllowAll,
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("yes"), "{rendered}");
    assert!(!rendered.contains("secret"), "{rendered}");
    assert!(!rendered.contains("PRIVATE"), "{rendered}");
}

struct NestedStruct;

impl Resolve for NestedStruct {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, ExecError> {
        Ok(Output::Struct(vec![(
            "inner".into(),
            WireValue::Map(vec![
                ("shown".into(), WireValue::Text("yes".into())),
                ("secret".into(), WireValue::Text("PRIVATE".into())),
            ]),
        )]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

struct EnumBook<'a> {
    log: &'a std::cell::RefCell<Vec<String>>,
}

impl Resolve for EnumBook<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match call.field_name() {
            "book" => Ok(Output::Object {
                id: WireValue::Int(1),
                filled: vec![(
                    "state".into(),
                    Output::Enum {
                        tag: "checkedOut".into(),
                        body: vec![(
                            "by".into(),
                            Output::Object {
                                id: WireValue::Int(7),
                                filled: Vec::new(),
                            },
                        )],
                    },
                )],
            }),
            "name" => Ok(Output::Scalar(WireValue::Text("Ada".into()))),
            _ => Err(ExecError::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn replay_keeps_distinct_list_parent_returns() {
    let schema = Schema::parse(
        r#"
        object Item { id: int @key write() -> int @mutate }
        $root { items() -> list<Item> @bounded(2) }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(
        r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "items": { "$slice": [0, 2], "write": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let store = MemoryIdempotency::default();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        schema.clone(),
        ListWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store.clone(),
        ExecConfig::default(),
    );
    let first = exec(&mut engine, &request, &checked, &identity);
    let rendered = format!("{:?}", first.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    let mut engine = Engine::new(
        schema,
        ListWrites {
            n: std::cell::Cell::new(10),
        },
        AllowAll,
        store,
        ExecConfig::default(),
    );
    let second = exec(&mut engine, &request, &checked, &identity);
    let rendered = format!("{:?}", second.data());
    assert!(rendered.contains("Int(1)"), "{rendered}");
    assert!(rendered.contains("Int(2)"), "{rendered}");
    assert!(!rendered.contains("Int(11)"), "{rendered}");
}

#[test]
fn nested_filled_enum_member_is_authorized() {
    let schema = Schema::parse(
        r#"
        enum Inner { shown { secret: string } }
        enum Outer { wrap { inner: Inner } }
        object Item { id: int @key state: Outer }
        $root { item() -> Item }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "item": { "state": { "$on": { "wrap": { "inner": { "$on": { "shown": { "secret": true } } } } } } } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        NestedEnumSecret,
        DenyFields::new(["secret"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("PRIVATE"), "{rendered}");
}

struct NestedEnumSecret;

impl Resolve for NestedEnumSecret {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        if call.field_name() != "item" {
            return Err(ExecError::new(ErrorCode::BadSelection, "unknown field"));
        }
        Ok(Output::Object {
            id: WireValue::Int(1),
            filled: vec![(
                "state".into(),
                Output::Enum {
                    tag: "wrap".into(),
                    body: vec![(
                        "inner".into(),
                        Output::Enum {
                            tag: "shown".into(),
                            body: vec![(
                                "secret".into(),
                                Output::Scalar(WireValue::Text("PRIVATE".into())),
                            )],
                        },
                    )],
                },
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

struct ListWrites {
    n: std::cell::Cell<i64>,
}

impl Resolve for ListWrites {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        if call.field_name() == "write" {
            self.n.set(self.n.get() + 1);
            return Ok(Output::Scalar(WireValue::Int(self.n.get())));
        }
        Ok(Output::List(vec![
            Output::Object {
                id: WireValue::Int(1),
                filled: Vec::new(),
            },
            Output::Object {
                id: WireValue::Int(2),
                filled: Vec::new(),
            },
        ]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn filled_struct_list_member_is_authorized() {
    let schema = Schema::parse(
        r#"
        struct Row { shown: string secret: string }
        enum State { active { rows: list<Row> @bounded(2) } }
        object Item { id: int @key state: State }
        $root { item() -> Item }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let request = request(
        r#"{ "v": 1, "id": "t", "$root": { "item": { "state": { "$on": { "active": { "rows": { "shown": true, "secret": true } } } } } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        schema,
        NestedListSecret,
        DenyFields::new(["secret"]),
        MemoryIdempotency::default(),
        ExecConfig::default(),
    );
    let response = exec(
        &mut engine,
        &request,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("yes"), "{rendered}");
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("PRIVATE"), "{rendered}");
}

struct NestedListSecret;

impl Resolve for NestedListSecret {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, ExecError> {
        Ok(Output::Object {
            id: WireValue::Int(1),
            filled: vec![(
                "state".into(),
                Output::Enum {
                    tag: "active".into(),
                    body: vec![(
                        "rows".into(),
                        Output::List(vec![Output::Struct(vec![
                            ("shown".into(), WireValue::Text("yes".into())),
                            ("secret".into(), WireValue::Text("PRIVATE".into())),
                        ])]),
                    )],
                },
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn replay_keeps_type_and_argument_identity() {
    let schema = Schema::parse(
        r#"
        object Pet { id: int @key write() -> int @mutate }
        object Item { id: int @key write() -> int @mutate }
        $root { pet() -> Pet item() -> Item add(n: int) -> int @mutate }
        "#,
        &Limits::new(),
    )
    .unwrap();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let both = request(
        r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "pet": { "write": true }, "item": { "write": true } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&both).unwrap();
    let store = MemoryIdempotency::default();
    let mut engine = Engine::new(
        schema.clone(),
        TypedWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store.clone(),
        ExecConfig::default(),
    );
    let first = exec(&mut engine, &both, &checked, &identity);
    let rendered = format!("{:?}", first.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    let mut engine = Engine::new(
        schema.clone(),
        TypedWrites {
            n: std::cell::Cell::new(10),
        },
        AllowAll,
        store,
        ExecConfig::default(),
    );
    let second = exec(&mut engine, &both, &checked, &identity);
    let rendered = format!("{:?}", second.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    assert!(!rendered.contains("Int(11)"), "{rendered}");

    let args = request(
        r#"{ "v": 1, "id": "a", "idempotency": "args", "$root": { "one": { "$field": "add", "$args": { "n": 1 } }, "two": { "$field": "add", "$args": { "n": 2 } } } }"#,
    );
    let checked = SelectionChecker::new(&schema).check(&args).unwrap();
    let store = MemoryIdempotency::default();
    let mut engine = Engine::new(
        schema.clone(),
        TypedWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store.clone(),
        ExecConfig::default(),
    );
    let first = exec(&mut engine, &args, &checked, &identity);
    let rendered = format!("{:?}", first.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    let mut engine = Engine::new(
        schema,
        TypedWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store,
        ExecConfig::default(),
    );
    let second = exec(&mut engine, &args, &checked, &identity);
    let rendered = format!("{:?}", second.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    assert!(!rendered.contains("Int(3)"), "{rendered}");
}

struct TypedWrites {
    n: std::cell::Cell<i64>,
}

impl Resolve for TypedWrites {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
        match (call.parent(), call.field_name()) {
            (Parent::Root, "pet") => Ok(Output::Object {
                id: WireValue::Int(1),
                filled: Vec::new(),
            }),
            (Parent::Root, "item") => Ok(Output::Object {
                id: WireValue::Int(1),
                filled: Vec::new(),
            }),
            (Parent::Entity { ty, .. }, "write") if ty == "Pet" => {
                self.n.set(self.n.get() + 1);
                Ok(Output::Scalar(WireValue::Int(1)))
            }
            (Parent::Entity { ty, .. }, "write") if ty == "Item" => {
                self.n.set(self.n.get() + 1);
                Ok(Output::Scalar(WireValue::Int(2)))
            }
            (Parent::Root, "add") => {
                let n = call.arg("n").and_then(WireValue::as_int).unwrap_or(0);
                self.n.set(self.n.get() + 1);
                Ok(Output::Scalar(WireValue::Int(n)))
            }
            _ => Err(ExecError::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn failed_mutate_that_succeeds_on_retry_is_not_run_again() {
    let schema = Schema::parse("$root { add() -> int @mutate }\n", &Limits::new()).unwrap();
    let request = request(r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let store = MemoryIdempotency::default();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let runs = std::cell::Cell::new(0u32);
    for _ in 0..3 {
        let mut engine = Engine::new(
            schema.clone(),
            Flaky { runs: &runs },
            AllowAll,
            store.clone(),
            ExecConfig::default(),
        );
        let _ = exec(&mut engine, &request, &checked, &identity);
    }
    assert_eq!(runs.get(), 2, "third call must replay");
}

struct Flaky<'a> {
    runs: &'a std::cell::Cell<u32>,
}

impl Resolve for Flaky<'_> {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, ExecError> {
        let n = self.runs.get();
        self.runs.set(n + 1);
        if n == 0 {
            return Err(ExecError::new(ErrorCode::Unavailable, "not yet"));
        }
        Ok(Output::Scalar(WireValue::Int(1)))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

#[test]
fn unsettleable_mutate_is_not_success() {
    let schema = Schema::parse("$root { add() -> int @mutate }\n", &Limits::new()).unwrap();
    let request = request(r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "add": true } }"#);
    let checked = SelectionChecker::new(&schema).check(&request).unwrap();
    let store = MemoryIdempotency::with_limits(Duration::from_secs(60), 8, 70);
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(schema, Once, AllowAll, store, ExecConfig::default());
    let response = exec(&mut engine, &request, &checked, &identity);
    assert_eq!(
        response.error().map(|error| error.code()),
        Some(ErrorCode::Unavailable)
    );
}

struct Once;

impl Resolve for Once {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, ExecError> {
        Ok(Output::Scalar(WireValue::Int(1)))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}
