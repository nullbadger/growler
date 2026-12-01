use std::path::PathBuf;

use growler::schema::{Limits, Schema};
use growler::wire::{Codec, SelectionChecker, WireValue};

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
            assert_eq!(value, WireValue::Int(int.parse().unwrap()), "{name}");
        }
        if let Some(text) = case["text"].as_str() {
            assert_eq!(value, WireValue::Text(text.to_owned()), "{name}");
        }
        if let Some(float) = case["float"].as_f64() {
            assert_eq!(value, WireValue::Float(float), "{name}");
        }
        if let Some(key) = case["ownKey"].as_str() {
            let WireValue::Map(entries) = value else {
                panic!("{name}: {value:?}");
            };
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(entries[0].0, key, "{name}");
            assert_eq!(
                entries[0].1,
                WireValue::Int(case["ownValue"].as_i64().unwrap())
            );
        }
    }
}

#[test]
fn selection_corpus() {
    let file = serde_json::from_str::<serde_json::Value>(&read("selection.json")).unwrap();
    let schema = Schema::parse(file["schema"].as_str().unwrap(), &Limits::new()).unwrap();
    let codec = Codec::new(Limits::new());
    for case in file["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let bytes = codec.encode_value(&json_wire(&case["request"])).unwrap();
        let request = codec.decode_request(&bytes).unwrap();
        let checked = SelectionChecker::new(&schema)
            .check(&request)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        if case["clean"].as_bool() == Some(true) {
            assert!(checked.is_clean(), "{name}: {:?}", checked.slots());
            continue;
        }
        let slot = case["slot"].as_str().unwrap();
        assert!(
            checked
                .slots()
                .iter()
                .any(|failure| failure.message().contains(slot)),
            "{name}: {:?}",
            checked.slots()
        );
    }
}

fn read(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

fn json_wire(value: &serde_json::Value) -> WireValue {
    match value {
        serde_json::Value::Null => WireValue::Null,
        serde_json::Value::Bool(value) => WireValue::Bool(*value),
        serde_json::Value::Number(value) => WireValue::Int(value.as_i64().unwrap()),
        serde_json::Value::String(value) => WireValue::Text(value.clone()),
        serde_json::Value::Array(items) => WireValue::Array(items.iter().map(json_wire).collect()),
        serde_json::Value::Object(map) => WireValue::Map(
            map.iter()
                .map(|(key, value)| (key.clone(), json_wire(value)))
                .collect(),
        ),
    }
}
