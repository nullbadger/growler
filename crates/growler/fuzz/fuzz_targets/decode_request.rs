#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use growler::schema::{Limits, Schema};
use growler::wire::{Codec, SelectionChecker};

fuzz_target!(|data: &[u8]| {
    let codec = Codec::new(Limits::new());
    let Ok(request) = codec.decode_request(data) else {
        return;
    };
    let _ = SelectionChecker::new(schema()).check(&request);
});

fn schema() -> &'static Schema {
    static SCHEMA: OnceLock<Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        Schema::parse("$root { ping() -> bool }\n", &Limits::new()).expect("schema")
    })
}
