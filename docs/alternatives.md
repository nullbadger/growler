# Choosing Growler

Consider a flight board that needs a flight's identifier, the city of its origin, and the stand for flights that are boarding. A page can name those fields in one Growler request. A missing stand can fail in its own slot without losing the rest of the board. The server still has to load the records, authorize each field and bound the work.

```js
const flight = wire.openCall(["flights", "get"], { id: 1 })
const row = await flight.fetch({
  ident: true,
  origin: { city: true },
  phase: { $on: { boarding: { stand: { code: true } } } },
})
```

Choose this model when one team controls a Rust service and its browser or Node client, views need different projections, and one process can own retries and live subscriptions. The [quick start](guide.md) runs a small service. The flight board in `crates/growler-example` demonstrates the larger pattern: a cheap live pulse prompts a board refetch because the full board exceeds the live cost cap.

## Alternatives and trade-offs

These are design comparisons, not benchmark results. Each alternative can be extended beyond its usual use.

| If the primary requirement is… | Consider | What changes with Growler |
|---|---|---|
| A typed selection language, fragments, introspection tooling, normalized caches or gateway composition | [GraphQL](https://spec.graphql.org/) | Selections are maps with local arguments, no query parser or fragment language. Data enums cover variant-specific fields. The client has neither generated types nor a normalized cache. |
| Cross-language service contracts and streaming procedures | [gRPC](https://grpc.io/docs/what-is-grpc/core-concepts/) or [Connect](https://connectrpc.com/docs/introduction/) | Clients select nested fields by name rather than calling a fixed response message or passing a field mask. Repeated names cost bytes; renaming is breaking. |
| Zero-copy message access or calls on an unresolved remote result | [Cap’n Proto RPC](https://capnproto.org/rpc.html) | Both ends materialize a value tree. Parent results precede children within one request; no cross-message promise pipelining. |
| Remote JavaScript objects and capability passing | [Cap’n Web](https://github.com/cloudflare/capnweb) | Growler returns selected data under a checked schema. An object key identifies a parent to the server; possession grants no authority. |
| Type inference shared by a TypeScript client and server | [tRPC](https://trpc.io/docs/) | The Rust declarations define the schema. Field names in the runtime JS client are strings; unknown fields fail at runtime. |
| Addressable, HTTP-cacheable resources or a conventional public API | Resource-oriented HTTP and [OpenAPI](https://spec.openapis.org/oas/latest.html) | A compound view uses `POST /growler` rather than a resource URL or a view-specific endpoint. Responses carry `no-store`. |

## Where the cost moves

- **One POST can still mean many queries.** Waves are serial. `@batch` groups calls; the default resolver loops. A storage-aware batch loader has to be written by the application.
- **The server knows the selection cost, not the query plan.** An unbounded list requires a window. The resolver must filter for visibility first, retrieve the range efficiently and account for examined rows. A small window alone does not imply a small scan.
- **Live exchanges bandwidth for simplicity.** The client replaces state on each snapshot. There is no patch reconciliation or replay cursor. A buffering proxy can defeat delivery.
- **Retries exchange memory for a limited guarantee.** The default store can forget a key. Durable side effects need an application-level uniqueness or reconciliation rule.

See [Architecture](architecture.md) for where these choices are implemented, [Protocol v1](protocol.md) for their observable behavior, and the [threat model](THREAT_MODEL.md) for the deployment assumptions.
