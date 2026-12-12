//! Bounded random inputs. A panic is the bug. Longer libFuzzer runs live in `fuzz/`.

use growler::schema::{Limits, Schema};
use growler::wire::selection;
use growler::wire::{Codec, Value};

#[test]
fn decoder_and_checker_do_not_panic() {
    let codec = Codec::new(Limits::new());
    let schema = Schema::parse("$root { ping() -> bool }\n", &Limits::new()).unwrap();
    let mut state = 0x1234_5678_9abc_def0_u64;
    for _ in 0..2048 {
        let len = (next(&mut state) as usize) % 64;
        let bytes: Vec<u8> = (0..len).map(|_| next(&mut state) as u8).collect();
        let _ = codec.decode_value(&bytes);
        if let Ok(request) = codec.decode_request(&bytes) {
            let _ = selection::Checker::new(&schema).check(&request);
        }
    }
    let too_negative = [0x3b, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert!(std::panic::catch_unwind(|| codec.decode_value(&too_negative)).is_ok());
    assert!(codec.decode_value(&too_negative).is_err());
    let nested = vec![0x81; 4096];
    assert!(codec.decode_value(&nested).is_err());
    let _ = Value::Null;
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[cfg(feature = "exec")]
#[path = "support/auto.rs"]
mod auto;

/// Mutated requests against a schema with every kind of node, through the
/// checker and the executor, with a resolver that answers plausibly and with
/// one that cannot be trusted. Whatever comes out must be a legal response.
#[cfg(feature = "exec")]
mod executor {
    use growler::exec::idempotency;
    use growler::exec::{self, AllowAll, Budget, Caller, DenyFields, Engine, Identity};
    use growler::schema::{Limits, Schema};
    use growler::wire::selection;
    use growler::wire::{Codec, Status, Value};

    use super::{auto, next};

    const SEEDS: &[&str] = &[
        r#"{"v":1,"id":"a","$root":{"node":{"$args":{"id":1},"name":true,"sku":true,"seen":true,"blob":true,"ratio":true,"tag":true,"kind":true}}}"#,
        r#"{"v":1,"id":"b","$root":{"node":{"$args":{"id":1},"kind":{"$on":{"boxed":{"inner":{"name":true,"children":{"$slice":[0,2],"id":true}},"tags":{"$at":0}},"plain":true}}}}}"#,
        r#"{"v":1,"id":"c","$root":{"node":{"$args":{"id":2},"kind":{"boxed":{"inner":{"peer":{"$args":{"id":3},"name":true}},"tags":true},"plain":true},"tag":{"label":true,"weights":{"$slice":[1,3]},"color":true}}}}"#,
        r#"{"v":1,"id":"d","idempotency":"key-1","$root":{"node":{"$args":{"id":1},"rename":{"$args":{"to":"y","tag":{"label":"l","weights":[1,2],"color":"red"}},"name":true,"pinned":{"name":true}}}}}"#,
        r#"{"v":1,"id":"e","$root":{"area":{"find":{"$args":{"id":4},"name":true},"list":{"$at":1,"id":true},"twice":{"$field":"list","name":true,"a":{"$field":"name"}}},"nodes":{"$slice":[0,3],"id":true}}}"#,
        r#"{"v":1,"id":"f","live":true,"$root":{"node":{"$args":{"id":1},"name":true}}}"#,
        r#"{"v":1,"id":"g","$root":{"node":{"$args":{"id":1},"children":{"$slice":[0,3],"children":{"$slice":[0,3],"peer":{"$args":{"id":1},"kind":true}}},"nope":true,"name":{"deeper":true}}}}"#,
    ];

    fn wire(value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(value) => Value::Int(value.as_i64().unwrap()),
            serde_json::Value::String(value) => Value::Text(value.clone()),
            serde_json::Value::Array(items) => Value::Array(items.iter().map(wire).collect()),
            serde_json::Value::Object(map) => Value::Map(
                map.iter()
                    .map(|(key, value)| (key.clone(), wire(value)))
                    .collect(),
            ),
        }
    }

    #[test]
    fn mutated_requests_do_not_panic_the_executor() {
        let limits = Limits {
            response_bytes: 16 * 1024,
            ..Limits::new()
        };
        let schema = Schema::parse(auto::SCHEMA, &limits).unwrap();
        let codec = Codec::new(limits);
        let store = idempotency::Memory::default();
        let identity = Identity::Caller(Caller::new("fuzz").unwrap());
        let mut state = 0x0bad_5eed_1234_5678_u64;
        let mut executed = 0;
        let mut clean = 0;
        let mut spoiled = 0;
        for (round, seed) in SEEDS.iter().enumerate() {
            let seed = codec
                .encode_value(&wire(&serde_json::from_str(seed).unwrap()))
                .unwrap();
            for attempt in 0..2500 {
                let mut bytes = seed.clone();
                // The first attempt is the seed itself. The rest change one to three bytes.
                for _ in 0..(attempt.min(1) * (1 + next(&mut state) % 3)) {
                    let at = (next(&mut state) as usize) % bytes.len();
                    match next(&mut state) % 4 {
                        0 => bytes[at] ^= 1 << (next(&mut state) % 8),
                        1 => bytes[at] = next(&mut state) as u8,
                        2 => bytes.insert(at, next(&mut state) as u8),
                        _ => {
                            bytes.remove(at);
                        }
                    }
                    if bytes.is_empty() {
                        break;
                    }
                }
                let Ok(request) = codec.decode_request(&bytes) else {
                    continue;
                };
                let Ok(checked) = selection::Checker::new(&schema).check(&request) else {
                    continue;
                };
                let config = exec::Config {
                    allow_anonymous: attempt % 11 == 0,
                    max_invocations: 50,
                    ..exec::Config::default()
                };
                let response = if attempt % 3 == 0 {
                    let mut engine = Engine::new(
                        auto::Auto::new(&schema),
                        DenyFields::new(["blob", "label"]),
                        store.clone(),
                        config,
                    );
                    growler::exec::drive(engine.execute(&checked, &identity, &Budget::new(200)))
                } else {
                    let mut engine =
                        Engine::new(auto::Auto::new(&schema), AllowAll, store.clone(), config);
                    growler::exec::drive(engine.execute(&checked, &identity, &Budget::new(200)))
                };
                executed += 1;
                if response.status() == Status::Ok {
                    clean += 1;
                }
                auto::assert_legal(&codec, &response);
                auto::assert_typed(&schema, &request, &response);
                // The same call, answered by a resolver that spoils its answers.
                let hostile = auto::Hostile::new(&schema, next(&mut state));
                let mut engine = Engine::new(hostile, AllowAll, store.clone(), config);
                let response =
                    growler::exec::drive(engine.execute(&checked, &identity, &Budget::new(200)));
                if response.status() == Status::Partial {
                    spoiled += 1;
                }
                let _ = round;
                auto::assert_legal(&codec, &response);
                auto::assert_typed(&schema, &request, &response);
            }
        }
        assert!(
            executed > 500,
            "only {executed} requests reached the executor"
        );
        assert!(clean > 20, "only {clean} clean responses");
        assert!(spoiled > 100, "only {spoiled} spoiled responses");
    }
}
