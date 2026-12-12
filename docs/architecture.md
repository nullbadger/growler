# Architecture

**Scope:** the 0.2.0 candidate, wire version 1. The [protocol](protocol.md) defines observable behavior. The [decision records](#decision-records) explain why the implementation has this shape. The [threat model](THREAT_MODEL.md) identifies the assumptions a deployment must verify. The [verification register](verification.md) tracks evidence and unresolved findings.

## One request, three boundaries

```text
Browser or Node                          Rust service, one process
Wire → selected fields ── POST ────────► App → authenticate(headers)
                                           │ allowed
                                           ▼
                                        Codec → Request             1. format
                                           │
                         Schema ───────► Checker → Checked          2. plan
                                                     │
                                      Identity ───► Engine ◄──► Store
                                                     │
                                          authorize each member
                                             │             │
                                        held value       Resolve ◄──► application data
                                             └──────┬──────┘
                                                    ▼
                                           bind, weigh, queue       3. output
                                                    │ children start a new wave
projection ◄──── CBOR or CBOR sequence ──────── Response → log hook
```

1. **Format.** `server::App` authenticates headers before buffering or inflating the request. `wire::Codec` enforces byte and depth limits. `Request::from_value` enforces envelope rules and parses the selection. Constructing a value in memory bypasses byte decoding. The reserved schema read is answered after authentication and before application execution.
2. **Plan.** `wire::selection::Checker` resolves names, arguments, list bounds, live restrictions and cost. It rejects an entire request or produces a `Checked` containing its schema, mode, id and root plan. Local refusals occupy response slots. Only the checker can construct that public execution input.
3. **Output.** The engine authorizes each accessible member, including held data and whole struct members. It binds raw `exec::Output` to the planned shape, checks parent identities, records errors and weighs the response. A custom `server::Execute` can use `Response::from_root` to validate slot envelopes and derive status; it remains responsible for schema and policy correctness.

## Module ownership

Read paths relative to `crates/growler/src/`. Dependencies point down the stack: `server → exec → wire → schema`. Higher layers also use lower layers directly. `schema` and `wire` build without a runtime.

| Area | Owns | Boundary it deliberately leaves elsewhere |
|---|---|---|
| `schema/` | Names, parsing, kind checks, immutable definitions, limits, printing | No transport or application values. A `schema::Index` is opaque but meaningful only in its issuing schema. |
| `wire/` and `wire/selection/` | CBOR, envelopes, validated windows, selection parsing, checking and planning | No resolvers. The plan lives here so checking works without `exec`. |
| `exec/engine.rs`, `exec/walk/` | Per-call policy, waves, batch admission, budgets and response frames | `bind.rs` handles returned values. `writes.rs` handles interrupted effects. Both use the same walk; neither runs an independent traversal of the request. |
| `exec/idempotency/`, `exec/live.rs` | Store contract, memory implementation, fingerprints and topic notifications | The application makes writes atomic, chooses topics and calls `notify`. The bus does not encode HTTP frames. |
| `exec/registry.rs`, `exec/data.rs` | Linked registration tables and task-scoped resolver data respectively | Registration is global; per-request data is scoped to the executing future. |
| `server/` | HTTP admission, body handling, routing, authentication, `Service`, logging, optional playground | `live/stream.rs` manages snapshots and subscriptions; `live/mod.rs` manages leases, the mailbox and frame sequencing. |
| `crates/growler-macros` | Derives, attribute checks and generated dispatch | Emits calls into the library's macro support. The macro crate has no reverse dependency on the library. |
| `crates/growler/js/client.js` | CBOR, requests, same-turn merging, projections, cancellation and live iteration | Ships inside `growler`; `js/call.test.mjs` and `js/call-tower.mjs` check its behavior. |

## Invariants and their limits

| Represented by | Excluded state | Still needs a runtime check |
|---|---|---|
| `MemberKind`, `Bound`, `RawItem` | A field with method arguments; a method key; a named `$root` type | Registration collisions and invalid combinations of schema types |
| `Slice::new`, `Part`, `Node`, `Body` | Reversed slice, two windows, plain fields mixed with `$on`, a refused node with executable children | The selected field must support the requested form |
| `Mode`, `Select`, `Shape`, `Variants` | A live write guard, an enum branch in an object shape, a list plan without a window | Actual type, tag, cardinality, budget and remaining time |
| `Completed`, `Target`, `Input`, `Ended` | Binding an unattached result or treating a cut call as a returned `Err` | Batch order and length. Missing results count as interrupted; surplus results are ignored. |
| `ObjectKey`, `Claim`, `Phase` | A raw null parent identity or settling the same hold twice | The key must identify the right row; a store must enforce generation and exclusivity atomically. |
| Response outcome and slot checks | Data alongside an envelope failure; arbitrary status on public root construction | `Value::Map` and resolver output are raw. Boundaries must reject or normalize duplicates. Required nulls still pass through. |

`server::Service` builds an engine per call from `Registered`, its authorizer, shared store and config. Supplying another store does not require a new executor. A hand-written executor must keep its advertised config and execution limits consistent. `Resolve` takes `&mut self`; the scheduler groups jobs without introducing parallel resolver execution.

## Decision records

The following are retrospective records of implemented decisions, dated 2026-12-12. **Implemented** describes this tree; it does not imply release or risk approval. Keep IDs stable. A change that reverses a decision should add a superseding record, update the protocol if observable, and link the evidence and affected threats.

| Record | Decision | Revisit when |
|---|---|---|
| [001](decisions/001-registration.md) | Rust declarations and one registered schema | Multiple independent APIs must coexist in a binary |
| [002](decisions/002-plans.md) | Named CBOR selections compile to bounded plans | A new operator or value kind changes scheduling |
| [003](decisions/003-policy.md) | Authenticate headers, authorize fields, filter rows in the application | A new identity source, tenant boundary or policy engine appears |
| [004](decisions/004-replay.md) | Replay write results under a scoped, expiring key | Durable retries or more than one writer process are required |
| [005](decisions/005-live.md) | Topic-driven full snapshots over the same POST | Resume, patches or distributed fan-out are needed |
| [006](decisions/006-client.md) | Coalesce compatible reads and project each result | Selection forms, write semantics or client typing change |
