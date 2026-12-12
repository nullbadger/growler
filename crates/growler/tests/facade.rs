use growler::{wire::Codec, Limits, Schema, Value};

#[test]
fn schema_and_wire_work_without_optional_features() {
    let schema = Schema::parse("$root { hello() -> string }", &Limits::new()).unwrap();
    let codec = Codec::new(schema.limits().clone());
    let value = Value::Text("Hello!".into());
    let encoded = codec.encode_value(&value).unwrap();
    assert_eq!(codec.decode_value(&encoded).unwrap(), value);
}

#[cfg(feature = "macros")]
mod code_first {
    use growler::exec::idempotency;
    use growler::wire::selection;
    use growler::{
        exec::{self, AllowAll, Budget, Caller, Identity, Registered},
        object,
        wire::{Request, Status},
        Ctx, Engine, GrowlType, Limits, Value,
    };

    #[derive(GrowlType)]
    struct Greeting {
        message: String,
    }

    #[derive(GrowlType)]
    #[growl(object)]
    struct Root;

    #[object(root)]
    impl Root {
        async fn hello(&self, _ctx: &Ctx<'_>, name: String) -> Result<Greeting, exec::Error> {
            Ok(Greeting {
                message: format!("Hello, {name}!"),
            })
        }
    }

    #[test]
    fn macros_register_and_execute_through_the_facade() {
        let schema = growler::Schema::registered(&Limits::new()).unwrap();
        let request = Request::from_value(Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text("facade".into())),
            (
                "$root".into(),
                Value::Map(vec![(
                    "hello".into(),
                    Value::Map(vec![
                        (
                            "$args".into(),
                            Value::Map(vec![("name".into(), Value::Text("Ada".into()))]),
                        ),
                        ("message".into(), Value::Bool(true)),
                    ]),
                )]),
            ),
        ]))
        .unwrap();
        let checked = selection::Checker::new(&schema).check(&request).unwrap();
        assert!(checked.is_clean());
        let mut engine = Engine::new(
            Registered,
            AllowAll,
            idempotency::Memory::default(),
            exec::Config::default(),
        );
        let response = exec::drive(engine.execute(
            &checked,
            &Identity::Caller(Caller::new("ada").unwrap()),
            &Budget::new(10_000),
        ));
        assert_eq!(response.status(), Status::Ok);
        let message = response
            .data()
            .and_then(|value| value.map_get("$root"))
            .and_then(|value| value.map_get("hello"))
            .and_then(|value| value.map_get("message"))
            .and_then(Value::as_text);
        assert_eq!(message, Some("Hello, Ada!"));
    }
}
