use growler::schema::{Limits, Schema};
use growler::wire::{Codec, SelectionChecker, WireValue};

/// Bounded random inputs. A panic is the bug. Longer libFuzzer runs live in `fuzz/`.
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
            let _ = SelectionChecker::new(&schema).check(&request);
        }
    }
    let too_negative = [0x3b, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert!(std::panic::catch_unwind(|| codec.decode_value(&too_negative)).is_ok());
    assert!(codec.decode_value(&too_negative).is_err());
    let valid = codec
        .encode_value(&WireValue::Map(vec![
            ("v".into(), WireValue::Int(1)),
            ("id".into(), WireValue::Text("f".into())),
            (
                "$root".into(),
                WireValue::Map(vec![("ping".into(), WireValue::Bool(true))]),
            ),
        ]))
        .unwrap();
    for index in 0..valid.len() {
        let mut flipped = valid.clone();
        flipped[index] ^= 0xff;
        let _ = codec.decode_value(&flipped);
        let _ = codec.decode_request(&flipped);
    }
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}
