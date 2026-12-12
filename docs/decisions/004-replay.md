# ADR 004 · Replay effects, rebuild the response

**Implemented · 2026-12-12** · [Protocol: idempotency](../protocol.md#idempotency) · [Threat T-003](../THREAT_MODEL.md#23-threat-catalog)

**Context.** A client can lose its connection after a write commits. A replayed response tree would also freeze nested reads and their earlier failures. Treating an interrupted write as failed risks repeating a committed effect.

**Decision.** Claim `(caller, token)` exclusively and compare the canonical selection digest. File each effect under its parent identity, method, sent arguments and response path. Include aliases but exclude list indexes. Mark the effect unfinished before invoking application code. The claim owns a one-shot settlement callback, including on future drop.

| Resolver outcome | Store while the key survives | Same-key retry |
|---|---|---|
| `Ok` | Return record | Reauthorize, inject the record and execute other reads again |
| `Err` | No return for this effect | May run again; the resolver must not have committed |
| Cut, panic or missing batch result | Unfinished mark | Slot `conflict`; reconcile before resubmitting |
| Settlement cannot save the record | Hold remains in flight | Original request can be `unavailable`; retry conflicts until expiry |

**Alternatives.** Caching the whole tree would reuse stale projections. Assuming rollback on drop is unsound. Durable uniqueness in the application's transaction is the stronger choice for irreversible work.

**Consequences.** Memory is bounded and process-local. Expiration, eviction and restarts end protection. Even an active hold expires. Network-backed settlement cannot simply `await` in `Drop`. Repeated parent keys under the same list path can share an identity; avoid that shape for writes until [semantics are settled](../verification.md#open-decisions).

**Evidence.** The external store test, stale-hold tests, interrupted writes over sockets and reversed-alias regression are indexed in [verification](../verification.md).
