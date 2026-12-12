#![no_main]

use std::sync::OnceLock;

use growler::exec::idempotency;
use growler::exec::{self, AllowAll, Budget, Caller, Engine, Identity, Resolve};
use growler::schema::{Limits, Schema};
use growler::wire::selection;
use growler::wire::{Codec, Request};
use libfuzzer_sys::fuzz_target;

#[path = "../../tests/support/auto.rs"]
mod auto;

// Bytes in, through the decoder, the checker, and the executor: once with a
// resolver that answers plausibly, once with one that spoils its answers.
// Whatever the executor returns must be a legal response under the limit.
fuzz_target!(|data: &[u8]| {
    let schema = schema();
    let codec = Codec::new(schema.limits().clone());
    let Ok(request) = codec.decode_request(data) else {
        return;
    };
    let Ok(checked) = selection::Checker::new(schema).check(&request) else {
        return;
    };
    let seed = data
        .iter()
        .fold(0x9e37_79b9_7f4a_7c15_u64, |seed, byte| {
            seed.rotate_left(5) ^ u64::from(*byte)
        });
    let call = (&codec, &request, &checked);
    run(call, auto::Auto::new(schema));
    run(call, auto::Hostile::new(schema, seed));
});

fn run(
    (codec, request, checked): (&Codec, &Request, &selection::Checked),
    resolver: impl Resolve,
) {
    let mut engine = Engine::new(
        resolver,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config {
            max_invocations: 200,
            ..exec::Config::default()
        },
    );
    let identity = Identity::Caller(Caller::new("fuzz").expect("caller"));
    let response = growler::exec::drive(engine.execute(checked, &identity, &Budget::new(1_000)));
    auto::assert_legal(codec, &response);
    auto::assert_typed(schema(), request, &response);
}

fn schema() -> &'static Schema {
    static SCHEMA: OnceLock<Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let limits = Limits {
            response_bytes: 64 * 1024,
            ..Limits::new()
        };
        Schema::parse(auto::SCHEMA, &limits).expect("schema")
    })
}
