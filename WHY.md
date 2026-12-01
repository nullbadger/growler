# Why Growler

GraphQL selects fields, then spends the win on a text language, JSON text, and a second protocol for subscriptions.

gRPC is a schema and a binary RPC. It has no nested field graph. A screen that wants `author.friends[2].name` gets a new message, or the whole author.

Cap'n Proto pipelines calls. The wire is ordinal structs, not JSON. Cap'n Web brought that pipelining to the browser, without a schema and without field selection, so the client receives objects it did not ask for.

Growler is the overlap that was left: one schema, per-field resolvers, a JSON-shaped CBOR tree, one HTTP POST. The protocol is [CONCEPT.md](./CONCEPT.md). This file is the argument, not a second spec.

## What you stop paying for

### A query language

A GraphQL client builds a string. The server parses it. Variables are a second map beside the string. Persisted queries exist because the string does not belong in a URL, and then it is in a URL anyway.

A Growler selection is a CBOR map. Arguments live on the call, under `$args`. There is nothing to concatenate, nothing to inject, and nothing for an intermediary to cache under the wrong caller. The selection is not in the URL. The only verb is `POST /growler`.

### A second protocol for live

GraphQL subscriptions are a WebSocket, or multipart, or a vendor dialect on top of the query language. The selection shape changes. Reconnect is a different client.

Live Growler is the same POST. The body stays open as `application/cbor-seq`. Each item is a full snapshot of the same selection. Abort unsubscribes. There is no upgrade and no second URL.

Snapshots, not patches. A hot field re-runs. That is deliberate. Patches are a merge protocol, and v0 does not have one.

### A third root for writes

GraphQL splits the graph into `Query`, `Mutation`, and `Subscription`, then grows a flat function list under `Mutation` that repeats ids the query already knew how to walk.

Growler has one entry, `$root`. Its functions return compartment objects. Operations live on those objects.

```
$root.pets.get(id: 1) { name status }
$root.pets.filter(status: "available") { name }
$root.pets.add(input: { ... }) { id name }
$root.store.placeOrder(input: { ... }) { id status }
```

A write is a call. `@mutate` marks the side effect so a live re-execution and a blind retry do not run it twice. It is not a different phase, not a barrier, and not limited to one per request. There is no `Query` / `Mutation` / `Subscription` type.

### Null as a synonym for failure

GraphQL `null` means empty, denied, missing, or failed. Non-null then bubbles and deletes the parent, so one bad field takes the page.

Growler non-null is the default. `null` is empty. Failure is `{ "$error": { "code", "message" } }` in that slot. Siblings run. A call whose fields all fail is `partial`, not an envelope error. A client newer than the server degrades the unknown field and renders the rest.

The code set is closed: `bad_request`, `bad_selection`, `unauthorized`, `forbidden`, `not_found`, `out_of_range`, `conflict`, `rate_limited`, `too_large`, `timeout`, `unavailable`, `internal`. A resolver may not invent another. Production responses do not include panic text.

### The unbounded list

A GraphQL list is unbounded unless every field author remembers a limit, or the API adopts a connection convention (`edges`, `node`, `cursor`, `pageInfo`) and every client learns it. Cost plugins guess, because the schema did not say how big the list is.

Every Growler list selection is bounded.

- `@bounded(n)` may be selected whole. More than `n` from a resolver is an error on the list.
- Otherwise the client sends `$slice: [start, end)` or `$at`. Neither, and the field is not bounded, is `bad_selection`. No silent truncation.
- `$at` is a position in the caller's authorized list. It is not identity. The element at index 2 can change after an insert.
- Identity is a method: `get(id)`, `friend(id)`. Several ids in one call are aliases of that method. `@batch` groups them.

Indexes apply after authorization filtering. A list resolver does not insert `forbidden` holes. Those holes are existence oracles. A method that must not reveal a row returns `not_found` itself. The runtime does not rewrite `forbidden` into `not_found`.

An unbounded list's resolver is a slice resolver. `$at` must not load the table to return one row.

### Auth as a field argument

GraphQL does not say where identity comes from. Servers invent a context. Clients sometimes put a user id in the selection, which is then a second identity the resolver is tempted to trust.

Growler identity comes from HTTP headers, never from the body. A credential in the selection is ignored. The server calls `authenticate(headers)`. That function does not see the method, the path, or the selection. It runs before the body is read and before decompression, so a missing caller is `unauthorized` even when the body is garbage, and the body is not inflated.

Nothing in the protocol reads `Authorization`, a cookie name, or a JWT claim. A bearer token, an API key, `Cookie`, and a tenant header are headers that function may look at. Cookie auth must also require an allowed `Origin`. An authenticator that does not trust `Cookie` has no `Origin` rule.

The authorizer, if installed, runs per field before the resolver. Deny is a slot error. Children do not run. Denying a by-id method there leaks existence, because the method never runs. A non-loopback bind is refused while the idempotency store or the notifier is in-memory.

### Cost after the database is on fire

GraphQL cost analysis is optional, and it cannot see the fan-out of an unbounded list until the resolvers run.

Growler prices the selection before any resolver runs. Each field costs the product of the enclosing window sizes. `$at` is 1. `$slice` is `end - start`. An `@bounded` field selected whole is `n`. Over the budget is an envelope `bad_selection`. The deadline is per call, not per resolver, and it does not stack per wave.

That bound is on scheduled field resolvers, not on rows a bad resolver might scan. The range rule is what keeps `$at` off a table scan.

### The loader you hoped someone wrote

N+1 in GraphQL is a missing `DataLoader`. The schema cannot say the field is batchable. A new resolver forgets, and the type checker does not care.

`@batch` is on the field. The engine groups same-field, same-parent-type calls in a wave and invokes `resolve_batch` once. The default implementation may loop. The annotation does not generate a loader, and the schema cannot see whether that function hits the store once. An embedder who needs one query writes the batch function. A denied parent never enters the batch.

### Retry that double-charges

GraphQL has no standard idempotency. A timed-out mutation is a guess.

A call marked `{ mutate: true }` gets an idempotency key for that call object. A second `fetch` on the same call reuses it. A new call with the same arguments is a new submission. The store key is `(caller, key, hash)`. `hash` is a SHA-256 digest of the name-ordered canonical CBOR of the selection. The same key and a different selection is `conflict`, and the write does not run. A completed key does not run a write that already returned `Ok`. It injects the stored return and re-reads the rest against current state. In-flight is `conflict`. The store is in-memory. A crash can double-apply.

### Structs that are not objects

GraphQL has one object kind. A value type grows resolvers. `true` is not a way to say "the whole value".

A Growler struct is a value. `true` returns it. A partial selection is a projection. It cannot contain an object or a resolver.

An object is a graph node. `true` is `bad_selection`. You name the fields. A page of books is an object, because `items` is `list<Book>`. A struct cannot say that.

### Unions, interfaces, and `__typename`

GraphQL interfaces and unions need fragment spreads and a typename convention. Clients drift. Servers add types the fragments do not cover.

Growler has data enums. One encoding: `{ "checkedOut": { "due": 1790812800000 } }` or `{ "available": null }`. `$on` selects per variant. Shared fields are repeated in each branch. That is verbose. It is one encoding, and it is the v0 substitute for interfaces. There is no fragment language.

### Bytes and time

GraphQL has no bytes and no timestamp. Both become strings, then three custom scalars, then base64 in JSON.

Growler `bytes` is a CBOR byte string. `timestamp` is unix milliseconds, an integer, not a tag, and not a string. Integers above `2^53-1` are `bigint` in the runtime JavaScript client. The client never sends `1.0` for an `int`.

### The stringly server

A GraphQL resolver is a method if you use a framework that generates one. A hand-rolled server matches field names. The match is the API.

Growler derives the API from Rust types and `#[object]` impls. The dependency is the `growler` package. `server` and `macros` are features. Resolvers are ordinary methods:

```rust
async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Flight, ExecError>;
async fn search(&self, ctx: &Ctx<'_>, q: String, limit: i64) -> Result<Vec<Flight>, ExecError>;
async fn file_delay(&self, ctx: &Ctx<'_>, input: DelayInput) -> Result<Flight, ExecError>;
```

`ctx` is the caller, the list window, `watch`, `spend`, and cancellation. Arguments are parameters. The macro dispatcher decodes them.

The macro dispatcher is the only string match. Adding a method to the impl adds the API field and its runtime metadata together.

## Against the neighbors

| | Field graph | Schema | Binary | Names, not numbers | One HTTP POST | Live is the same call |
|---|---|---|---|---|---|---|
| GraphQL | yes | yes | no | yes | often, plus GET and a socket | no |
| gRPC / Connect | no | yes | yes | no | no | a different method |
| Cap'n Proto | calls, not fields | yes | yes | no | no | no |
| Cap'n Web | calls, not fields | no | yes | yes | no | no |
| tRPC | no | TypeScript only | no | yes | one procedure per view | no |
| REST / OpenAPI | no | of resources | no | yes | one URL per resource | no |
| Growler | yes, one process, untyped client, no cache | yes, Rust only | CBOR, names repeat | yes | yes, always 200 for slots; envelope failures are HTTP statuses | snapshots on one POST, not a proxy-safe subscription |

The other rows are the usual default. GraphQL can use a binary response. REST can return one compound document. gRPC can project fields where the API defines a mask. None of those is a resolver graph with a window on every list.

gRPC wins when the operation is one method and the payload is a message both sides already agreed to, especially between services that want ordinals and streaming RPCs. Growler does not replace that. It replaces the DTO you write because the UI wanted three fields off a graph.

Cap'n Proto wins on zero-copy and on pipelining a second call against an in-flight promise. Growler does neither. Field names repeat. Compression is HTTP `Content-Encoding` on the CBOR body. Cross-message pipelining is a future version, not a flag. Do not pick Growler to beat Cap'n Proto at its own game.

tRPC wins when both sides are TypeScript and each screen can have its own procedure. It does not select fields, it does not speak to a Rust server, and a new view is a new function. Growler is one Rust schema and a runtime JavaScript client that names fields with strings. It does not generate that client.

REST wins for a resource with a URL, a cache, and no nested selection. The moment the client needs the pet, its category, and its tags, REST is either three round trips or a bespoke compound resource. Growler is the compound resource, declared as a selection, not as another endpoint.

## What you write

Rust types and impls:

```rust
#[derive(GrowlType)]
#[growl(object)]
struct Flights;

#[object]
impl Flights {
    #[growl(batch)]
    async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Flight, ExecError> {
        Store::current(ctx)?.read(|data| data.flight(id)).await
    }
}
```

Client, not a string:

```js
const flight = wire.openCall(["flights", "get"], { id: 1 })
const ident = await flight.field("ident").value()

const data = await flight.fetch({
  ident: true,
  origin: { code: true, city: true },
})
```

`fetch` is for a tree the page can render in part. `value` is for a value the page cannot do without. Intermediate calls are not thenable. Server Components and anything that must show a partial tree use `fetch`.

Sibling reads created in the same turn coalesce into one POST. An `await` between them splits the batch. A call marked `{ mutate: true }` gets an idempotency key for that call object. A new call is a new submission.

## What this is not

These are refused, not missing.

- Not a GraphQL, gRPC, or REST replacement. The table scores this tree, not a later product.
- No generated client and no client cache. `@key` is a server resolve hook. Every navigation refetches. A field graph without a cache is a one-shot tree.
- One process. A public address is refused while idempotency and notify are in-memory.
- No field numbers. Renaming is breaking. Adding a field is not, if the client tolerates a slot error. Two names are two fields.
- No GET, no WebSocket, no query in the URL.
- No interfaces, generics, open maps, or federation. Introspection is one reserved read, `__schema`.
- No capabilities and no cross-message pipelining. That is a new version.
- No patches. Live is snapshots on a direct connection. A proxy that buffers the POST response will not deliver them. There is no resume.
- No automatic notify on `@mutate`. The handler calls `notify`.
- Not zero-copy. Not a claim that names are cheaper than ordinals. Packed CBOR can be negotiated later. Plain CBOR stays canonical.

## Where it is

The contract is [CONCEPT.md](./CONCEPT.md). Limits of this release are in the README status. The worked API is [tower.rs](./crates/growler-example/src/tower.rs). The board does not fit the live cost cap. The page watches a pulse and refetches.
