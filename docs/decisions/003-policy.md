# ADR 003 · Split identity, member access and row visibility

**Implemented · 2026-12-12** · [Authentication](../protocol.md#authn) · [Authorization](../protocol.md#authz) · [Security policy](../SECURITY.md)

**Context.** A resolver argument is caller-controlled. A field policy can see the caller and parent but does not know which rows the backing store will return.

**Decision.** Authenticate headers before reading the body. Apply the anonymous policy to introspection too. Ask `Authorize` before rendering held members and before adding an invocation to a batch. Filter rows at the data source before indexing a list. Use `not_found` for both hidden and missing rows where existence is private.

**Alternatives.** Endpoint-only authorization misses nested members. Resolver-only checks miss held fields and whole structs. Replacing denied list elements with holes reveals positions.

**Consequences.** `AllowAll` is the default field policy. A caller id scopes retries and live quotas, not database ownership. The embedder must validate tenant context, check every storage operation and decide when an existing stream must stop. `authenticate` and `allow` are synchronous. A trusted upstream identity header needs an authenticated, exclusive path to the router.

**Evidence.** `tests/server.rs` exercises anonymous admission; `true_on_a_struct_asks_the_authorizer_for_every_member` covers projections. Application row isolation requires [deployment tests](../THREAT_MODEL.md#41-security-test-cases).
