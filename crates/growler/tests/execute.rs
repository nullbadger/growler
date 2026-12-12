//! The executor against hand-written resolvers and a text schema.

#![cfg(feature = "exec")]

use std::time::Duration;

use growler::exec::idempotency;
use growler::exec::{
    self, AllowAll, Caller, DenyFields, Engine, FieldCall, Identity, Output, Parent, Resolve,
};
use growler::schema::{Limits, Schema};
use growler::wire::selection;
use growler::wire::{Codec, ErrorCode, Request, Value};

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

fn serde_json_to_wire(source: &str) -> Value {
    fn convert(value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(value) => Value::Int(value.as_i64().unwrap()),
            serde_json::Value::String(value) => Value::Text(value.clone()),
            serde_json::Value::Array(items) => Value::Array(items.iter().map(convert).collect()),
            serde_json::Value::Object(map) => Value::Map(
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    assert!(!checked.is_clean());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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

fn exec<R: Resolve, A: growler::exec::Authorize, I: growler::exec::idempotency::Store>(
    engine: &mut growler::exec::Engine<R, A, I>,
    checked: &growler::wire::selection::Checked,
    identity: &Identity,
) -> growler::wire::Response {
    growler::exec::drive(engine.execute(checked, identity, &growler::exec::Budget::new(10_000)))
}

impl Resolve for Recording<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match (call.parent(), call.field_name()) {
            (Parent::Root, "pet") => {
                let id = call.arg("id").and_then(Value::as_int).unwrap_or(0);
                if self.hidden {
                    return Err(exec::Error::new(ErrorCode::Forbidden, "pet"));
                }
                if id == 0 {
                    return Err(exec::Error::new(ErrorCode::NotFound, "pet"));
                }
                Ok(Output::Object {
                    key: Some(Value::Int(id)),
                    filled: Vec::new(),
                })
            }
            (Parent::Root, "add") => Ok(Output::Scalar(Value::Int(1))),
            (Parent::Root, "me") => Ok(Output::Null),
            (Parent::Entity { .. }, "name") => Ok(Output::Scalar(Value::Text("doggie".into()))),
            (Parent::Entity { .. }, "secret") => Ok(Output::Scalar(Value::Text("nope".into()))),
            (Parent::Root, "tags") => {
                self.log.borrow_mut().push(format!("{:?}", call.window()));
                Ok(Output::List(vec![Output::Scalar(Value::Text("a".into()))]))
            }
            _ => Err(exec::Error::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: true,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config {
            max_invocations: 1,
            ..exec::Config::default()
        },
    );
    let response = exec(
        &mut engine,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    // The group does not fit, so none of it runs. The call still answers.
    assert_eq!(response.status(), growler::wire::Status::Partial);
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("too_large"), "{rendered}");
    assert!(rendered.contains("invocation"), "{rendered}");
    assert!(log.borrow().is_empty(), "{:?}", log.borrow());
}

#[test]
fn fresh_budget_lets_later_snapshots_run() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "add": true } }"#);
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let shared = growler::exec::Budget::new(2);
    assert_eq!(
        growler::exec::drive(engine.execute(&checked, &caller, &shared)).status(),
        growler::wire::Status::Ok
    );
    assert_eq!(
        growler::exec::drive(engine.execute(&checked, &caller, &shared)).status(),
        growler::wire::Status::Ok
    );
    // The shared budget is spent. The slot says so. It is not an envelope failure.
    let spent = growler::exec::drive(engine.execute(&checked, &caller, &shared));
    assert_eq!(spent.status(), growler::wire::Status::Partial);
    assert!(format!("{:?}", spent.data()).contains("too_large"));
    for _ in 0..3 {
        let budget = shared.fresh();
        assert_eq!(
            growler::exec::drive(engine.execute(&checked, &caller, &budget)).status(),
            growler::wire::Status::Ok
        );
    }
}

#[test]
fn at_is_passed_as_a_window() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "$root": { "tags": { "$at": 1 } } }"#);
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        DenyFields::new(["secret"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let _ = exec(
        &mut engine,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    assert!(
        log.borrow().iter().any(|call| call == "Some(At(1))"),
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        DenyFields::new(["secret"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let store = idempotency::Memory::default();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        store,
        exec::Config::default(),
    );
    let _ = exec(&mut engine, &checked, &caller);
    let _ = exec(&mut engine, &checked, &caller);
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
    let checked_first = selection::Checker::new(&schema).check(&first).unwrap();
    let checked_second = selection::Checker::new(&schema).check(&second).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let _ = exec(&mut engine, &checked_first, &caller);
    let _ = exec(&mut engine, &checked_second, &caller);
    let adds = log.borrow().iter().filter(|call| *call == "add").count();
    assert_eq!(adds, 1, "{:?}", log.borrow());
}

#[test]
fn anonymous_idempotency_is_rejected() {
    let schema = schema();
    let request = request(r#"{ "v": 1, "id": "t", "idempotency": "k", "$root": { "add": true } }"#);
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let config = exec::Config {
        allow_anonymous: true,
        ..exec::Config::default()
    };
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        config,
    );
    let response = exec(&mut engine, &checked, &Identity::Anonymous);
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::with_ttl(Duration::ZERO),
        exec::Config::default(),
    );
    let _ = exec(&mut engine, &checked, &caller);
    let _ = exec(&mut engine, &checked, &caller);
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Hide { log: &log },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match call.field_name() {
            "pet" => Err(exec::Error::new(ErrorCode::NotFound, "hidden")),
            "name" => Ok(Output::Scalar(Value::Text("doggie".into()))),
            _ => Err(exec::Error::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(&mut engine, &checked, &Identity::Anonymous);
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        Windowed { log: &log },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        DenyFields::new(["pet"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        Filled { log: &log },
        DenyFields::new(["secret"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        NoteStub,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    // A keyless object must be returned in full. Leaving a field out is the
    // server's mistake, so the slot is `internal`, and the filled field still renders.
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("internal"), "{rendered}");
    assert!(!rendered.contains("bad_selection"), "{rendered}");
}

struct NoteStub;

impl Resolve for NoteStub {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        if call.field_name() == "note" {
            return Ok(Output::Object {
                key: None,
                filled: vec![("title".into(), Output::Scalar(Value::Text("hi".into())))],
            });
        }
        Err(exec::Error::new(ErrorCode::BadSelection, "unknown field"))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        EnumBook { log: &log },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        Recording {
            log: &log,
            hidden: false,
        },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response =
        growler::exec::drive(engine.execute(&checked, &caller, &growler::exec::Budget::new(1)));
    // The budget ran out after `add`. The write is reported, not hidden behind an envelope failure.
    assert_eq!(response.status(), growler::wire::Status::Partial);
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("(\"add\", Int(1))"), "{rendered}");
    assert!(rendered.contains("too_large"), "{rendered}");
    let response = exec(&mut engine, &checked, &caller);
    assert_eq!(response.status(), growler::wire::Status::Ok);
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Hole,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let log = std::cell::RefCell::new(Vec::new());
    let mut engine = Engine::new(
        Unfilled { log: &log },
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    let error = exec::Error::new(ErrorCode::Forbidden, "no").with_details([("field", "secret")]);
    let rendered = format!("{:?}", error.wire());
    assert!(rendered.contains("details"), "{rendered}");
    assert!(rendered.contains("secret"), "{rendered}");
}

struct Hole;

impl Resolve for Hole {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, exec::Error> {
        Ok(Output::List(vec![
            Output::Scalar(Value::Text("a".into())),
            Output::Error(exec::Error::new(ErrorCode::NotFound, "missing")),
            Output::Scalar(Value::Text("c".into())),
        ]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match call.field_name() {
            "book" => Ok(Output::Object {
                key: Some(Value::Int(1)),
                filled: vec![(
                    "state".into(),
                    Output::Enum {
                        tag: "checkedOut".into(),
                        body: vec![],
                    },
                )],
            }),
            "by" => Ok(Output::Object {
                key: Some(Value::Int(7)),
                filled: vec![],
            }),
            "name" => Ok(Output::Scalar(Value::Text("Ada".into()))),
            _ => Err(exec::Error::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.log.borrow_mut().push(format!("{:?}", call.window()));
        Ok(Output::List(vec![Output::Scalar(Value::Text(
            "window".into(),
        ))]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        Ok(Output::Object {
            key: Some(Value::Int(1)),
            filled: vec![("secret".into(), Output::Scalar(Value::Text("nope".into())))],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        EnumSecret,
        DenyFields::new(["secret"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("PRIVATE"), "{rendered}");
}

struct EnumSecret;

impl Resolve for EnumSecret {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        if call.field_name() == "secret" {
            return Ok(Output::Scalar(Value::Text("PRIVATE".into())));
        }
        Ok(Output::Object {
            key: Some(Value::Int(1)),
            filled: vec![(
                "state".into(),
                Output::Enum {
                    tag: "active".into(),
                    body: vec![(
                        "secret".into(),
                        Output::Scalar(Value::Text("PRIVATE".into())),
                    )],
                },
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        NestedStruct,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, exec::Error> {
        Ok(Output::Struct(vec![(
            "inner".into(),
            Value::Map(vec![
                ("shown".into(), Value::Text("yes".into())),
                ("secret".into(), Value::Text("PRIVATE".into())),
            ]),
        )]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.log.borrow_mut().push(call.field_name().to_owned());
        match call.field_name() {
            "book" => Ok(Output::Object {
                key: Some(Value::Int(1)),
                filled: vec![(
                    "state".into(),
                    Output::Enum {
                        tag: "checkedOut".into(),
                        body: vec![(
                            "by".into(),
                            Output::Object {
                                key: Some(Value::Int(7)),
                                filled: Vec::new(),
                            },
                        )],
                    },
                )],
            }),
            "name" => Ok(Output::Scalar(Value::Text("Ada".into()))),
            _ => Err(exec::Error::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let store = idempotency::Memory::default();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(
        ListWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store.clone(),
        exec::Config::default(),
    );
    let first = exec(&mut engine, &checked, &identity);
    let rendered = format!("{:?}", first.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    let mut engine = Engine::new(
        ListWrites {
            n: std::cell::Cell::new(10),
        },
        AllowAll,
        store,
        exec::Config::default(),
    );
    let second = exec(&mut engine, &checked, &identity);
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        NestedEnumSecret,
        DenyFields::new(["secret"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
    );
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("forbidden"), "{rendered}");
    assert!(!rendered.contains("PRIVATE"), "{rendered}");
}

struct NestedEnumSecret;

impl Resolve for NestedEnumSecret {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        if call.field_name() != "item" {
            return Err(exec::Error::new(ErrorCode::BadSelection, "unknown field"));
        }
        Ok(Output::Object {
            key: Some(Value::Int(1)),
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
                                Output::Scalar(Value::Text("PRIVATE".into())),
                            )],
                        },
                    )],
                },
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        if call.field_name() == "write" {
            self.n.set(self.n.get() + 1);
            return Ok(Output::Scalar(Value::Int(self.n.get())));
        }
        Ok(Output::List(vec![
            Output::Object {
                key: Some(Value::Int(1)),
                filled: Vec::new(),
            },
            Output::Object {
                key: Some(Value::Int(2)),
                filled: Vec::new(),
            },
        ]))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        NestedListSecret,
        DenyFields::new(["secret"]),
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec(
        &mut engine,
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
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, exec::Error> {
        Ok(Output::Object {
            key: Some(Value::Int(1)),
            filled: vec![(
                "state".into(),
                Output::Enum {
                    tag: "active".into(),
                    body: vec![(
                        "rows".into(),
                        Output::List(vec![Output::Struct(vec![
                            ("shown".into(), Value::Text("yes".into())),
                            ("secret".into(), Value::Text("PRIVATE".into())),
                        ])]),
                    )],
                },
            )],
        })
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&both).unwrap();
    let store = idempotency::Memory::default();
    let mut engine = Engine::new(
        TypedWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store.clone(),
        exec::Config::default(),
    );
    let first = exec(&mut engine, &checked, &identity);
    let rendered = format!("{:?}", first.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    let mut engine = Engine::new(
        TypedWrites {
            n: std::cell::Cell::new(10),
        },
        AllowAll,
        store,
        exec::Config::default(),
    );
    let second = exec(&mut engine, &checked, &identity);
    let rendered = format!("{:?}", second.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    assert!(!rendered.contains("Int(11)"), "{rendered}");

    let args = request(
        r#"{ "v": 1, "id": "a", "idempotency": "args", "$root": { "one": { "$field": "add", "$args": { "n": 1 } }, "two": { "$field": "add", "$args": { "n": 2 } } } }"#,
    );
    let checked = selection::Checker::new(&schema).check(&args).unwrap();
    let store = idempotency::Memory::default();
    let mut engine = Engine::new(
        TypedWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store.clone(),
        exec::Config::default(),
    );
    let first = exec(&mut engine, &checked, &identity);
    let rendered = format!("{:?}", first.data());
    assert!(
        rendered.contains("Int(1)") && rendered.contains("Int(2)"),
        "{rendered}"
    );
    let mut engine = Engine::new(
        TypedWrites {
            n: std::cell::Cell::new(0),
        },
        AllowAll,
        store,
        exec::Config::default(),
    );
    let second = exec(&mut engine, &checked, &identity);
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
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        match (call.parent(), call.field_name()) {
            (Parent::Root, "pet") => Ok(Output::Object {
                key: Some(Value::Int(1)),
                filled: Vec::new(),
            }),
            (Parent::Root, "item") => Ok(Output::Object {
                key: Some(Value::Int(1)),
                filled: Vec::new(),
            }),
            (Parent::Entity { ty, .. }, "write") if ty == "Pet" => {
                self.n.set(self.n.get() + 1);
                Ok(Output::Scalar(Value::Int(1)))
            }
            (Parent::Entity { ty, .. }, "write") if ty == "Item" => {
                self.n.set(self.n.get() + 1);
                Ok(Output::Scalar(Value::Int(2)))
            }
            (Parent::Root, "add") => {
                let n = call.arg("n").and_then(Value::as_int).unwrap_or(0);
                self.n.set(self.n.get() + 1);
                Ok(Output::Scalar(Value::Int(n)))
            }
            _ => Err(exec::Error::new(ErrorCode::BadSelection, "unknown field")),
        }
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let store = idempotency::Memory::default();
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let runs = std::cell::Cell::new(0u32);
    for _ in 0..3 {
        let mut engine = Engine::new(
            Flaky { runs: &runs },
            AllowAll,
            store.clone(),
            exec::Config::default(),
        );
        let _ = exec(&mut engine, &checked, &identity);
    }
    assert_eq!(runs.get(), 2, "third call must replay");
}

struct Flaky<'a> {
    runs: &'a std::cell::Cell<u32>,
}

impl Resolve for Flaky<'_> {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, exec::Error> {
        let n = self.runs.get();
        self.runs.set(n + 1);
        if n == 0 {
            return Err(exec::Error::new(ErrorCode::Unavailable, "not yet"));
        }
        Ok(Output::Scalar(Value::Int(1)))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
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
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let store = idempotency::Memory::with_limits(Duration::from_secs(60), 8, 70);
    let identity = Identity::Caller(Caller::new("ada").unwrap());
    let mut engine = Engine::new(Once, AllowAll, store, exec::Config::default());
    let response = exec(&mut engine, &checked, &identity);
    assert_eq!(
        response.error().map(|error| error.code()),
        Some(ErrorCode::Unavailable)
    );
}

struct Once;

impl Resolve for Once {
    async fn resolve(&mut self, _call: &FieldCall) -> Result<Output, exec::Error> {
        Ok(Output::Scalar(Value::Int(1)))
    }

    async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
        let mut out = Vec::new();
        for call in calls {
            out.push(self.resolve(call).await);
        }
        out
    }
}

/// A store written outside the package, against the public trait alone. It
/// keeps one record per caller and token, and remembers who holds it.
#[derive(Clone, Default)]
struct Shelf {
    records: std::sync::Arc<std::sync::Mutex<Records>>,
}

#[derive(Default)]
struct Records {
    claims: u64,
    settles: u64,
    held: std::collections::HashMap<(String, String), Record>,
}

struct Record {
    hash: String,
    holder: Option<u64>,
    returns: std::collections::HashMap<String, Output>,
}

impl idempotency::Store for Shelf {
    fn claim(&self, key: &idempotency::Key) -> idempotency::Lookup {
        let mut records = self.records.lock().unwrap();
        records.claims += 1;
        let id = records.claims;
        let place = (key.caller().to_owned(), key.token().to_owned());
        let record = records.held.entry(place.clone()).or_insert_with(|| Record {
            hash: key.hash().to_owned(),
            holder: None,
            returns: Default::default(),
        });
        if record.hash != key.hash() {
            return idempotency::Lookup::Conflict;
        }
        if record.holder.is_some() {
            return idempotency::Lookup::InFlight;
        }
        record.holder = Some(id);
        let shelf = self.clone();
        idempotency::Lookup::Claimed {
            claim: idempotency::Claim::new(move |returns| {
                let mut records = shelf.records.lock().unwrap();
                records.settles += 1;
                let record = records.held.get_mut(&place).ok_or(idempotency::NotStored)?;
                if record.holder != Some(id) {
                    return Err(idempotency::NotStored);
                }
                record.holder = None;
                record.returns.extend(returns);
                if record.returns.is_empty() {
                    records.held.remove(&place);
                }
                Ok(())
            }),
            returns: record.returns.clone(),
        }
    }
}

/// The store is a trait an embedder can implement: the engine claims a key
/// once per call and settles it once, and a retry is answered from the store.
#[test]
fn the_engine_runs_on_a_store_written_against_the_public_trait() {
    let log = std::cell::RefCell::new(Vec::new());
    let schema = schema();
    let shelf = Shelf::default();
    let caller = Identity::Caller(Caller::new("ada").unwrap());
    let run = |envelope: &str| {
        let request = request(envelope);
        let checked = selection::Checker::new(&schema).check(&request).unwrap();
        let recording = Recording {
            log: &log,
            hidden: false,
        };
        let mut engine = Engine::new(recording, AllowAll, shelf.clone(), exec::Config::default());
        exec(&mut engine, &checked, &caller)
    };
    let write = r#"{ "v": 1, "id": "t", "idempotency": "k1", "$root": { "add": true } }"#;
    let first = run(write);
    let again = run(write);
    assert_eq!(first.status(), growler::wire::Status::Ok);
    assert_eq!(first.data(), again.data());
    assert_eq!(*log.borrow(), ["add"]);
    // The same key with another selection is a conflict, and claims nothing.
    let other =
        r#"{ "v": 1, "id": "t", "idempotency": "k1", "$root": { "add": true, "me": true } }"#;
    let conflict = run(other);
    assert_eq!(conflict.error().unwrap().code(), ErrorCode::Conflict);
    // A call without a key does not touch the store.
    let _ = run(r#"{ "v": 1, "id": "t", "$root": { "add": true } }"#);
    let records = shelf.records.lock().unwrap();
    assert_eq!((records.claims, records.settles), (3, 2));
    assert!(records.held.values().all(|record| record.holder.is_none()));
    assert_eq!(*log.borrow(), ["add", "add"]);
}
