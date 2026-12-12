# Verification and release status

**0.2.0 candidate · 2026-12-12 · working tree based on `b18a436`.** The known code blockers B3 and B4 have regressions and fixes. The maintainer still owns B1 and B2. Local results do not establish that a published artifact exists or that its commit passed CI.

This register consolidates the 0.1 review, the 2026-12-11 release review and the 2026-12-12 architecture and implementation reviews. IDs retain their original meaning. [Architecture](architecture.md) describes today's implementation. [Threat IDs](THREAT_MODEL.md#23-threat-catalog) describe risks that survive individual fixes.

## Release gates

| ID | State | Evidence required before upload |
|---|---|---|
| B1 · Source and CI | Pending, maintainer | Commit the candidate, push and check the exact commit on Linux, macOS and Windows. Review registration, feature, package, client, advisory and fuzz-build jobs. The pipeline requires a clean tree. |
| B2 · Source and private reporting | Pending, maintainer | The 2026-12-11 review could not access the repository anonymously. Verify the public metadata URL, published sources and [private contact route](SECURITY.md#report-privately) from outside the maintainer account. |

Use the [release procedure](releasing.md) for versioning, package checks, upload order, provenance and recovery. The release tag and both packages must point to one commit.

## Open decisions

| Review ID | Current behavior and consequence | Decision or trigger |
|---|---|---|
| H3 / A5 · Diagnosis | `internal` logs contain the code and path, not the cause. Raw messages may contain secrets. | Decide whether to add a closed set of safe diagnostic categories. Keep resolver text private. |
| M1 · Compatibility | Mixing `$on` and named fields rejects the node, avoiding duplicate keys. A write inside that malformed node is never planned. | Confirm the stricter rule for v1. The prior rule refused only the plain key. See [ADR 002](decisions/002-plans.md). |
| M2 / A4 · Null | The wire distinguishes null from `$error`. Required nulls currently pass through. JS `value()` rejects a null leaf as `not_found`. | Settle required fields, list elements, missing struct members and client leaf behavior together. Use `fetch` where absence matters. |
| B3 follow-up · Repeated parents | Distinct aliases have separate replay records. Repeated occurrences of one parent key on the same list path still share an identity. | Decide whether to reject duplicates or give them distinct semantics. Avoid writes over such lists meanwhile. |
| M5 · Timing | One flush sends reads, then separate writes serially. A timeout is optional. | Preserve ordering until independent write concurrency and timeout behavior are specified. |
| M6 · Portability | Fixed sample data removes random drift in the HTTP test. Node is required. Linker sections and package links need platform checks. | Verify the actual checkout and artifact on release CI. |
| A7 / A9 · Operational limits | A custom `Execute` must honor its advertised config. Memory claims and evictions scan entries under a lock. | Exercise custom executors against their configured caps. Measure contention before adding indexes. |

Other review notes: an executor cannot prove the order of a hand-written batch result. The JS client does not project a field across a slice through `slice(...).field(...).value()`; use `slice(...).fetch({...})`. `variant()` uses `$on`, which is illegal on a list; use explicit path selections. Large live items can be reparsed across chunks. Rust field names become camel case; variant names need explicit renaming where desired. Unsupported combinations of otherwise valid types and malformed generated names may fail at registration. The fuzz workspace is separate and its lockfile is not the workspace release lockfile.

## Resolved and scoped findings

| ID | Outcome in the candidate | Evidence and remaining boundary |
|---|---|---|
| B3 / T-003 | A started, interrupted write keeps its mark. A short batch preserves returned effects. | `tests/guarantees.rs` covers timeout, drop, panic, batch and missing results. `tests/server.rs` drops a socket. A restart can still forget the mark. |
| B4 / T-006 | Reads merge by compatible form and get separate projections. A write cannot be aliased by incompatible reads. | `js/call.test.mjs`, `js/call-tower.mjs`; see [ADR 006](decisions/006-client.md). |
| H1 / T-003 | Caller shares apply to bytes as well as entries. In-flight records are protected from eviction. | `exec/idempotency/memory.rs` tests size, exclusivity, quotas, stale holds and 6,000 mixed operations. TTL still applies. |
| H2 / T-004 | Empty windows cost at least the member invocation. | `an_empty_window_is_not_free` and `the_executor_only_runs_what_the_checker_priced`. Storage scans still require application accounting. |
| M1 / T-002 | Identifier rules, typed binding and public encoding prevent duplicate response keys. | Corpus, `a_plain_key_next_to_on_refuses_the_node` and hostile-output checks. Compatibility decision above. |
| M3 / A2 | `Service::with_store` accepts a supplied store. Multi-process coordination remains outside scope. | `a_registered_service_uses_its_supplied_store` and `the_engine_runs_on_a_store_written_against_the_public_trait`. Claim, settlement and subscription setup are synchronous. |
| M4 | `Window::of` is public. Macro docs distinguish a bounded whole result from an unbounded window. | List and projection tests. The application must still avoid full-table scans. |
| A1 / A3 | Scheduler, binder, claim guard, store and live execution have distinct modules. Real-server tests now cover client merge drift. | [Module ownership](architecture.md#module-ownership). Client selection rules are still maintained separately. |
| A6 / A8 | Expiry tests control the sweep instant. Effect identities use canonical CBOR, parent key and selected path. | Exact-TTL and stale-claim tests. Before the alias fix, returns `1, 2` replayed as `2, 2`; `equal_write_aliases_keep_their_own_returns_even_when_retried_in_reverse_order` now passes. |

Additional fixes include `$root: true` as an envelope `bad_selection`, wrong argument types as slot `bad_request`, a real public store extension point and schema-checked composite parent keys. A filled record cannot answer a method. The [changelog](CHANGELOG.md) covers API migration and the complete list of protocol changes.

## Earlier versions

These IDs belong to the 0.1.0 review. They describe why that version should be avoided. The fixes below refer to the candidate, not changes to the published 0.1.0 packages.

| Earlier IDs | Defect or limitation | Candidate treatment |
|---|---|---|
| 0.1-B1, B8 | Release pipeline and package contents | Paired releases, package inspection and commit checks. Current gates B1/B2 still apply. |
| 0.1-B2, B3, B4 | Variant paths bypassed checks, whole structs skipped authorization, nested list windows and bounds were ignored | One checked plan, member policy on held values, bounds at binding. |
| 0.1-B5, B6 | Store exhaustion refused new keys; argument ordering and JS write projections could repeat effects | Eviction, canonical identity, one key per submission. See current H1 and B3. |
| 0.1-B7 | Large-map decoding had quadratic cost | Large-map regression checks valid and repeated keys. |
| 0.1-H1, H2 | Stopped writes could disappear behind errors; resolver panic dropped the connection | Budget failures preserve completed slots when possible; panic becomes a masked error. Settlement and transport failures remain ambiguous. |
| 0.1-H3, H4 | Unrelated topics woke every live request; introspection could ignore anonymous policy | Topic subscriptions and admission tests; subscription changes can still cause one conservative refresh. |
| 0.1-M1–M5 | Response sizing, sequence gaps, logging, aliases and browser behavior | Incremental accounting, numbering at delivery, quoted paths, projection tests and browser guidance. |

## Reproducing the checks

Run from the repository root with the pinned Rust toolchain, Node 20 and mdBook 0.5. Source tests are in `crates/growler/tests/`; the example test starts its own loopback server.

```sh
mdbook build docs
cargo fmt --all -- --check
cargo test --workspace --all-features --locked
node js/call.test.mjs
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy -p growler --all-targets --no-default-features --locked -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --all-features --no-deps --locked
cargo check --manifest-path crates/growler/fuzz/Cargo.toml
cargo build --workspace --all-features --locked --release
```

The feature combinations are defaults, no defaults, `exec` alone, `macros` alone, `server` alone and defaults plus `playground`. `.github/workflows/ci.yml` and `neomake.conf` define automation. `cargo check` of the three fuzz targets proves they compile. It does not establish fuzzing coverage.

## Evidence ledger

- **2026-12-12, candidate before documentation consolidation:** macOS arm64, Rust 1.88.0, Node 20. All-features workspace: 202 passed, zero failed or ignored. The six feature combinations, both Clippy runs, rustdoc, formatting, JS tests, fuzz-target check and release build passed locally. No cross-platform or publication result is inferred.
- **Retained regression coverage:** 61 selection cases, 21 macro UI cases, three compile-fail doctests, generated budget and response-size tests, hostile resolver answers checked by independent `assert_legal` and `assert_typed`. The JS suite runs 300 generated turns against a stand-in. The HTTP comparison sends 17 reads separately, then together in each order, and checks write retry and fresh submission against the Rust example.
- **One-time earlier review evidence:** removing 19 checks exposed four initial coverage gaps (whole-struct scalars and list bounds, null keys and unaddressable parents). After test changes all 19 were detected. A checker comparison over 6,000 generated requests produced 4,798 identical outcomes. Of 5,000 engine inputs, 4,001 ran on both versions; 3,672 matched exactly and 329 differed only in argument error code. The earlier review attributed differences to changed rules. These probes were not checked in or repeated after later refactors.
- **2026-12-11 baseline only:** both package dry runs and six unpacked test binaries passed. The local advisory/yank snapshot, live burst probes, large-map timings and extended JS run were point-in-time observations, not release guarantees. No live browser interaction, long fuzzing campaign, production load test or production deployment was verified.
