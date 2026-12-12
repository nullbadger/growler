# ADR 001 · Rust declarations define the schema

**Implemented · 2026-12-12** · [Architecture](../architecture.md) · [Protocol §8](../protocol.md#8-rust-server)

**Context.** A handwritten schema and a separate string dispatcher can drift. Rust aliases and newtypes also make inferring a schema by spelling unreliable.

**Decision.** Derives and `#[object]` register metadata and dispatchers through linker sections. Traits describe the wire types. `Schema::registered` validates the combined API at startup. A struct is a value, an object can resolve more fields, and a data enum represents alternatives. The printed schema is an inspection format.

**Alternatives.** A schema-first generator would support more languages but require a separate build step. Explicit registration per router would allow independent APIs in a process, at the cost of maintaining the registration list.

**Consequences.** One binary has one registered schema. A dependency contributes registrations only if linked; `use that_crate as _;` can force linkage. Duplicate names and some invalid type combinations fail at startup. The macro and library releases must match exactly. Isolated registration tests need separate binaries and cross-platform CI.

**Evidence.** `tests/registry_duplicate.rs`, `registry_keyless.rs`, `registry_split.rs` and both crates' UI suites. See [release gates](../verification.md).
