# ADR 006 · Merge reads without merging their results

**Implemented · 2026-12-12** · [Client contract](../protocol.md#two-client-surfaces) · [Threat T-006](../THREAT_MODEL.md#23-threat-catalog)

**Context.** Two components may read one field with different arguments, windows or enum selections. A shallow object merge can lose a call or expose the other component's projection. Aliasing a write could submit it twice.

**Decision.** Build one request for same-turn reads. Share compatible nodes, alias incompatible calls and return independent projections. Retry individual reads on covered whole-request size or selection failures. Give each write origin one key and one POST per turn; reject incompatible projections of the write before sending. A changed selection under a used key conflicts.

**Alternatives.** One POST per read avoids planning but multiplies round trips. A generated, cached client needs a schema build and invalidation policy. Returning the union to all readers breaks isolation between views.

**Consequences.** The client repeats selection rules and needs tests against the server. Merging is scoped to a `Wire` instance: do not share one pending queue across callers or change credentials mid-turn. `fetch` can represent null and slot failures separately. `value()` currently rejects a null leaf. Reads and independent writes in one flush are dispatched serially.

**Evidence.** `js/call.test.mjs` uses randomized cases. `js/call-tower.mjs` compares merged and isolated reads against the example server and checks the effect of a write retry.
