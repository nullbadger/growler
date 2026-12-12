use std::path::PathBuf;

use growler::schema::{Limits, Schema};
use growler::wire::selection;
use growler::wire::{Codec, Value};

#[test]
fn shared_cbor_corpus() {
    let codec = Codec::new(Limits::new());
    let cases = serde_json::from_str::<Vec<serde_json::Value>>(&read("cbor.json")).unwrap();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let bytes = unhex(case["hex"].as_str().unwrap());
        let reject =
            case["reject"].as_bool() == Some(true) || case["incomplete"].as_bool() == Some(true);
        if reject {
            assert!(codec.decode_value(&bytes).is_err(), "{name}");
            continue;
        }
        let value = codec
            .decode_value(&bytes)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        if let Some(int) = case["int"].as_str() {
            assert_eq!(value, Value::Int(int.parse().unwrap()), "{name}");
        }
        if let Some(text) = case["text"].as_str() {
            assert_eq!(value, Value::Text(text.to_owned()), "{name}");
        }
        if let Some(float) = case["float"].as_f64() {
            assert_eq!(value, Value::Float(float), "{name}");
        }
        if let Some(key) = case["ownKey"].as_str() {
            let Value::Map(entries) = value else {
                panic!("{name}: {value:?}");
            };
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(entries[0].0, key, "{name}");
            assert_eq!(entries[0].1, Value::Int(case["ownValue"].as_i64().unwrap()));
        }
    }
}

/// Each case is a request and what the checker makes of it: `clean`, a slot
/// failure (`slot` is in the message, `path` is where, `code` is its code
/// when that is not `bad_selection`), or an envelope failure (`envelope` is
/// the code, `message` is in the message).
#[test]
fn selection_corpus() {
    let file = serde_json::from_str::<serde_json::Value>(&read("selection.json")).unwrap();
    let schema = Schema::parse(file["schema"].as_str().unwrap(), &Limits::new()).unwrap();
    let codec = Codec::new(Limits::new());
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 60, "{} cases", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let bytes = codec.encode_value(&json_wire(&case["request"])).unwrap();
        let checked = codec
            .decode_request(&bytes)
            .and_then(|request| selection::Checker::new(&schema).check(&request));
        if let Some(code) = case["envelope"].as_str() {
            let error = match checked {
                Err(error) => error,
                Ok(checked) => panic!("{name}: accepted with {:?}", checked.slots()),
            };
            assert_eq!(error.code().as_str(), code, "{name}: {error}");
            let message = case["message"].as_str().unwrap();
            assert!(error.message().contains(message), "{name}: {error}");
            continue;
        }
        let checked = checked.unwrap_or_else(|error| panic!("{name}: {error}"));
        if case["clean"].as_bool() == Some(true) {
            assert!(checked.is_clean(), "{name}: {:?}", checked.slots());
            continue;
        }
        let slot = case["slot"].as_str().unwrap();
        let path = case["path"].as_str().unwrap();
        let code = case["code"].as_str().unwrap_or("bad_selection");
        assert!(
            checked.slots().iter().any(|refusal| refusal.path() == path
                && refusal.message().contains(slot)
                && refusal.code().as_str() == code),
            "{name}: {:?}",
            checked.slots()
        );
    }
}

fn read(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/corpus")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

fn json_wire(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(value) => Value::Bool(*value),
        serde_json::Value::Number(value) => Value::Int(value.as_i64().unwrap()),
        serde_json::Value::String(value) => Value::Text(value.clone()),
        serde_json::Value::Array(items) => Value::Array(items.iter().map(json_wire).collect()),
        serde_json::Value::Object(map) => Value::Map(
            map.iter()
                .map(|(key, value)| (key.clone(), json_wire(value)))
                .collect(),
        ),
    }
}
