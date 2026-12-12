# ADR 002 · Execute a checked plan

**Implemented · 2026-12-12** · [Protocol §§3–6](../protocol.md#3-selection) · [Threats T-002 and T-004](../THREAT_MODEL.md#23-threat-catalog)

**Context.** In 0.1 an enum path could reach work the checker had not priced. Independently interpreting the same selection in the checker and executor makes every new form a potential divergence.

**Decision.** Encode the selection as named CBOR maps. Compile it once against a schema into typed shapes and refusals. Require a window on unbounded lists. Price a member at least once per enclosing element, even for an empty window. Bound execution separately by time, invocations, reported scans and response size. Bind returned values against the plan. Errors stay in their slots when siblings can still run.

**Alternatives.** Rewalking the request would duplicate operator rules. Rejecting every partially invalid request would simplify the plan but break older servers' ability to answer known fields. Binary ordinals would need stable field-number allocation.

**Consequences.** Names cost bytes and renames break clients. Resolver calls are bounded; storage work and allocations inside application code still depend on the application. A malformed node containing both `$on` and plain fields is refused as a unit to avoid duplicate response keys. Confirmation of that compatibility choice is [pending](../verification.md#open-decisions).

**Evidence.** `tests/corpus/selection.json`, `tests/guarantees.rs` and the hostile-output checks in `tests/support/auto.rs` cover the checker/executor boundary.
