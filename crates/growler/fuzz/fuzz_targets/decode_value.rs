#![no_main]

use growler::schema::Limits;
use growler::wire::Codec;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = Codec::new(Limits::new()).decode_value(data);
});
