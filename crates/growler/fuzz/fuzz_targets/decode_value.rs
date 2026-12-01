#![no_main]

use libfuzzer_sys::fuzz_target;
use growler::schema::Limits;
use growler::wire::Codec;

fuzz_target!(|data: &[u8]| {
    let _ = Codec::new(Limits::new()).decode_value(data);
});
