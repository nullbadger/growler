use growler::{wire::Codec, Limits, Schema, WireValue};

#[test]
fn schema_and_wire_work_without_optional_features() {
    let schema = Schema::parse("$root { hello() -> string }", &Limits::new()).unwrap();
    let codec = Codec::new(schema.limits().clone());
    let value = WireValue::Text("Hello!".into());
    let encoded = codec.encode_value(&value).unwrap();
    assert_eq!(codec.decode_value(&encoded).unwrap(), value);
}

#[cfg(feature = "macros")]
mod code_first {
    use growler::{
        exec::{
            self, AllowAll, Budget, Caller, FieldCall, Identity, MemoryIdempotency, Output, Resolve,
        },
        object,
        wire::{Request, SelectionChecker, Status},
        Ctx, Engine, ExecConfig, ExecError, GrowlType, Limits, WireValue,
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
        async fn hello(&self, _ctx: &Ctx<'_>, name: String) -> Result<Greeting, ExecError> {
            Ok(Greeting {
                message: format!("Hello, {name}!"),
            })
        }
    }

    struct Registered;

    impl Resolve for Registered {
        async fn resolve(&mut self, call: &FieldCall) -> Result<Output, ExecError> {
            exec::dispatch(call).await
        }

        async fn resolve_batch(&mut self, calls: &[FieldCall]) -> Vec<Result<Output, ExecError>> {
            let mut results = Vec::new();
            for call in calls {
                results.push(exec::dispatch(call).await);
            }
            results
        }
    }

    #[test]
    fn macros_register_and_execute_through_the_facade() {
        let schema = growler::registered_schema(&Limits::new()).unwrap();
        let request = Request::from_value(WireValue::Map(vec![
            ("v".into(), WireValue::Int(1)),
            ("id".into(), WireValue::Text("facade".into())),
            (
                "$root".into(),
                WireValue::Map(vec![(
                    "hello".into(),
                    WireValue::Map(vec![
                        (
                            "$args".into(),
                            WireValue::Map(vec![("name".into(), WireValue::Text("Ada".into()))]),
                        ),
                        ("message".into(), WireValue::Bool(true)),
                    ]),
                )]),
            ),
        ]))
        .unwrap();
        let checked = SelectionChecker::new(&schema).check(&request).unwrap();
        assert!(checked.is_clean());
        let mut engine = Engine::new(
            schema,
            Registered,
            AllowAll,
            MemoryIdempotency::default(),
            ExecConfig::default(),
        );
        let response = exec::drive(engine.execute(
            &request,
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
            .and_then(WireValue::as_text);
        assert_eq!(message, Some("Hello, Ada!"));
    }
}
