//! Guarantees the documents state outright. Each test here failed before 0.2.

#![cfg(feature = "exec")]

use std::cell::{Cell, RefCell};

use growler::exec::idempotency;
use growler::exec::{
    self, AllowAll, Budget, Caller, DenyFields, Engine, FieldCall, Identity, Output, Parent,
    Resolve, Window,
};
use growler::schema::{Limits, Schema};
use growler::wire::selection::{self, Slice};
use growler::wire::{Codec, ErrorCode, Request, Response, Status, Value};

struct Func<F>(F);

impl<F> Resolve for Func<F>
where
    F: FnMut(&FieldCall) -> Result<Output, exec::Error>,
{
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        (self.0)(call)
    }
}

fn schema(source: &str) -> Schema {
    Schema::parse(source, &Limits::new()).expect("schema")
}

fn json(source: &str) -> Value {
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
    convert(&serde_json::from_str(source).expect("json"))
}

fn decode(value: &Value) -> Result<Request, growler::wire::Error> {
    let codec = Codec::new(Limits::new());
    codec.decode_request(&codec.encode_value(value).expect("encode"))
}

fn request(root: &str) -> Request {
    decode(&json(&format!(r#"{{"v":1,"id":"t","$root":{root}}}"#))).expect("request")
}

fn check(schema: &Schema, request: &Request) -> selection::Checked {
    selection::Checker::new(schema)
        .check(request)
        .expect("check")
}

fn messages(checked: &selection::Checked) -> Vec<String> {
    checked
        .slots()
        .iter()
        .map(|slot| format!("{}: {}", slot.path(), slot.message()))
        .collect()
}

fn ada() -> Identity {
    Identity::Caller(Caller::new("ada").unwrap())
}

fn run<R: Resolve, A: growler::exec::Authorize>(
    schema: &Schema,
    resolver: R,
    authorizer: A,
    request: &Request,
) -> Response {
    let checked = check(schema, request);
    let mut engine = Engine::new(
        resolver,
        authorizer,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    growler::exec::drive(engine.execute(&checked, &ada(), &Budget::new(100_000)))
}

/// Follow keys and list indexes into the response data.
fn at<'a>(response: &'a Response, path: &[&str]) -> &'a Value {
    let mut value = response.data().expect("data");
    for step in path {
        value = match value {
            Value::Map(entries) => entries
                .iter()
                .find(|(key, _)| key == step)
                .map(|(_, value)| value)
                .unwrap_or_else(|| panic!("no key `{step}` in {value:?}")),
            Value::Array(items) => &items[step.parse::<usize>().expect("index")],
            other => panic!("cannot step `{step}` into {other:?}"),
        };
    }
    value
}

fn error_code(value: &Value) -> Option<&str> {
    value.map_get("$error")?.map_get("code")?.as_text()
}

fn text(value: &str) -> Output {
    Output::Scalar(Value::Text(value.into()))
}

const LIBRARY: &str = r#"
    object Person { id: int @key name: string friends: list<Person> wipe() -> int @mutate }
    enum State { ready checkedOut { by: Person } }
    object Book { id: int @key state: State }
    $root { book(id: int) -> Book }
"#;

fn library<'a>(
    log: &'a RefCell<Vec<String>>,
) -> Func<impl FnMut(&FieldCall) -> Result<Output, exec::Error> + 'a> {
    Func(move |call: &FieldCall| {
        log.borrow_mut()
            .push(format!("{} {:?}", call.field_name(), call.window()));
        match (call.parent(), call.field_name()) {
            (Parent::Root, "book") => {
                call.ctx().watch(b"book");
                Ok(Output::Object {
                    key: Some(Value::Int(1)),
                    filled: vec![(
                        "state".into(),
                        Output::Enum {
                            tag: "checkedOut".into(),
                            body: vec![(
                                "by".into(),
                                Output::Object {
                                    key: Some(Value::Int(7)),
                                    filled: vec![("name".into(), text("Ada"))],
                                },
                            )],
                        },
                    )],
                })
            }
            (Parent::Entity { .. }, "friends") => {
                let rows = call.window().map_or(5_000, Window::limit).min(5_000);
                Ok(Output::List(
                    (0..rows as i64)
                        .map(|id| Output::Object {
                            key: Some(Value::Int(id)),
                            filled: vec![("name".into(), text("friend"))],
                        })
                        .collect(),
                ))
            }
            (Parent::Entity { .. }, "wipe") => Ok(Output::Scalar(Value::Int(1))),
            other => panic!("unexpected call {other:?}"),
        }
    })
}

/// B2. Path access into a data enum is checked exactly like `$on`.
#[test]
fn variant_path_access_is_checked() {
    let schema = schema(LIBRARY);
    for form in [
        r#"{"book":{"$args":{"id":1},"state":{"$on":{"checkedOut":{"by":{"friends":SELECTION}}}}}}"#,
        r#"{"book":{"$args":{"id":1},"state":{"checkedOut":{"by":{"friends":SELECTION}}}}}"#,
    ] {
        let slot = ["$root", "book", "state", "checkedOut", "by", "friends"];

        // A slice longer than the maximum never reaches the resolver.
        let log = RefCell::new(Vec::new());
        let long = request(&form.replace("SELECTION", r#"{"$slice":[0,100000],"name":true}"#));
        let response = run(&schema, library(&log), AllowAll, &long);
        assert_eq!(
            error_code(at(&response, &slot)),
            Some("bad_selection"),
            "{form}"
        );
        assert!(
            !log.borrow().iter().any(|call| call.starts_with("friends")),
            "{form}"
        );

        // An unbounded list without a window never reaches the resolver.
        let log = RefCell::new(Vec::new());
        let open = request(&form.replace("SELECTION", r#"{"name":true}"#));
        let response = run(&schema, library(&log), AllowAll, &open);
        assert_eq!(
            error_code(at(&response, &slot)),
            Some("bad_selection"),
            "{form}"
        );
        assert!(
            !log.borrow().iter().any(|call| call.starts_with("friends")),
            "{form}"
        );

        // A legal window is passed through as given.
        let log = RefCell::new(Vec::new());
        let legal = request(&form.replace("SELECTION", r#"{"$slice":[0,3],"name":true}"#));
        let response = run(&schema, library(&log), AllowAll, &legal);
        assert_eq!(response.status(), Status::Ok, "{form}");
        assert!(matches!(at(&response, &slot), Value::Array(items) if items.len() == 3));
        let window = Slice::new(0, 3).map(Window::Slice);
        assert!(log.borrow().contains(&format!("friends {window:?}")));
    }
}

#[test]
fn a_live_request_cannot_reach_a_mutate_through_a_variant_path() {
    let schema = schema(LIBRARY);
    for root in [
        r#"{"book":{"$args":{"id":1},"state":{"$on":{"checkedOut":{"by":{"wipe":true}}}}}}"#,
        r#"{"book":{"$args":{"id":1},"state":{"checkedOut":{"by":{"wipe":true}}}}}"#,
    ] {
        let live = decode(&json(&format!(
            r#"{{"v":1,"id":"t","live":true,"$root":{root}}}"#
        )))
        .unwrap();
        let error = selection::Checker::new(&schema).check(&live).unwrap_err();
        assert_eq!(error.code(), ErrorCode::BadSelection, "{root}");
        assert!(error.message().contains("@mutate"), "{error}");
    }
}

#[test]
fn variant_path_access_counts_nodes_and_cost() {
    let schema = schema(LIBRARY);
    let aliases = (0..5_000)
        .map(|index| format!(r#""a{index}":{{"$field":"name"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    for root in [
        format!(
            r#"{{"book":{{"$args":{{"id":1}},"state":{{"$on":{{"checkedOut":{{"by":{{{aliases}}}}}}}}}}}}}"#
        ),
        format!(
            r#"{{"book":{{"$args":{{"id":1}},"state":{{"checkedOut":{{"by":{{{aliases}}}}}}}}}}}"#
        ),
    ] {
        let error = selection::Checker::new(&schema)
            .check(&request(&root))
            .unwrap_err();
        assert!(error.message().contains("too many nodes"), "{error}");
    }
}

/// A list of data enums is selected by variant path, and that is a clean selection.
#[test]
fn a_list_of_data_enums_is_selected_by_variant_path() {
    let schema = schema(
        "enum Color { red, listed { name: string } }\n$root { colors() -> list<Color> @bounded(4) }\n",
    );
    let request = request(r#"{"colors":{"listed":{"name":true}}}"#);
    assert!(check(&schema, &request).is_clean());
    let response = run(
        &schema,
        Func(|_call: &FieldCall| {
            Ok(Output::List(vec![
                Output::Enum {
                    tag: "red".into(),
                    body: vec![],
                },
                Output::Enum {
                    tag: "listed".into(),
                    body: vec![("name".into(), text("teal"))],
                },
            ]))
        }),
        AllowAll,
        &request,
    );
    assert_eq!(
        error_code(at(&response, &["$root", "colors", "0", "listed"])),
        Some("conflict")
    );
    assert_eq!(
        at(&response, &["$root", "colors", "1", "listed", "name"]),
        &Value::Text("teal".into())
    );
}

/// `true` on a variant is the tag only, in both forms.
#[test]
fn a_variant_selected_with_true_is_its_tag() {
    let schema = schema(
        "enum State { idle active { secret: string } }\nobject Item { id: int @key state: State }\n$root { item() -> Item }\n",
    );
    for (root, path) in [
        (
            r#"{"item":{"state":{"$on":{"active":true}}}}"#,
            ["$root", "item", "state", "active"],
        ),
        (
            r#"{"item":{"state":{"active":true}}}"#,
            ["$root", "item", "state", "active"],
        ),
    ] {
        let response = run(
            &schema,
            Func(|_call: &FieldCall| {
                Ok(Output::Object {
                    key: Some(Value::Int(1)),
                    filled: vec![(
                        "state".into(),
                        Output::Enum {
                            tag: "active".into(),
                            body: vec![("secret".into(), text("PRIVATE"))],
                        },
                    )],
                })
            }),
            AllowAll,
            &request(root),
        );
        assert_eq!(at(&response, &path), &Value::Null, "{root}");
        assert!(
            !format!("{:?}", response.data()).contains("PRIVATE"),
            "{root}"
        );
    }
}

/// B3. A struct selected with `true` still puts every member to the authorizer.
#[test]
fn true_on_a_struct_asks_the_authorizer_for_every_member() {
    let schema = schema(
        r#"
        struct Card { number: string ssn: string }
        struct Profile { name: string ssn: string cards: list<Card> @bounded(4) }
        object User { id: int @key profile: Profile }
        $root { user() -> User me() -> Profile people() -> list<Profile> @bounded(4) }
        "#,
    );
    let profile = || {
        vec![
            ("name".to_owned(), Value::Text("Ada".into())),
            ("ssn".to_owned(), Value::Text("123-45-6789".into())),
            (
                "cards".to_owned(),
                Value::Array(vec![Value::Map(vec![
                    ("number".into(), Value::Text("4111".into())),
                    ("ssn".into(), Value::Text("123-45-6789".into())),
                ])]),
            ),
        ]
    };
    for root in [
        r#"{"user":{"profile":true}}"#,
        r#"{"user":{"profile":{"name":true,"ssn":true,"cards":true}}}"#,
        r#"{"me":true}"#,
        r#"{"people":true}"#,
    ] {
        let response = run(
            &schema,
            Func(|call: &FieldCall| match call.field_name() {
                "user" => Ok(Output::Object {
                    key: Some(Value::Int(1)),
                    filled: vec![("profile".into(), Output::Struct(profile()))],
                }),
                "me" => Ok(Output::Struct(profile())),
                "people" => Ok(Output::List(vec![Output::Struct(profile())])),
                other => panic!("unexpected {other}"),
            }),
            DenyFields::new(["ssn"]),
            &request(root),
        );
        let rendered = format!("{:?}", response.data());
        assert!(!rendered.contains("123-45-6789"), "{root}: {rendered}");
        assert!(rendered.contains("forbidden"), "{root}: {rendered}");
        assert!(rendered.contains("Ada"), "{root}: {rendered}");
        assert!(rendered.contains("4111"), "{root}: {rendered}");
        assert_eq!(response.status(), Status::Partial, "{root}");
    }
}

/// A member the schema does not declare cannot be authorized, so it is not sent.
#[test]
fn a_whole_struct_drops_members_the_schema_does_not_declare() {
    let schema = schema("struct Profile { name: string }\n$root { me() -> Profile }\n");
    let response = run(
        &schema,
        Func(|_call: &FieldCall| {
            Ok(Output::Struct(vec![
                ("name".into(), Value::Text("Ada".into())),
                ("passwordHash".into(), Value::Text("LEAK".into())),
            ]))
        }),
        AllowAll,
        &request(r#"{"me":true}"#),
    );
    assert!(!format!("{:?}", response.data()).contains("LEAK"));
}

/// B4. `$at` and `$slice` apply to lists inside values, and bounds hold for filled lists.
#[test]
fn list_windows_apply_inside_values() {
    let schema = schema(
        r#"
        struct Route { legs: list<string> @bounded(10) }
        enum S { idle active { rows: list<string> @bounded(10) } }
        object Item { id: int @key state: S route: Route tags: list<string> @bounded(2) loose: list<string> }
        $root { route() -> Route item() -> Item }
        "#,
    );
    let list = |prefix: &str, len: usize| {
        (0..len)
            .map(|index| Value::Text(format!("{prefix}{index}")))
            .collect::<Vec<_>>()
    };
    let resolver = || {
        Func(|call: &FieldCall| match call.field_name() {
            "route" => Ok(Output::Struct(vec![(
                "legs".into(),
                Value::Array(list("leg", 5)),
            )])),
            "item" => Ok(Output::Object {
                key: Some(Value::Int(1)),
                filled: vec![
                    (
                        "state".into(),
                        Output::Enum {
                            tag: "active".into(),
                            body: vec![(
                                "rows".into(),
                                Output::List(
                                    list("row", 5).into_iter().map(Output::Scalar).collect(),
                                ),
                            )],
                        },
                    ),
                    (
                        "route".into(),
                        Output::Struct(vec![("legs".into(), Value::Array(list("leg", 5)))]),
                    ),
                    (
                        "tags".into(),
                        Output::List(list("tag", 50).into_iter().map(Output::Scalar).collect()),
                    ),
                    (
                        "loose".into(),
                        Output::List(list("loose", 50).into_iter().map(Output::Scalar).collect()),
                    ),
                ],
            }),
            other => panic!("unexpected {other}"),
        })
    };
    let get = |root: &str, path: &[&str]| {
        let response = run(&schema, resolver(), AllowAll, &request(root));
        at(&response, path).clone()
    };
    let texts = |items: &[&str]| {
        Value::Array(
            items
                .iter()
                .map(|item| Value::Text((*item).into()))
                .collect(),
        )
    };

    // Inside a struct returned by a resolver.
    assert_eq!(
        get(
            r#"{"route":{"legs":{"$at":1}}}"#,
            &["$root", "route", "legs"]
        ),
        Value::Text("leg1".into())
    );
    assert_eq!(
        get(
            r#"{"route":{"legs":{"$slice":[1,3]}}}"#,
            &["$root", "route", "legs"]
        ),
        texts(&["leg1", "leg2"])
    );
    assert_eq!(
        error_code(&get(
            r#"{"route":{"legs":{"$at":99}}}"#,
            &["$root", "route", "legs"]
        )),
        Some("out_of_range")
    );
    // Inside a struct that hangs off an object.
    assert_eq!(
        get(
            r#"{"item":{"route":{"legs":{"$slice":[4,9]}}}}"#,
            &["$root", "item", "route", "legs"]
        ),
        texts(&["leg4"])
    );
    // Inside a variant body.
    assert_eq!(
        get(
            r#"{"item":{"state":{"$on":{"active":{"rows":{"$slice":[0,2]}}}}}}"#,
            &["$root", "item", "state", "active", "rows"]
        ),
        texts(&["row0", "row1"])
    );
    assert_eq!(
        get(
            r#"{"item":{"state":{"active":{"rows":{"$at":4}}}}}"#,
            &["$root", "item", "state", "active", "rows"]
        ),
        Value::Text("row4".into())
    );
    // A record that fills a bounded list past its bound is the server's fault.
    assert_eq!(
        error_code(&get(
            r#"{"item":{"tags":true}}"#,
            &["$root", "item", "tags"]
        )),
        Some("internal")
    );
    assert_eq!(
        error_code(&get(
            r#"{"item":{"tags":{"$slice":[0,1]}}}"#,
            &["$root", "item", "tags"]
        )),
        Some("internal")
    );
    // An unbounded list the record filled is windowed like any other.
    assert_eq!(
        get(
            r#"{"item":{"loose":{"$slice":[48,60]}}}"#,
            &["$root", "item", "loose"]
        ),
        texts(&["loose48", "loose49"])
    );
}

#[test]
fn a_whole_struct_holds_its_lists_to_their_bounds() {
    let schema =
        schema("struct Route { legs: list<string> @bounded(2) }\n$root { route() -> Route }\n");
    let response = run(
        &schema,
        Func(|_call: &FieldCall| {
            Ok(Output::Struct(vec![(
                "legs".into(),
                Value::Array((0..9).map(Value::Int).collect()),
            )]))
        }),
        AllowAll,
        &request(r#"{"route":true}"#),
    );
    assert_eq!(
        error_code(at(&response, &["$root", "route", "legs"])),
        Some("internal")
    );
    assert_eq!(response.status(), Status::Partial);
}

/// A struct can be selected whole, so the schema makes its lists carry a bound.
#[test]
fn value_lists_must_be_bounded_in_the_schema() {
    let unbounded_struct = "struct Route { legs: list<string> }\n$root { route() -> Route }\n";
    let error = Schema::parse(unbounded_struct, &Limits::new()).unwrap_err();
    assert!(error.to_string().contains("must be @bounded"), "{error}");
    let unbounded_variant = "enum S { a { rows: list<string> } }\n$root { s() -> S }\n";
    let error = Schema::parse(unbounded_variant, &Limits::new()).unwrap_err();
    assert!(error.to_string().contains("must be @bounded"), "{error}");
    // A list of objects in a variant is a graph edge. It is windowed by the selection.
    let objects = "object P { id: int @key } enum S { a { rows: list<P> } }\n$root { s() -> S }\n";
    assert!(Schema::parse(objects, &Limits::new()).is_ok());
}

/// B6. The stored return of a `@mutate` does not depend on the order of `$args`.
#[test]
fn a_replay_with_reordered_arguments_does_not_run_the_mutate_again() {
    let schema = schema("$root { add(a: int, b: int) -> int @mutate }\n");
    let build = |first: (&str, i64), second: (&str, i64)| {
        decode(&Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text("t".into())),
            ("idempotency".into(), Value::Text("k".into())),
            (
                "$root".into(),
                Value::Map(vec![(
                    "add".into(),
                    Value::Map(vec![(
                        "$args".into(),
                        Value::Map(vec![
                            (first.0.into(), Value::Int(first.1)),
                            (second.0.into(), Value::Int(second.1)),
                        ]),
                    )]),
                )]),
            ),
        ]))
        .unwrap()
    };
    let store = idempotency::Memory::default();
    let runs = Cell::new(0i64);
    for request in [
        build(("a", 1), ("b", 2)),
        build(("b", 2), ("a", 1)),
        build(("a", 1), ("b", 2)),
    ] {
        let checked = check(&schema, &request);
        let mut engine = Engine::new(
            Func(|_call: &FieldCall| {
                runs.set(runs.get() + 1);
                Ok(Output::Scalar(Value::Int(runs.get())))
            }),
            AllowAll,
            store.clone(),
            exec::Config::default(),
        );
        let response = growler::exec::drive(engine.execute(&checked, &ada(), &Budget::new(100)));
        assert_eq!(at(&response, &["$root", "add"]), &Value::Int(1));
    }
    assert_eq!(runs.get(), 1);
}

/// B5. A busy store forgets old keys. It does not refuse writes, and one
/// caller cannot lock the others out.
#[test]
fn the_default_store_never_refuses_a_keyed_write() {
    let schema = schema("$root { add() -> int @mutate }\n");
    let store = idempotency::Memory::default();
    let write = |caller: &str, key: &str| {
        let request = decode(&json(&format!(
            r#"{{"v":1,"id":"t","idempotency":"{key}","$root":{{"add":true}}}}"#
        )))
        .unwrap();
        let checked = check(&schema, &request);
        let mut engine = Engine::new(
            Func(|_call: &FieldCall| Ok(Output::Scalar(Value::Int(1)))),
            AllowAll,
            store.clone(),
            exec::Config::default(),
        );
        let identity = Identity::Caller(Caller::new(caller).unwrap());
        growler::exec::drive(engine.execute(&checked, &identity, &Budget::new(100)))
    };
    assert_eq!(write("grace", "first").status(), Status::Ok);
    for index in 0..5_000 {
        let response = write("mallory", &format!("key-{index}"));
        assert_eq!(response.status(), Status::Ok, "write {index}");
    }
    assert_eq!(write("grace", "second").status(), Status::Ok);
}

/// H1. Once a write has happened, the answer says so, whatever stops the call next.
#[test]
fn a_call_that_stops_midway_still_reports_what_ran() {
    let schema = schema("$root { add() -> int @mutate ping() -> int }\n");
    let request = request(r#"{"add":true,"ping":true}"#);
    let checked = check(&schema, &request);
    let ran = RefCell::new(Vec::new());
    let mut engine = Engine::new(
        Func(|call: &FieldCall| {
            ran.borrow_mut().push(call.field_name().to_owned());
            Ok(Output::Scalar(Value::Int(1)))
        }),
        AllowAll,
        idempotency::Memory::default(),
        exec::Config {
            max_invocations: 1,
            ..exec::Config::default()
        },
    );
    let response = growler::exec::drive(engine.execute(&checked, &ada(), &Budget::new(100)));
    assert_eq!(*ran.borrow(), ["add"]);
    assert_eq!(response.status(), Status::Partial);
    assert_eq!(at(&response, &["$root", "add"]), &Value::Int(1));
    assert_eq!(
        error_code(at(&response, &["$root", "ping"])),
        Some("too_large")
    );
}

/// H2. A panic in a resolver is one `internal` slot. Its siblings still answer.
#[test]
fn a_resolver_panic_is_an_internal_slot() {
    let schema = schema("$root { ping() -> int boom() -> int }\n");
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let response = run(
        &schema,
        Func(|call: &FieldCall| {
            if call.field_name() == "boom" {
                panic!("resolver bug with a secret in the message");
            }
            Ok(Output::Scalar(Value::Int(1)))
        }),
        AllowAll,
        &request(r#"{"boom":true,"ping":true}"#),
    );
    std::panic::set_hook(hook);
    assert_eq!(
        error_code(at(&response, &["$root", "boom"])),
        Some("internal")
    );
    assert_eq!(at(&response, &["$root", "ping"]), &Value::Int(1));
    assert!(!format!("{:?}", response.data()).contains("secret"));
}

/// M4. A selection key becomes a response key, so it must be an identifier.
#[test]
fn selection_keys_must_be_identifiers() {
    for key in ["$error", "", "a.b", "x\ny", "1st"] {
        let nested = decode(&Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text("t".into())),
            (
                "$root".into(),
                Value::Map(vec![(
                    "ping".into(),
                    Value::Map(vec![(
                        "$on".into(),
                        Value::Map(vec![(key.into(), Value::Bool(true))]),
                    )]),
                )]),
            ),
        ]));
        assert_eq!(
            nested.unwrap_err().code(),
            ErrorCode::BadSelection,
            "{key:?}"
        );
        let root = decode(&Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text("t".into())),
            (
                "$root".into(),
                Value::Map(vec![(
                    key.into(),
                    Value::Map(vec![("$field".into(), Value::Text("ping".into()))]),
                )]),
            ),
        ]));
        assert_eq!(root.unwrap_err().code(), ErrorCode::BadSelection, "{key:?}");
    }
}

/// B7. Decoding a map is not quadratic in its number of keys.
#[test]
fn a_map_with_many_keys_decodes_in_linear_time() {
    let entries = (0..50_000)
        .map(|index| (format!("k{index:05}"), Value::Bool(true)))
        .collect::<Vec<_>>();
    let limits = Limits {
        request_bytes: 4 * 1024 * 1024,
        ..Limits::new()
    };
    let codec = Codec::new(limits);
    let bytes = codec.encode_value(&Value::Map(entries)).unwrap();
    let started = std::time::Instant::now();
    assert!(codec.decode_value(&bytes).is_ok());
    // The quadratic version needed tens of seconds in a debug build.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // Corrupt the last key of the large map. The encoder itself rejects duplicates.
    let mut bytes = bytes;
    let last = bytes.len() - 7;
    assert_eq!(&bytes[last..last + 6], b"k49999");
    bytes[last..last + 6].copy_from_slice(b"k00000");
    assert!(codec
        .decode_value(&bytes)
        .unwrap_err()
        .message()
        .contains("duplicate map key"));
}

/// Schema defaults are applied by the checker, so every resolver sees them.
#[test]
fn an_omitted_argument_gets_its_schema_default() {
    let schema = schema(
        r#"$root { greet(name: string = "say \"hi\"", times: int = -2, loud: bool? = true, note: string?) -> string }"#,
    );
    let seen = RefCell::new(Vec::new());
    let response = run(
        &schema,
        Func(|call: &FieldCall| {
            *seen.borrow_mut() = call.args().to_vec();
            Ok(text("ok"))
        }),
        AllowAll,
        &request(r#"{"greet":true}"#),
    );
    assert_eq!(response.status(), Status::Ok);
    let seen = seen.borrow();
    let arg = |name: &str| {
        seen.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    };
    assert_eq!(arg("name"), Some(&Value::Text("say \"hi\"".into())));
    assert_eq!(arg("times"), Some(&Value::Int(-2)));
    assert_eq!(arg("loud"), Some(&Value::Bool(true)));
    assert_eq!(arg("note"), None);
    // The printed schema parses back to the same defaults.
    let printed = schema.print();
    assert_eq!(
        Schema::parse(&printed, &Limits::new()).unwrap().print(),
        printed
    );
}

#[test]
fn a_scalar_takes_no_fields() {
    let schema = schema("$root { ping() -> int }\n");
    let request = request(r#"{"ping":{"deeper":true}}"#);
    let checked = check(&schema, &request);
    assert!(
        messages(&checked)
            .iter()
            .any(|message| message.contains("take fields")),
        "{:?}",
        messages(&checked)
    );
    let response = run(
        &schema,
        Func(|_call: &FieldCall| panic!("a refused node must not resolve")),
        AllowAll,
        &request,
    );
    assert_eq!(
        error_code(at(&response, &["$root", "ping"])),
        Some("bad_selection")
    );
}

/// Nothing runs that the checker did not plan and price.
///
/// Random selections against a schema with every kind of node. The resolver
/// counts its calls and checks its windows. The checker's cost is an upper
/// bound on the calls, and no window exceeds the slice maximum.
#[test]
fn the_executor_only_runs_what_the_checker_priced() {
    let schema = schema(
        r#"
        struct Tag { label: string weights: list<int> @bounded(3) }
        enum Kind { plain boxed { inner: Node, tags: list<Tag> @bounded(2) } }
        object Node {
          id: int @key
          name: string
          kind: Kind
          tag: Tag
          children: list<Node>
          pinned: list<Node> @bounded(2)
          rename(to: string = "x") -> Node @mutate
          peer(id: int) -> Node @batch
        }
        $root { node(id: int) -> Node nodes() -> list<Node> }
        "#,
    );
    let slice_max = u64::from(schema.limits().slice_max);
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    fn node(next: &mut dyn FnMut(u64) -> u64, depth: u32) -> String {
        let mut parts = Vec::new();
        let count = 1 + next(4);
        for index in 0..count {
            let alias = format!("k{index}");
            let pick = next(if depth > 3 { 3 } else { 9 });
            let (field, body) = match pick {
                0 => ("name", String::new()),
                1 => ("tag", String::new()),
                2 => ("id", String::new()),
                3 => (
                    "tag",
                    r#""label":true,"weights":{"$slice":[0,2]}"#.to_owned(),
                ),
                4 => {
                    let start = next(5);
                    // One window in five is empty: its resolver still runs.
                    let len = if next(5) == 0 { 0 } else { next(140) };
                    (
                        "children",
                        format!(
                            r#""$slice":[{start},{}],{}"#,
                            start + len,
                            node(next, depth + 1)
                        ),
                    )
                }
                5 => ("pinned", node(next, depth + 1)),
                6 => (
                    "kind",
                    if next(2) == 0 {
                        format!(
                            r#""$on":{{"boxed":{{"inner":{{{}}},"tags":true}}}}"#,
                            node(next, depth + 1)
                        )
                    } else {
                        format!(
                            r#""boxed":{{"inner":{{{}}}}},"plain":true"#,
                            node(next, depth + 1)
                        )
                    },
                ),
                7 => (
                    "peer",
                    format!(r#""$args":{{"id":{}}},{}"#, next(9), node(next, depth + 1)),
                ),
                _ => ("children", node(next, depth + 1)),
            };
            parts.push(if body.is_empty() {
                format!(r#""{alias}":{{"$field":"{field}"}}"#)
            } else {
                format!(r#""{alias}":{{"$field":"{field}",{body}}}"#)
            });
        }
        parts.join(",")
    }
    fn record(id: i64, depth: u32) -> Output {
        let tag = Output::Struct(vec![
            ("label".into(), Value::Text("t".into())),
            (
                "weights".into(),
                Value::Array(vec![Value::Int(1), Value::Int(2)]),
            ),
        ]);
        let mut filled = vec![
            ("name".into(), Output::Scalar(Value::Text("n".into()))),
            ("tag".into(), tag.clone()),
        ];
        if depth < 6 {
            filled.push((
                "kind".into(),
                Output::Enum {
                    tag: "boxed".into(),
                    body: vec![
                        ("inner".into(), record(id + 100, depth + 1)),
                        ("tags".into(), Output::List(vec![tag])),
                    ],
                },
            ));
        }
        Output::Object {
            key: Some(Value::Int(id)),
            filled,
        }
    }
    let mut accepted = 0;
    for _ in 0..400 {
        let root = format!(
            r#"{{"node":{{"$args":{{"id":1}},{}}}}}"#,
            node(&mut next, 0)
        );
        let request = request(&root);
        let Ok(checked) = selection::Checker::new(&schema).check(&request) else {
            continue;
        };
        accepted += 1;
        let calls = Cell::new(0u64);
        let mut engine = Engine::new(
            Func(|call: &FieldCall| {
                calls.set(calls.get() + 1);
                let limit = call.window().map(Window::limit);
                assert!(
                    limit.is_none_or(|limit| limit <= slice_max),
                    "{:?} in {root}",
                    call.window()
                );
                match call.field_name() {
                    "node" | "peer" | "rename" => Ok(record(1, 0)),
                    "children" => {
                        assert!(
                            limit.is_some(),
                            "unbounded list reached the resolver in {root}"
                        );
                        Ok(Output::List(
                            (0..limit.unwrap_or(0))
                                .map(|id| record(id as i64, 0))
                                .collect(),
                        ))
                    }
                    "pinned" => Ok(Output::List(vec![record(1, 0), record(2, 0)])),
                    other => panic!("unplanned resolver `{other}` in {root}"),
                }
            }),
            AllowAll,
            idempotency::Memory::default(),
            exec::Config {
                max_invocations: u32::MAX,
                ..exec::Config::default()
            },
        );
        let response =
            growler::exec::drive(engine.execute(&checked, &ada(), &Budget::new(u32::MAX)));
        assert_ne!(response.status(), Status::Error, "{root}");
        assert!(
            calls.get() <= checked.cost(),
            "{} calls for cost {} in {root}",
            calls.get(),
            checked.cost()
        );
    }
    assert!(accepted > 50, "only {accepted} selections were accepted");
}

fn run_limited(
    schema: &Schema,
    resolver: impl Resolve,
    request: &Request,
    max_invocations: u32,
) -> Response {
    let checked = check(schema, request);
    let mut engine = Engine::new(
        resolver,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config {
            max_invocations,
            ..exec::Config::default()
        },
    );
    growler::exec::drive(engine.execute(&checked, &ada(), &Budget::new(u32::MAX)))
}

fn limited(source: &str, response_bytes: usize) -> Schema {
    Schema::parse(
        source,
        &Limits {
            response_bytes,
            ..Limits::new()
        },
    )
    .expect("schema")
}

/// The whole answer of a call that ran and does not fit: `$root` is `too_large`.
fn too_large_at_the_root(response: &Response) -> bool {
    response.status() == Status::Partial
        && error_code(at(response, &["$root"])) == Some("too_large")
}

/// M1, H1. A response that does not fit keeps none of its data, and resolvers
/// stop. The call still answers as a call that ran, so a write that happened
/// is not hidden behind an envelope failure.
#[test]
fn a_response_that_does_not_fit_is_too_large_at_the_root() {
    let schema = limited(
        "$root { add() -> int @mutate blob() -> string later() -> Later }\nobject Later { id: int @key more() -> int }\n",
        4 * 1024,
    );
    let ran = RefCell::new(Vec::new());
    let request = request(r#"{"add":true,"blob":true,"later":{"more":true}}"#);
    let response = run_limited(
        &schema,
        Func(|call: &FieldCall| {
            ran.borrow_mut().push(call.field_name().to_owned());
            match call.field_name() {
                "blob" => Ok(text(&"x".repeat(16 * 1024))),
                "later" => Ok(Output::Object {
                    key: Some(Value::Int(1)),
                    filled: Vec::new(),
                }),
                _ => Ok(Output::Scalar(Value::Int(1))),
            }
        }),
        &request,
        1_000,
    );
    assert!(too_large_at_the_root(&response), "{response:?}");
    // The write of the first wave ran. Resolvers of later waves did not.
    assert_eq!(*ran.borrow(), ["add", "blob", "later"]);
    let limits = schema.limits().clone();
    assert!(Codec::new(limits).encode_response(&response).is_ok());
}

/// M1. Several keys may select one value the parent already holds. Each takes
/// a copy only when it is bound, and each copy counts, so the server never
/// builds more than the limit and one value.
#[test]
fn aliases_cannot_multiply_a_held_value_past_the_response_limit() {
    let schema = limited(
        "object Doc { id: int @key body: string }\n$root { doc() -> Doc }\n",
        64 * 1024,
    );
    let doc = |aliases: usize| {
        let keys = (0..aliases)
            .map(|index| format!(r#""a{index}":{{"$field":"body"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let request = request(&format!(r#"{{"doc":{{{keys}}}}}"#));
        run_limited(
            &schema,
            Func(|_call: &FieldCall| {
                Ok(Output::Object {
                    key: Some(Value::Int(1)),
                    filled: vec![("body".into(), text(&"y".repeat(20 * 1024)))],
                })
            }),
            &request,
            1_000,
        )
    };
    // Three copies of 20 KiB fit 64 KiB.
    let fits = doc(3);
    assert_eq!(fits.status(), Status::Ok);
    let Value::Map(entries) = at(&fits, &["$root", "doc"]) else {
        panic!("doc is a map");
    };
    assert_eq!(entries.len(), 3);
    assert!(entries
        .iter()
        .all(|(_, value)| matches!(value, Value::Text(body) if body.len() == 20 * 1024)));
    // Two hundred do not, and the answer is not two hundred copies.
    assert!(too_large_at_the_root(&doc(200)));
}

/// Whatever the data and the limit, a call that started answers with data that fits, and a
/// response is refused as `too_large` only when it is within the envelope allowance of the limit.
#[test]
fn every_response_fits_the_response_limit() {
    let source = r#"
        struct Tag { label: string weights: list<int> @bounded(3) }
        enum Kind { plain boxed { inner: Node, tags: list<Tag> @bounded(2) } }
        object Node {
          id: int @key
          name: string
          kind: Kind
          tag: Tag
          children: list<Node>
          pinned: list<Node> @bounded(2)
        }
        $root { node(id: int) -> Node }
    "#;
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    fn node(next: &mut dyn FnMut(u64) -> u64, depth: u32) -> String {
        let mut parts = Vec::new();
        for index in 0..1 + next(4) {
            let alias = format!("k{index}");
            let (field, body) = match next(if depth > 2 { 3 } else { 7 }) {
                0 => ("name", String::new()),
                1 => ("tag", String::new()),
                2 => ("id", String::new()),
                3 => (
                    "children",
                    format!(r#""$slice":[0,{}],{}"#, 1 + next(6), node(next, depth + 1)),
                ),
                4 => ("pinned", node(next, depth + 1)),
                5 => (
                    "kind",
                    format!(
                        r#""$on":{{"boxed":{{"inner":{{{}}},"tags":true}}}}"#,
                        node(next, depth + 1)
                    ),
                ),
                _ => (
                    "kind",
                    format!(
                        r#""boxed":{{"inner":{{{}}}}},"plain":true"#,
                        node(next, depth + 1)
                    ),
                ),
            };
            parts.push(if body.is_empty() {
                format!(r#""{alias}":{{"$field":"{field}"}}"#)
            } else {
                format!(r#""{alias}":{{"$field":"{field}",{body}}}"#)
            });
        }
        parts.join(",")
    }
    fn record(id: i64, depth: u32, pad: usize) -> Output {
        let tag = Output::Struct(vec![
            ("label".into(), Value::Text("t".repeat(pad))),
            (
                "weights".into(),
                Value::Array(vec![Value::Int(1), Value::Int(-70_000)]),
            ),
        ]);
        let mut filled = vec![
            ("name".into(), Output::Scalar(Value::Text("n".repeat(pad)))),
            ("tag".into(), tag.clone()),
        ];
        if depth < 4 {
            filled.push((
                "kind".into(),
                Output::Enum {
                    tag: "boxed".into(),
                    body: vec![
                        ("inner".into(), record(id + 100, depth + 1, pad)),
                        ("tags".into(), Output::List(vec![tag])),
                    ],
                },
            ));
        }
        Output::Object {
            key: Some(Value::Int(id)),
            filled,
        }
    }
    let mut refused = 0;
    let mut executed = 0;
    for round in 0..600u64 {
        let response_bytes = 256 + (next(40) as usize) * 97;
        let pad = next(120) as usize;
        let root = format!(
            r#"{{"node":{{"$args":{{"id":1}},{}}}}}"#,
            node(&mut next, 0)
        );
        let request = request(&root);
        let run = |response_bytes: usize| {
            let schema = limited(source, response_bytes);
            let checked = selection::Checker::new(&schema).check(&request).ok()?;
            let mut engine = Engine::new(
                Func(|call: &FieldCall| match call.field_name() {
                    "node" => Ok(record(1, 0, pad)),
                    "children" => Ok(Output::List(
                        (0..call.window().map_or(0, Window::limit))
                            .map(|id| record(id as i64, 2, pad))
                            .collect(),
                    )),
                    "pinned" => Ok(Output::List(vec![record(1, 3, pad), record(2, 3, pad)])),
                    other => panic!("unplanned resolver `{other}`"),
                }),
                AllowAll,
                idempotency::Memory::default(),
                exec::Config::default(),
            );
            let response =
                growler::exec::drive(engine.execute(&checked, &ada(), &Budget::new(u32::MAX)));
            let bytes = Codec::new(schema.limits().clone())
                .encode_response(&response)
                .unwrap_or_else(|error| {
                    panic!("round {round}, limit {response_bytes}: {error}\n{root}")
                });
            Some((response, bytes.len()))
        };
        let Some((response, len)) = run(response_bytes) else {
            continue;
        };
        executed += 1;
        // A call that started is never an envelope failure, and it fits.
        assert_ne!(response.status(), Status::Error, "round {round}");
        assert!(len <= response_bytes, "round {round}");
        if too_large_at_the_root(&response) {
            refused += 1;
            // Only a response that is within the envelope allowance of the limit is refused.
            let (_, whole) = run(usize::MAX).expect("the same request");
            assert!(
                whole + 128 > response_bytes,
                "round {round}: {whole} bytes refused under a limit of {response_bytes}\n{root}"
            );
        }
    }
    assert!(executed > 200, "{executed} executed");
    assert!(refused > 50, "{refused} hit the limit");
}

const LEDGER: &str =
    "$root { audit() -> int @mutate charge(cents: int) -> int @mutate ping() -> int }\n";

const PAYMENT: &str = r#"{"v":1,"id":"t","idempotency":"pay-1","$root":{"audit":true,"charge":{"$args":{"cents":500}},"ping":true}}"#;

/// Writes that issue their side effect and then wait for its confirmation.
/// `effects` lists every call that reached the application.
struct Ledger<'a> {
    effects: &'a RefCell<Vec<String>>,
    /// How long the confirmation of a charge takes.
    hold: std::time::Duration,
    panic: bool,
}

impl Resolve for Ledger<'_> {
    async fn resolve(&mut self, call: &FieldCall) -> Result<Output, exec::Error> {
        self.effects.borrow_mut().push(call.field_name().to_owned());
        if call.field_name() == "charge" {
            if self.panic {
                panic!("resolver bug after the charge went out");
            }
            tokio::time::sleep(self.hold).await;
        }
        Ok(Output::Scalar(Value::Int(
            self.effects.borrow().len() as i64
        )))
    }
}

async fn pay(
    schema: &Schema,
    store: &idempotency::Memory,
    ledger: Ledger<'_>,
    envelope: &str,
) -> Response {
    let request = decode(&json(envelope)).expect("request");
    let checked = check(schema, &request);
    let mut engine = Engine::new(ledger, AllowAll, store.clone(), exec::Config::default());
    engine.execute(&checked, &ada(), &Budget::new(100)).await
}

/// B3. A keyed write that is still running at the deadline is dropped. Nobody
/// knows what it did, so a retry does not run it again: its slot is `conflict`.
#[tokio::test(start_paused = true)]
async fn a_keyed_write_cut_off_by_the_deadline_does_not_run_again() {
    let schema = schema(LEDGER);
    let store = idempotency::Memory::default();
    let effects = RefCell::new(Vec::new());
    let ledger = |hold| Ledger {
        effects: &effects,
        hold,
        panic: false,
    };
    // The charge goes out, and its confirmation takes longer than the deadline of 5 s.
    let slow = std::time::Duration::from_secs(60);
    let first = pay(&schema, &store, ledger(slow), PAYMENT).await;
    assert_eq!(first.status(), Status::Partial);
    assert_eq!(at(&first, &["$root", "audit"]), &Value::Int(1));
    assert_eq!(
        error_code(at(&first, &["$root", "charge"])),
        Some("timeout")
    );
    assert_eq!(error_code(at(&first, &["$root", "ping"])), Some("timeout"));
    assert_eq!(*effects.borrow(), ["audit", "charge"]);
    // The retry, and the retry of the retry: `audit` answers from the store,
    // `charge` is not run, and the read runs as on any replay.
    for _ in 0..2 {
        let retry = pay(&schema, &store, ledger(std::time::Duration::ZERO), PAYMENT).await;
        assert_eq!(retry.status(), Status::Partial);
        assert_eq!(at(&retry, &["$root", "audit"]), &Value::Int(1));
        assert_eq!(
            error_code(at(&retry, &["$root", "charge"])),
            Some("conflict")
        );
        assert!(matches!(at(&retry, &["$root", "ping"]), Value::Int(_)));
    }
    assert_eq!(*effects.borrow(), ["audit", "charge", "ping", "ping"]);
}

/// B3. The same when the call is dropped from outside while the write is in
/// flight, which is what the server does when the client disconnects.
#[tokio::test(start_paused = true)]
async fn a_keyed_write_whose_caller_left_does_not_run_again() {
    let schema = schema(LEDGER);
    let store = idempotency::Memory::default();
    let effects = RefCell::new(Vec::new());
    let ledger = |hold| Ledger {
        effects: &effects,
        hold,
        panic: false,
    };
    let call = pay(
        &schema,
        &store,
        ledger(std::time::Duration::from_secs(1)),
        PAYMENT,
    );
    let gave_up = tokio::time::timeout(std::time::Duration::from_millis(50), call).await;
    assert!(gave_up.is_err(), "the call was dropped mid-write");
    assert_eq!(*effects.borrow(), ["audit", "charge"]);
    let retry = pay(&schema, &store, ledger(std::time::Duration::ZERO), PAYMENT).await;
    assert_eq!(at(&retry, &["$root", "audit"]), &Value::Int(1));
    assert_eq!(
        error_code(at(&retry, &["$root", "charge"])),
        Some("conflict")
    );
    assert_eq!(*effects.borrow(), ["audit", "charge", "ping"]);
}

/// B3. A write that panicked did not return either.
#[tokio::test]
async fn a_keyed_write_that_panicked_does_not_run_again() {
    let schema = schema(LEDGER);
    let store = idempotency::Memory::default();
    let effects = RefCell::new(Vec::new());
    let ledger = || Ledger {
        effects: &effects,
        hold: std::time::Duration::ZERO,
        panic: true,
    };
    let first = pay(&schema, &store, ledger(), PAYMENT).await;
    assert_eq!(
        error_code(at(&first, &["$root", "charge"])),
        Some("internal")
    );
    // The retry would panic again if the write ran again.
    let retry = pay(&schema, &store, ledger(), PAYMENT).await;
    assert_eq!(
        error_code(at(&retry, &["$root", "charge"])),
        Some("conflict")
    );
    assert_eq!(*effects.borrow(), ["audit", "charge", "ping", "ping"]);
}

/// B3. A `@batch` group is one call into the application. When it does not
/// return, none of its writes is run again.
#[tokio::test(start_paused = true)]
async fn a_keyed_batch_of_writes_that_was_cut_off_does_not_run_again() {
    let schema = schema("$root { charge(cents: int) -> int @mutate @batch }\n");
    let envelope = r#"{"v":1,"id":"t","idempotency":"pay-2","$root":{"a":{"$field":"charge","$args":{"cents":1}},"b":{"$field":"charge","$args":{"cents":2}}}}"#;
    let store = idempotency::Memory::default();
    let effects = RefCell::new(Vec::new());
    let ledger = |hold| Ledger {
        effects: &effects,
        hold,
        panic: false,
    };
    let slow = std::time::Duration::from_secs(60);
    let first = pay(&schema, &store, ledger(slow), envelope).await;
    for key in ["a", "b"] {
        assert_eq!(error_code(at(&first, &["$root", key])), Some("timeout"));
    }
    let retry = pay(&schema, &store, ledger(std::time::Duration::ZERO), envelope).await;
    for key in ["a", "b"] {
        assert_eq!(error_code(at(&retry, &["$root", key])), Some("conflict"));
    }
    assert_eq!(*effects.borrow(), ["charge"]);
}

fn keyed(id: i64, filled: Vec<(&str, Output)>) -> Output {
    Output::Object {
        key: Some(Value::Int(id)),
        filled: filled
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect(),
    }
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

/// The project's own decoder reads the response back: no map holds a key twice.
fn reads_back(response: &Response) {
    let codec = Codec::new(Limits::new());
    let bytes = codec.encode_response(response).expect("encode");
    codec
        .decode_value(&bytes)
        .unwrap_or_else(|error| panic!("{error}: {response:?}"));
}

/// A list member is called once per element of the lists around it, also
/// when its own window is empty. The cost counts that call. Before, an empty
/// window cost nothing, and everything beneath a list could be called for free.
#[test]
fn an_empty_window_is_not_free() {
    let schema = schema(
        r#"
        object Node { id: int @key children: list<Node> }
        $root { node(id: int) -> Node }
        "#,
    );
    let root = |empty: usize| {
        let aliases = (0..empty)
            .map(|index| format!(r#""k{index}":{{"$field":"children","$slice":[7,7],"id":true}}"#))
            .collect::<Vec<_>>()
            .join(",");
        format!(r#"{{"node":{{"$args":{{"id":1}},"children":{{"$slice":[0,100],{aliases}}}}}}}"#)
    };
    let request = request(&root(5));
    let checked = check(&schema, &request);
    let calls = Cell::new(0u64);
    let response = run(
        &schema,
        Func(|call: &FieldCall| {
            calls.set(calls.get() + 1);
            match call.field_name() {
                "node" => Ok(keyed(1, vec![])),
                "children" => Ok(Output::List(
                    (0..call.window().map_or(0, Window::limit))
                        .map(|id| keyed(id as i64, vec![]))
                        .collect(),
                )),
                other => panic!("unplanned resolver `{other}`"),
            }
        }),
        AllowAll,
        &request,
    );
    assert_eq!(response.status(), Status::Ok);
    // `node`, its 100 children, and five empty lists on each of them.
    assert_eq!(calls.get(), 1 + 1 + 5 * 100);
    assert_eq!(checked.cost(), 1 + 100 + 5 * 100);
    assert!(calls.get() <= checked.cost());
    // Twelve of them are over the cost limit of 1000, and nothing runs.
    let error = selection::Checker::new(&schema)
        .check(&self::request(&root(12)))
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::BadSelection);
    assert!(error.message().contains("selection cost 1301"), "{error}");
}

/// A resolver cannot make the server send a scalar of another type than the
/// schema declares. An integer is also a `float`.
#[test]
fn a_scalar_of_another_type_is_not_sent() {
    let schema = schema(
        r#"
        scalar Sku = string
        $root {
          n() -> int f() -> float s() -> string b() -> bytes
          t() -> timestamp ok() -> bool sku() -> Sku
        }
        "#,
    );
    let keys = ["n", "f", "s", "b", "t", "ok", "sku"];
    let request = request(r#"{"n":true,"f":true,"s":true,"b":true,"t":true,"ok":true,"sku":true}"#);
    let twice = map(vec![("a", Value::Int(1)), ("a", Value::Int(2))]);
    for (value, fits) in [
        (Value::Int(1), &["n", "f", "t"][..]),
        (Value::Float(1.5), &["f"]),
        (Value::Text("x".into()), &["s", "sku"]),
        (Value::Bytes(vec![1]), &["b"]),
        (Value::Bool(true), &["ok"]),
        (Value::Array(vec![Value::Int(1)]), &[]),
        (twice, &[]),
    ] {
        let sent = value.clone();
        let response = run(
            &schema,
            Func(move |_call: &FieldCall| Ok(Output::Scalar(sent.clone()))),
            AllowAll,
            &request,
        );
        for key in keys {
            let slot = at(&response, &["$root", key]);
            if fits.contains(&key) {
                assert_eq!(slot, &value, "{key}");
            } else {
                assert_eq!(error_code(slot), Some("internal"), "{key} took {value:?}");
            }
        }
        reads_back(&response);
    }
}

/// A struct selected with `true` is sent as its schema type. A member of
/// another type is an error in its place, a key is sent once, and an enum
/// goes under the name of a variant.
#[test]
fn a_whole_struct_is_sent_as_its_type() {
    let schema = schema(
        r#"
        enum Color { red green }
        enum Shape { dot box { side: int } }
        struct Tag { label: string weight: int color: Color shape: Shape }
        $root { tag() -> Tag }
        "#,
    );
    let request = request(r#"{"tag":true}"#);
    let tag = |members: Vec<(&str, Value)>| {
        let members = map(members);
        let response = run(
            &schema,
            Func(move |_call: &FieldCall| Ok(Output::Scalar(members.clone()))),
            AllowAll,
            &request,
        );
        reads_back(&response);
        response
    };
    let side = |value: Value| map(vec![("box", map(vec![("side", value)]))]);
    let good = vec![
        ("label", Value::Text("a".into())),
        ("weight", Value::Int(1)),
        ("color", Value::Text("red".into())),
        ("shape", side(Value::Int(2))),
    ];
    let response = tag(good.clone());
    assert_eq!(response.status(), Status::Ok);
    assert_eq!(at(&response, &["$root", "tag"]), &map(good));

    // The first value of a key is the one that counts, and it must fit.
    let response = tag(vec![
        ("label", Value::Int(5)),
        ("label", Value::Text("second".into())),
        ("weight", Value::Text("heavy".into())),
        ("color", map(vec![("red", Value::Null)])),
        ("shape", Value::Text("dot".into())),
        ("extra", Value::Int(1)),
    ]);
    assert_eq!(response.status(), Status::Partial);
    let Value::Map(members) = at(&response, &["$root", "tag"]) else {
        panic!("a struct");
    };
    let names = members
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["label", "weight", "color", "shape"]);
    for (key, member) in members {
        assert_eq!(error_code(member), Some("internal"), "{key}");
    }

    // A variant the schema does not know is kept by name, without fields.
    // Text that is not a name is not a variant.
    let response = tag(vec![
        ("color", Value::Text("blue".into())),
        (
            "shape",
            map(vec![("cone", map(vec![("r", Value::Int(1))]))]),
        ),
    ]);
    assert_eq!(
        at(&response, &["$root", "tag", "color"]),
        &Value::Text("blue".into())
    );
    assert_eq!(
        at(&response, &["$root", "tag", "shape", "cone"]),
        &Value::Null
    );
    let response = tag(vec![
        ("color", Value::Text("not a name".into())),
        ("shape", map(vec![("$error", Value::Null)])),
    ]);
    for key in ["color", "shape"] {
        let member = at(&response, &["$root", "tag", key]);
        assert_eq!(error_code(member), Some("internal"), "{key}");
    }
    // A field of a variant is checked like any member.
    let response = tag(vec![("shape", side(Value::Text("wide".into())))]);
    let inner = at(&response, &["$root", "tag", "shape", "box", "side"]);
    assert_eq!(error_code(inner), Some("internal"));
}

/// An enum is sent under the name of a variant. A variant the schema does
/// not know is kept. A tag that is not a name would be a key no response has.
#[test]
fn an_enum_is_sent_under_the_name_of_a_variant() {
    let schema = schema(
        r#"
        enum Color { red green }
        enum State { ready gone { at: int } }
        $root { color() -> Color state() -> State }
        "#,
    );
    let answer = |selection: &str, color: &str, state: &str| {
        let (color, state) = (color.to_owned(), state.to_owned());
        let response = run(
            &schema,
            Func(move |call: &FieldCall| {
                Ok(match call.field_name() {
                    "color" => Output::Scalar(Value::Text(color.clone())),
                    _ => Output::Enum {
                        tag: state.clone(),
                        body: Vec::new(),
                    },
                })
            }),
            AllowAll,
            &request(selection),
        );
        reads_back(&response);
        response
    };
    let on = r#"{"color":true,"state":{"$on":{"gone":{"at":true}}}}"#;
    let response = answer(on, "blue", "lost");
    assert_eq!(
        at(&response, &["$root", "color"]),
        &Value::Text("blue".into())
    );
    assert_eq!(at(&response, &["$root", "state", "lost"]), &Value::Null);
    for tag in ["$error", "", "a b"] {
        let response = answer(on, tag, tag);
        for key in ["color", "state"] {
            let slot = at(&response, &["$root", key]);
            assert_eq!(error_code(slot), Some("internal"), "{key} as `{tag}`");
        }
    }
    // The tag of a data enum selected with `true` is held to the same rule.
    let response = answer(r#"{"state":true}"#, "red", "$error");
    assert_eq!(
        error_code(at(&response, &["$root", "state"])),
        Some("internal")
    );
}

/// A plain key next to `$on` refuses the node. Before, such a key was
/// answered next to the variant, and one that was named like the active
/// variant made the response hold that key twice.
#[test]
fn a_plain_key_next_to_on_refuses_the_node() {
    let schema = schema(LIBRARY);
    let log = RefCell::new(Vec::new());
    let request = request(
        r#"{"book":{"$args":{"id":1},"state":{"$on":{"checkedOut":{"by":{"name":true}}},"checkedOut":true}}}"#,
    );
    let checked = check(&schema, &request);
    assert_eq!(
        messages(&checked),
        ["book.state: $on and fields are mutually exclusive"]
    );
    let response = run(&schema, library(&log), AllowAll, &request);
    assert_eq!(response.status(), Status::Partial);
    let state = at(&response, &["$root", "book", "state"]);
    assert_eq!(error_code(state), Some("bad_selection"));
    reads_back(&response);
}

/// An argument value the schema does not accept is `bad_request` on that
/// call. The call is refused before its resolver, and its siblings run.
#[test]
fn an_argument_value_of_the_wrong_type_is_bad_request_on_its_slot() {
    let schema = schema(
        r#"
        enum Role { guest member }
        enum Shape { dot box { side: int } }
        $root { find(id: int, role: Role) -> int draw(shape: Shape) -> int ping() -> int }
        "#,
    );
    let request = request(
        r#"{
            "text":{"$field":"find","$args":{"id":"1","role":"guest"}},
            "variant":{"$field":"find","$args":{"id":1,"role":"admin"}},
            "data":{"$field":"draw","$args":{"shape":{"cone":null}}},
            "extra":{"$field":"find","$args":{"id":1,"role":"guest","more":1}},
            "ping":true
        }"#,
    );
    let checked = check(&schema, &request);
    let codes = checked
        .slots()
        .iter()
        .map(|slot| (slot.path(), slot.code()))
        .collect::<Vec<_>>();
    assert_eq!(
        codes,
        [
            ("data", ErrorCode::BadRequest),
            ("extra", ErrorCode::BadSelection),
            ("text", ErrorCode::BadRequest),
            ("variant", ErrorCode::BadRequest),
        ]
    );
    let calls = RefCell::new(Vec::new());
    let response = run(
        &schema,
        Func(|call: &FieldCall| {
            calls.borrow_mut().push(call.field_name().to_owned());
            Ok(Output::Scalar(Value::Int(1)))
        }),
        AllowAll,
        &request,
    );
    assert_eq!(*calls.borrow(), ["ping"]);
    assert_eq!(at(&response, &["$root", "ping"]), &Value::Int(1));
    for (key, code) in [
        ("text", "bad_request"),
        ("variant", "bad_request"),
        ("data", "bad_request"),
        ("extra", "bad_selection"),
    ] {
        assert_eq!(
            error_code(at(&response, &["$root", key])),
            Some(code),
            "{key}"
        );
    }
}

/// An object is addressed by its `@key` or not at all. No resolver is called
/// on a key that is null or missing.
#[test]
fn a_resolver_is_not_called_on_an_object_without_a_key() {
    let schema = schema(
        r#"
        object Person { id: int @key name: string }
        object Pet { id: int @key name: string owner: Person }
        $root { pet() -> Pet }
        "#,
    );
    let request = request(r#"{"pet":{"name":true,"owner":{"name":true}}}"#);
    let calls = RefCell::new(Vec::new());
    let pet = |key: Option<Value>| {
        calls.borrow_mut().clear();
        run(
            &schema,
            Func(|call: &FieldCall| {
                calls.borrow_mut().push(call.field_name().to_owned());
                Ok(match call.field_name() {
                    "pet" => Output::Object {
                        key: key.clone(),
                        filled: vec![("name".into(), text("rex"))],
                    },
                    _ => keyed(7, vec![("name", text("Ada"))]),
                })
            }),
            AllowAll,
            &request,
        )
    };
    // With its key, the owner the record does not hold is resolved on the pet.
    let response = pet(Some(Value::Int(1)));
    assert_eq!(
        at(&response, &["$root", "pet", "owner", "name"]),
        &Value::Text("Ada".into())
    );
    assert_eq!(*calls.borrow(), ["pet", "owner"]);
    for invalid in [Value::Null, Value::Text("1".into()), json(r#"{"id":1}"#)] {
        let response = pet(Some(invalid));
        assert_eq!(
            error_code(at(&response, &["$root", "pet"])),
            Some("internal")
        );
        assert_eq!(*calls.borrow(), ["pet"]);
    }
    // Without a key the record is sent, and what it does not hold cannot be resolved.
    let response = pet(None);
    assert_eq!(
        at(&response, &["$root", "pet", "name"]),
        &Value::Text("rex".into())
    );
    let owner = at(&response, &["$root", "pet", "owner"]);
    assert_eq!(error_code(owner), Some("internal"));
    assert_eq!(*calls.borrow(), ["pet"]);
}

#[test]
fn only_the_declared_identity_can_address_a_write_and_order_does_not_change_it() {
    let schema = schema("object Account { tenant: int @key id: string @key pay() -> int @mutate } $root { account() -> Account }");
    let req = decode(&json(
        r#"{"v":1,"id":"t","idempotency":"pay","$root":{"account":{"pay":true}}}"#,
    ))
    .unwrap();
    let checked = check(&schema, &req);
    let store = idempotency::Memory::default();
    let payments = Cell::new(0);
    let send = |account: Output| {
        let resolver = Func(|call: &FieldCall| match call.field_name() {
            "account" => Ok(account.clone()),
            "pay" => {
                payments.set(payments.get() + 1);
                let key = call.ctx().parent_key().unwrap().as_map().unwrap();
                assert_eq!(key[0].0, "tenant");
                assert_eq!(key[1].0, "id");
                Ok(Output::Scalar(Value::Int(1)))
            }
            _ => panic!("unexpected call"),
        });
        let mut engine = Engine::new(resolver, AllowAll, &store, exec::Config::default());
        exec::drive(engine.execute(&checked, &ada(), &Budget::new(10)))
    };
    let record = |key| Output::Object {
        key,
        // A prefilled field cannot stand in for a method or its side effect.
        filled: vec![("pay".into(), Output::Scalar(Value::Int(99)))],
    };
    for bad in [
        Output::Scope,
        record(Some(json(r#"{"tenant":1}"#))),
        record(Some(json(r#"{"tenant":null,"id":"a"}"#))),
        record(Some(json(r#"{"tenant":1,"id":"a","other":1}"#))),
        record(Some(Value::Map(vec![
            ("tenant".into(), Value::Int(1)),
            ("tenant".into(), Value::Int(2)),
            ("id".into(), Value::Text("a".into())),
        ]))),
    ] {
        assert_eq!(
            error_code(at(&send(bad), &["$root", "account"])),
            Some("internal")
        );
    }
    let path = ["$root", "account", "pay"];
    assert_eq!(error_code(at(&send(record(None)), &path)), Some("conflict"));
    assert_eq!(payments.get(), 0);
    let key = json(r#"{"tenant":1,"id":"a"}"#);
    let mut reversed = key.as_map().unwrap().to_vec();
    reversed.reverse();
    for key in [key, Value::Map(reversed)] {
        assert_eq!(at(&send(record(Some(key))), &path), &Value::Int(1));
    }
    assert_eq!(payments.get(), 1);
}

#[test]
fn equal_write_aliases_keep_their_own_returns_even_when_retried_in_reverse_order() {
    let schema = schema("$root { add() -> int @mutate }");
    let count = Cell::new(0);
    let resolver = Func(|_: &FieldCall| {
        count.set(count.get() + 1);
        Ok(Output::Scalar(Value::Int(count.get())))
    });
    let mut engine = Engine::new(
        resolver,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    for (first, second) in [("a", "b"), ("b", "a")] {
        let req = decode(&json(&format!(r#"{{"v":1,"id":"t","idempotency":"k","$root":{{"{first}":{{"$field":"add"}},"{second}":{{"$field":"add"}}}}}}"#))).unwrap();
        let checked = check(&schema, &req);
        let response = exec::drive(engine.execute(&checked, &ada(), &Budget::new(2)));
        assert_eq!(at(&response, &["$root", "a"]), &Value::Int(1));
        assert_eq!(at(&response, &["$root", "b"]), &Value::Int(2));
        assert_eq!(count.get(), 2);
    }
}

#[test]
fn a_short_batch_keeps_the_returned_write_and_marks_the_missing_one() {
    struct Short<'a>(&'a Cell<u32>);
    impl Resolve for Short<'_> {
        async fn resolve(&mut self, _: &FieldCall) -> Result<Output, exec::Error> {
            panic!("must be batched")
        }

        async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, exec::Error>> {
            self.0.set(self.0.get() + 1);
            vec![Ok(Output::Scalar(calls[0].arg("n").unwrap().clone()))]
        }
    }
    let schema = schema("$root { pay(n: int) -> int @batch @mutate }");
    let req = decode(&json(r#"{"v":1,"id":"t","idempotency":"k","$root":{"a":{"$field":"pay","$args":{"n":1}},"b":{"$field":"pay","$args":{"n":2}}}}"#)).unwrap();
    let checked = check(&schema, &req);
    let calls = Cell::new(0);
    let mut engine = Engine::new(
        Short(&calls),
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    for expected in ["internal", "conflict"] {
        let response = exec::drive(engine.execute(&checked, &ada(), &Budget::new(2)));
        assert_eq!(at(&response, &["$root", "a"]), &Value::Int(1));
        assert_eq!(error_code(at(&response, &["$root", "b"])), Some(expected));
    }
    assert_eq!(calls.get(), 1);
}
