//! The code-first path: Rust types and `#[object]` impls, through the registered resolver.

#![cfg(feature = "macros")]

use std::sync::atomic::{AtomicU32, Ordering};

use growler::exec::idempotency;
use growler::exec::{self, AllowAll, Budget, Caller, Identity, Registered, Timestamp};
use growler::wire::selection;
use growler::wire::{Codec, Status, Value};
use growler::{object, Ctx, Engine, GrowlType, Limits};

static LOADS: AtomicU32 = AtomicU32::new(0);
/// Serializes the tests that read `LOADS`.
static LOADS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A built-in scalar under another name.
#[derive(GrowlType, Clone, Debug, PartialEq)]
#[growl(scalar)]
struct Sku(String);

type Count = i32;

#[derive(GrowlType, Clone, Default, Debug, PartialEq)]
#[growl(name = "Label")]
struct Sticker {
    text: String,
    weight_g: f32,
    #[growl(bounded = 3)]
    colors: Vec<String>,
}

#[derive(GrowlType, Clone, Copy, Debug, PartialEq)]
enum Grade {
    #[growl(name = "fresh")]
    Fresh,
    #[growl(name = "aged")]
    Aged,
}

#[derive(GrowlType, Clone, Debug, PartialEq)]
enum Status_ {
    #[growl(name = "idle")]
    Idle,
    #[growl(name = "busy")]
    Busy {
        #[growl(bounded = 4)]
        jobs: Vec<String>,
        since: Timestamp,
    },
}

#[derive(GrowlType, Clone, Debug)]
#[growl(object)]
struct Worker {
    #[growl(key)]
    id: i64,
    name: String,
    shift: Count,
    badge: u16,
    sku: Sku,
    grade: Grade,
    status: Status_,
    sticker: Option<Sticker>,
    started: Timestamp,
    /// Not part of the API. A field resolver sees its default.
    #[growl(skip)]
    cache: Vec<u8>,
}

#[object]
impl Worker {
    /// `&self` is the record the parent returned. Nothing is loaded again.
    #[growl(field)]
    async fn shout(&self, _ctx: &Ctx<'_>) -> Result<String, exec::Error> {
        Ok(format!("{}!", self.name.to_uppercase()))
    }

    #[growl(field)]
    async fn double_shift(&self) -> Count {
        self.shift * 2
    }

    async fn greet(
        &self,
        _ctx: &Ctx<'_>,
        #[growl(default = "say \"hi\"")] phrase: String,
        #[growl(default = -2)] offset: i32,
        #[growl(default = 1.5)] scale: f64,
        #[growl(default = true)] loud: Option<bool>,
        note: Option<String>,
    ) -> Result<String, exec::Error> {
        Ok(format!(
            "{phrase}|{offset}|{scale}|{loud:?}|{note:?}|{}|{}",
            self.name,
            self.cache.len()
        ))
    }

    #[growl(skip)]
    async fn resolve(_ctx: &Ctx<'_>, id: i64) -> Result<Self, exec::Error> {
        LOADS.fetch_add(1, Ordering::SeqCst);
        Ok(worker(id))
    }
}

/// Data without a key and without resolvers: returned in full.
#[derive(GrowlType, Clone)]
#[growl(object)]
struct Page {
    total: i64,
    #[growl(bounded = 8)]
    workers: Vec<Worker>,
}

#[derive(GrowlType)]
#[growl(object)]
struct Workers;

#[object]
impl Workers {
    #[growl(batch)]
    async fn get(&self, _ctx: &Ctx<'_>, id: i64) -> Result<Worker, exec::Error> {
        if id == 0 {
            return Err(exec::Error::new(exec::ErrorCode::NotFound, "worker"));
        }
        Ok(worker(id))
    }

    async fn maybe(&self, id: i64) -> Option<Worker> {
        (id > 0).then(|| worker(id))
    }

    #[growl(bounded = 8)]
    async fn tags(&self) -> Result<Option<Vec<String>>, exec::Error> {
        Ok(Some(vec!["a".into(), "b".into()]))
    }

    #[growl(bounded = 8)]
    async fn mixed(&self) -> Vec<Result<Worker, exec::Error>> {
        vec![
            Ok(worker(1)),
            Err(exec::Error::new(exec::ErrorCode::NotFound, "worker")),
        ]
    }

    async fn page(&self) -> Page {
        Page {
            total: 2,
            workers: vec![worker(1), worker(2)],
        }
    }

    #[growl(mutate)]
    async fn relabel(
        &self,
        id: i64,
        sticker: Sticker,
        grade: Grade,
        sku: Sku,
    ) -> Result<Worker, exec::Error> {
        Ok(Worker {
            sticker: Some(sticker),
            grade,
            sku,
            ..worker(id)
        })
    }
}

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn workers(&self) -> Workers {
        Workers
    }
}

fn worker(id: i64) -> Worker {
    Worker {
        id,
        name: format!("w{id}"),
        shift: 4,
        badge: 7,
        sku: Sku("sku-1".into()),
        grade: Grade::Aged,
        status: Status_::Busy {
            jobs: vec!["a".into(), "b".into(), "c".into()],
            since: Timestamp(1_700_000_000_000),
        },
        sticker: Some(Sticker {
            text: "fragile".into(),
            weight_g: 2.5,
            colors: vec!["red".into()],
        }),
        started: Timestamp(1_700_000_000_000),
        cache: vec![1, 2, 3],
    }
}

fn json(source: &str) -> Value {
    fn convert(value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(value) => match value.as_i64() {
                Some(int) => Value::Int(int),
                None => Value::Float(value.as_f64().unwrap()),
            },
            serde_json::Value::String(value) => Value::Text(value.clone()),
            serde_json::Value::Array(items) => Value::Array(items.iter().map(convert).collect()),
            serde_json::Value::Object(map) => Value::Map(
                map.iter()
                    .map(|(key, value)| (key.clone(), convert(value)))
                    .collect(),
            ),
        }
    }
    convert(&serde_json::from_str(source).expect("json"))
}

fn call(root: &str) -> growler::wire::Response {
    let schema = growler::Schema::registered(&Limits::new()).expect("schema");
    let codec = Codec::new(Limits::new());
    let bytes = codec
        .encode_value(&json(&format!(r#"{{"v":1,"id":"t","$root":{root}}}"#)))
        .unwrap();
    let request = codec.decode_request(&bytes).unwrap();
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        Registered,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    exec::drive(engine.execute(
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
        &Budget::new(10_000),
    ))
}

fn at<'a>(response: &'a growler::wire::Response, path: &[&str]) -> &'a Value {
    let mut value = response.data().expect("data");
    for step in path {
        value = match value {
            Value::Map(_) => value
                .map_get(step)
                .unwrap_or_else(|| panic!("no key `{step}` in {value:?}")),
            Value::Array(items) => &items[step.parse::<usize>().unwrap()],
            other => panic!("cannot step `{step}` into {other:?}"),
        };
    }
    value
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

#[test]
fn the_schema_is_what_the_types_say() {
    let printed = growler::Schema::registered(&Limits::new()).unwrap().print();
    for line in [
        "scalar Sku = string",
        "enum Grade {\n  fresh\n  aged\n}",
        "  busy { jobs: list<string> @bounded(4), since: timestamp }",
        "struct Label {\n  text: string\n  weightG: float\n  colors: list<string> @bounded(3)\n}",
        "  id: int @key",
        "  shift: int",
        "  badge: int",
        "  sku: Sku",
        "  sticker: Label?",
        "  started: timestamp",
        "  shout: string",
        "  doubleShift: int",
        r#"  greet(phrase: string = "say \"hi\"", offset: int = -2, scale: float = 1.5, loud: bool? = true, note: string?) -> string"#,
        "  get(id: int) -> Worker @batch",
        "  maybe(id: int) -> Worker?",
        "  tags() -> list<string>? @bounded(8)",
        "  mixed() -> list<Worker> @bounded(8)",
        "  relabel(id: int, sticker: Label, grade: Grade, sku: Sku) -> Worker @mutate",
        "$root {\n  workers() -> Workers\n}",
    ] {
        assert!(printed.contains(line), "missing `{line}` in:\n{printed}");
    }
    // A skipped field and the root receiver are not part of the API.
    assert!(!printed.contains("cache"), "{printed}");
    assert!(!printed.contains("object Root"), "{printed}");
    // Name order, so two builds print the same text.
    let objects = printed
        .lines()
        .filter_map(|line| line.strip_prefix("object "))
        .collect::<Vec<_>>();
    let mut sorted = objects.clone();
    sorted.sort();
    assert_eq!(objects, sorted);
}

#[test]
fn a_field_resolver_gets_the_parent_record_as_self() {
    let _guard = LOADS_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    LOADS.store(0, Ordering::SeqCst);
    let response = call(
        r#"{"workers":{"get":{"$args":{"id":3},"shout":true,"doubleShift":true,"a":{"$field":"shout"},"name":true}}}"#,
    );
    assert_eq!(response.status(), Status::Ok, "{:?}", response.data());
    let worker = ["$root", "workers", "get"];
    assert_eq!(
        at(&response, &[&worker[..], &["shout"]].concat()),
        &text("W3!")
    );
    assert_eq!(
        at(&response, &[&worker[..], &["doubleShift"]].concat()),
        &Value::Int(8)
    );
    // Three resolver fields, and the parent was not loaded again for any of them.
    assert_eq!(LOADS.load(Ordering::SeqCst), 0);
}

#[test]
fn defaults_come_from_the_schema() {
    let response = call(r#"{"workers":{"get":{"$args":{"id":1},"greet":true}}}"#);
    assert_eq!(
        at(&response, &["$root", "workers", "get", "greet"]),
        // A skipped field is not carried into a field resolver.
        &text("say \"hi\"|-2|1.5|Some(true)|None|w1|0")
    );
    let response = call(
        r#"{"workers":{"get":{"$args":{"id":1},"greet":{"$args":{"phrase":"yo","offset":5,"scale":2,"loud":null,"note":"n"}}}}}"#,
    );
    assert_eq!(
        at(&response, &["$root", "workers", "get", "greet"]),
        &text("yo|5|2|None|Some(\"n\")|w1|0")
    );
}

#[test]
fn values_keep_their_schema_types() {
    let response = call(
        r#"{"workers":{"get":{"$args":{"id":1},"sku":true,"grade":true,"started":true,"badge":true,"sticker":true,"status":{"$on":{"busy":{"jobs":{"$slice":[1,3]},"since":true}}}}}}"#,
    );
    let worker = |key: &str| at(&response, &["$root", "workers", "get", key]).clone();
    assert_eq!(worker("sku"), text("sku-1"));
    assert_eq!(worker("grade"), text("aged"));
    assert_eq!(worker("started"), Value::Int(1_700_000_000_000));
    assert_eq!(worker("badge"), Value::Int(7));
    assert_eq!(
        worker("sticker"),
        Value::Map(vec![
            ("text".into(), text("fragile")),
            ("weightG".into(), Value::Float(2.5)),
            ("colors".into(), Value::Array(vec![text("red")])),
        ])
    );
    assert_eq!(
        at(
            &response,
            &["$root", "workers", "get", "status", "busy", "jobs"]
        ),
        &Value::Array(vec![text("b"), text("c")])
    );
}

#[test]
fn optional_and_fallible_returns() {
    let response = call(
        r#"{"workers":{"none":{"$field":"maybe","$args":{"id":0},"name":true},"some":{"$field":"maybe","$args":{"id":2},"name":true},"tags":true,"mixed":{"name":true},"page":{"total":true,"workers":{"$at":1,"name":true}}}}"#,
    );
    let workers = |key: &str| at(&response, &["$root", "workers", key]).clone();
    assert_eq!(workers("none"), Value::Null);
    assert_eq!(
        at(&response, &["$root", "workers", "some", "name"]),
        &text("w2")
    );
    assert_eq!(workers("tags"), Value::Array(vec![text("a"), text("b")]));
    assert_eq!(
        at(&response, &["$root", "workers", "mixed", "0", "name"]),
        &text("w1")
    );
    assert!(at(&response, &["$root", "workers", "mixed", "1"])
        .map_get("$error")
        .is_some());
    assert_eq!(
        at(&response, &["$root", "workers", "page", "workers", "name"]),
        &text("w2")
    );
}

#[test]
fn arguments_decode_into_the_declared_types() {
    let response = call(
        r#"{"workers":{"relabel":{"$args":{"id":9,"sticker":{"text":"new","weightG":1,"colors":["a","b"]},"grade":"fresh","sku":"sku-9"},"sticker":true,"grade":true,"sku":true}}}"#,
    );
    assert_eq!(response.status(), Status::Ok, "{:?}", response.data());
    let worker = |key: &str| at(&response, &["$root", "workers", "relabel", key]).clone();
    assert_eq!(worker("grade"), text("fresh"));
    assert_eq!(worker("sku"), text("sku-9"));
    assert_eq!(
        worker("sticker").map_get("weightG"),
        Some(&Value::Float(1.0))
    );
    // A bounded list in an input struct is held to its bound.
    let response = call(
        r#"{"workers":{"relabel":{"$args":{"id":9,"sticker":{"text":"new","weightG":1,"colors":["a","b","c","d"]},"grade":"fresh","sku":"s"},"grade":true}}}"#,
    );
    assert!(at(&response, &["$root", "workers", "relabel"])
        .map_get("$error")
        .is_some());
}

#[test]
fn a_bare_key_falls_back_to_resolve() {
    // A hand-written resolver may return only the key. The macro then calls `resolve`.
    use growler::exec::{FieldCall, Output, Resolve};
    struct KeyOnly;
    impl Resolve for KeyOnly {
        async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
            match call.field_name() {
                "workers" => Ok(Output::Scope),
                "get" => Ok(Output::Object {
                    key: Some(Value::Int(5)),
                    filled: Vec::new(),
                }),
                _ => exec::Registered.resolve(call).await,
            }
        }
    }
    let _guard = LOADS_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    LOADS.store(0, Ordering::SeqCst);
    let schema = growler::Schema::registered(&Limits::new()).unwrap();
    let codec = Codec::new(Limits::new());
    let bytes = codec
        .encode_value(&json(
            r#"{"v":1,"id":"t","$root":{"workers":{"get":{"$args":{"id":5},"shout":true}}}}"#,
        ))
        .unwrap();
    let request = codec.decode_request(&bytes).unwrap();
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    let mut engine = Engine::new(
        KeyOnly,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = exec::drive(engine.execute(
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
        &Budget::new(100),
    ));
    assert_eq!(
        at(&response, &["$root", "workers", "get", "shout"]),
        &text("W5!")
    );
    assert_eq!(LOADS.load(Ordering::SeqCst), 1);
}
