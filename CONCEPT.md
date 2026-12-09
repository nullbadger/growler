# Growler

v1 protocol. The envelope is `v: 1`. “v0” below means cuts in this release, not a second wire version. Adding a field, method, argument with a default, or enum variant is allowed. Live, idempotency, error codes, and selection order do not change until `v: 2`. If code and this file disagree, the file wins until we change it.

Worked API: [crates/growler-example/src/tower.rs](crates/growler-example/src/tower.rs). Worked calls: [examples/requests/tower/](examples/requests/tower/). Rust types and object impls are the source of truth.

## Decisions

- Code-first Rust server. A runtime client for the browser and Node. Next.js is not in this release.
- Transport is HTTP `POST /growler`, like GraphQL. One protocol URL. CBOR body in, CBOR body out. No GET for a call. No WebSocket. The server library also serves `GET /ready`. That route is not the protocol.
- Authn is one call over the HTTP headers. Any header may carry credentials. The protocol defines no token format and no required header.
- JSON data model. Field identity is the name. CBOR (RFC 8949). Object maps use text keys only. No field numbers, no ordinals, no CBOR tags.
- One operation: call `$root`. Its functions return the first objects. From an object you walk to nested objects. There is no service kind.
- Validate the envelope before any resolver runs. A bad field does not abort its siblings.
- Lists are bounded. An unbounded list must be selected with `$slice` or `$at`. The resolver receives that window and must not return more than it.
- A write is a call. `@mutate` means the function has a side effect. Execution is the same as a read.
- Subscriptions use the same selection and push full snapshots. `notify` is a topic bus. The default bus is one process.
- Errors are `{ "$error": { "code", "message", "details"? } }`. Check that key before treating a one-key map as a data enum.
- Identifiers match `[A-Za-z_][A-Za-z0-9_]*` and must not start with `$`.

Cut from v0, on purpose: handles, cross-message pipelining, patches, schema generics, interfaces, open maps. See Deferred and Accepted. Introspection is in §2.

## Why this exists

GraphQL selects fields, then pays for a text language, JSON text, and a separate subscription protocol. gRPC has a schema and no field graph. Cap'n Proto pipelines calls with ordinal structs. Cap'n Web already brought that pipelining to the browser, without a schema and without field selection.

Growler is a Rust server and a runtime JavaScript client. The client names fields with strings. It does not typecheck against the schema. Introspection is a string for humans and the playground, not a compile input. The payload is JSON-shaped CBOR.

## What single-pass means

One request carries the nested call. Unselected fields are not transferred. Both sides build a value tree and encode it as CBOR. That is not token-at-a-time, and it is not zero-copy.

It does not mean Cap'n Proto zero-copy, and it does not mean one execution pass. Child resolvers wait for their parents. Reads run in waves.

## 1. Values

```
scalar = null | bool | int | float | string | bytes | timestamp
value  = scalar | enum | list | struct | object | error
```

| schema | CBOR | notes |
|---|---|---|
| `bool` | bool | |
| `int` | integer | fits in i64. Not a float |
| `float` | float64 | |
| `string` | text | UTF-8 |
| `bytes` | byte string | never base64 |
| `timestamp` | integer | unix milliseconds. Not a tag. Distinct from `int` in the schema |
| unit enum | text | every variant has zero fields |
| data enum | map, one text key | key is the variant. Value is `null` or a field map |
| `list<T>` | array | |
| struct / object | map, text keys | result key order is selection order |
| absent optional | key omitted, or `null` | both mean empty. Prefer omit on output |
| error | `{ "$error": { "code", "message", "details"? } }` | replaces the value |

The runtime JavaScript client encodes schema `int` and `timestamp` as CBOR integers. Values above `2^53-1` are `bigint`. It never sends `1.0` for an `int`. JSON debug output is not canonical. There is no generated client and no `.d.ts` for server fields.

`details`, when present, is a map of text to text. No nested maps. Omit it when empty.

No open maps in v0. That is why an error can be a reserved key instead of a tag. Clients check `$error` before reading a data-enum variant.

Codes:

`bad_request`, `bad_selection`, `unauthorized`, `forbidden`, `not_found`, `out_of_range`, `conflict`, `rate_limited`, `too_large`, `timeout`, `unavailable`, `internal`

Resolvers may only return those. Anything else is sent as `internal`. Production responses omit panic text and datastore errors.

## 2. Schema

Rust types and `#[object]` impls define the schema. `#[derive(GrowlType)]` registers type metadata; `#[object(root)]` registers the entry point. `registered_schema` builds and validates the runtime schema. The notation below is its canonical introspection representation. No ordinals. Renaming is breaking. Reordering declarations is not. Adding a field is not, if clients tolerate a slot error on a server that does not have it yet.

### Kinds

**scalar** — a built-in, or a name for one (`scalar Id = bytes` in runtime metadata). Same encoding as the underlying type.

Built-ins: `bool`, `int`, `float`, `string`, `bytes`, `timestamp`. Do not redeclare them.

**enum** — Rust-style variants with named fields. No tuple variants. No integer discriminants.

A unit enum has only field-less variants. Wire text. Unknown input variant is `bad_request`. Unknown output variant is kept as a string.

A data enum has at least one variant with fields. Full value is a one-key map: `{ "checkedOut": { "due": 1790812800000 } }` or `{ "available": null }`. Exactly one key. Unknown input variant is `bad_request`. Unknown output variant is `{ "<name>": null }` with no fields.

Variant fields follow struct rules, plus object types. An object-typed variant field makes the enum output-only. It cannot appear in an argument. Adding the first field to a unit enum, or to a unit variant, changes the encoding. That is breaking. Adding an optional field to an existing data variant is safe.

There is no `union` and no `interface`. A value that is one of several objects is a data enum whose fields are those objects:

```
enum Author {
  person { person: Person }
  org { org: Org }
}
```

Shared fields are selected inside each `$on` branch. That is verbose. It is the v0 substitute for interfaces, and it uses one encoding.

**struct** — value. Fields are scalars, enums, structs, or lists of those. No objects, no services, no resolvers, no `@batch`. Passed by value. `true` returns the whole value. A partial selection is a projection.

**object** — graph node. The record is its scalar, enum, and struct fields, plus any object or list fields the parent resolver already filled. Missing fields have resolvers. May have methods. Cannot appear in an argument. `true` is `bad_selection`. From an object you walk to nested objects.

A page of objects is an object. `BookPage` is an object because `items` is `list<Book>`. A struct cannot say that.

**`$root`** — the only entry point. It is not an object and not a named type. It has functions, and those functions return the first objects, or lists of them. A no-argument function may return a compartment object whose methods are the operations for that area (`$root.pets.add`, `$root.pets.filter`). A request starts at `$root`. The response mirrors it under `data.$root`. `$root: true` is `bad_selection`.

**list** — `list<T>`. See §5.

**method** — a function with arguments. Arguments are scalars, unit enums, data enums with no object fields, structs, or lists of those. Not objects, not output-only enums. Lives on `$root` or on an object.

Optional is `T?`. Non-null is the default. `null` is not an error. An error is not `null`.

There is no `Query` / `Mutation` / `Subscription` root. Effects are annotations.

### Annotations

| annotation | on | meaning |
|---|---|---|
| `@mutate` | method | the function has a side effect. Same call as a read |
| `@batch` | field or method returning one object or scalar | grouped in the same wave, including method arguments. Not valid on lists |
| `@bounded(n)` | list field | size is guaranteed ≤ n, and n ≤ the slice max. A selection may omit `$slice` |
| `@key` | object field | identity for resolving unfilled fields. One field or several, in declaration order. No `@key` means the object is not resolvable by a subset and must be returned in full |

Unknown annotations are schema errors.

### Introspection

A unary request whose `$root` selection is exactly `__schema: true` returns the canonical runtime schema as a string at `data.__schema`. It is not a user field and does not appear in that document. Live is rejected. Authn still runs. The server answers before user resolvers. The playground reads this metadata to show the API inferred from the registered Rust types and object impls.

### Defaults

Argument defaults are scalar literals, including timestamp integers. An omitted optional with a default gets the default. An omitted `T?` without a default is null. Unknown argument keys are a slot error on that call, not an envelope error.

## 3. Selection

A selection is a CBOR map. Clients do not concatenate query text.

Operators start with `$`. Unknown `$` keys are `bad_selection` on that node.

| key | legal on | meaning |
|---|---|---|
| `$args` | method | argument map |
| `$field` | alias | schema name, when the map key is not the field name |
| `$at` | list | index, `int ≥ 0`. Result is the element. Positional, not identity |
| `$slice` | list | `[start, end)`, `0 ≤ start ≤ end`. Result is an array |
| `$on` | data enum | map of variant name → selection |

A node may carry every operator that is legal for its type. `$args` binds the call. Then at most one of `$at` or `$slice`. Then `$on`, and only when the node's value is a data enum, not a list. Then nested fields. `$slice` or `$at` on a non-list is `bad_selection`. Both on one node is `bad_selection`. `$on` on a list is `bad_selection`; it belongs on the element selection. `$args` on a field is `bad_selection`.

A field value is `true` or a map. `{}` is `bad_selection`. `true` on an object or service is `bad_selection`. `true` on a scalar, unit enum, or struct is the whole value. `true` on a data enum is the tag as text, never the fields.

Calling the same field twice requires an alias. `$field` is not copied into the result.

### Data enums

Only the active variant's resolvers run. Other `$on` branches are still type-checked. A unit variant's result is `{ "available": null }`. If the active variant was not listed, the result is still `{ "<variant>": null }`. A non-empty selection on a unit variant is `bad_selection`.

Path access names the variant: `state.checkedOut.by.name`. A different variant is `$error` / `conflict` on that slot, and the leaf promise rejects. `$on` does not reject. It returns the other variant's tag.

`@batch` is allowed on a variant field that returns one object or scalar. Lists inside variants still follow §5.

### Two client surfaces

Intermediate nodes are not thenable. Leaf access is.

```ts
const book = wire.openCall(["books", "get"], { id })
const name = await book.field("author").method("friend", { id }).field("name").value()

const data = await book.fetch({
  title: true,
  author: { name: true },
})
```

- `value()` resolves to the scalar, or rejects if that slot is `$error` or an ancestor is null or an error.
- `fetch(select)` resolves when `status` is `ok` or `partial`. It rejects only on `status: error` or transport failure.
- Server Components and any UI that can render a partial tree use `fetch(select)`. `value()` is for a value the page cannot do without.

Use `at(index)` and `slice(start, end)` to select list windows. Use `variant(name)` to traverse a data-enum variant.

The runtime client preserves the authored selection order. Aliases keep creation order. The server canonicalizes selections against its checked metadata for the idempotency hash.

Sibling reads created in the same turn and awaited together coalesce into one HTTP call. The client rewrites collisions to aliases. Mark a write with `openCall(path, args, { mutate: true })`; it gets its own POST and an idempotency key allocated for that call object. Calling `fetch` again on the same call reuses the key. A new `openCall` with the same arguments is a new submission and gets a new key. The caller may pass `idempotency` to supply the key. The client does not pipeline against a response that has not come back.

Clients ignore unknown keys on output maps, unknown unit-enum variants, and unknown data-enum variant names. `true` on a struct may include fields the client schema does not know. That is safe.

## 4. Wire

Canonical encoding is CBOR. Media type `application/cbor`.

Every Growler map:

- Text keys only. Integer keys are an envelope error.
- Duplicate keys are an envelope error.
- Definite length only. Indefinite length is an envelope error.
- No tags. A tag is an envelope error.
- Result key order follows the selection. Not RFC 8949 canonical order.
- The request byte limit applies to decoded CBOR. Compressed input is decompressed with that same cap. Over the cap is `too_large`.

### POST

`POST /growler`

```json
{
  "v": 1,
  "id": "req-1",
  "$root": { "me": { "name": true } }
}
```

| key | required | meaning |
|---|---|---|
| `v` | yes | must be `1` |
| `id` | yes | 1–64 bytes UTF-8, echoed |
| `$root` | yes | calls on the entry point |
| `idempotency` | no | 1–128 bytes. Only legal if the selection contains a `@mutate` method. See §6 |
| `live` | no | bool. `true` keeps the response open. See §7. Not valid with `@mutate` |

Any other method is `405`. The selection is not put in the URL. Intermediaries do not cache this POST. The client uses `cache: 'no-store'`. An application cache must key on the caller and the selection, not on the URL.

A request without `live: true` has `Content-Type: application/cbor` both ways. One request map, one response map.

### Response

Call ran:

```json
{ "v": 1, "id": "req-1", "status": "ok", "data": {} }
```

`status` is `ok` or `partial`. `partial` means at least one `$error` in `data`. `data` is present in both. A call whose selected fields all fail is `partial`, not an envelope error.

Envelope failure. No resolver ran. The HTTP status is not 200:

| code | HTTP |
|---|---|
| `unauthorized` | 401 |
| `forbidden` | 403 |
| `bad_request`, `bad_selection`, `out_of_range` | 400 |
| `not_found` | 404 |
| `conflict` | 409 |
| `too_large` | 413 |
| `rate_limited` | 429 |
| `timeout` | 504 |
| `unavailable` | 503 |
| `internal` | 500 |

```json
{ "v": 1, "id": "req-1", "status": "error", "error": { "code": "bad_selection", "message": "" } }
```

`ok` and `partial` stay HTTP 200. A slot `$error` is not an HTTP error. A wrong `Content-Type` is 415. Once a live stream has started, a later failure is an `application/cbor-seq` item, not a changed status.

Envelope failures: bad CBOR, bad version, over the byte or cost limit, authn failure, missing `id`.

Slot failures: unknown field, unknown `$on` variant, bad arguments, resolver error. That slot is `$error`. Siblings run. A client newer than the server degrades the unknown field instead of failing the page.

Unary execution finishes before encode, so `status` may be the first key. Unary bodies are not streamed.

### JSON debug

`Accept: application/json` on unary only.

- byte string → `{ "$bytes": "<base64url>" }`
- int or timestamp outside the JS safe range → `{ "$int": "<decimal>" }`
- `$error` maps unchanged

Live transport is CBOR only.

### Efficiency

CBOR removes JSON punctuation, base64, and decimal integers. It still repeats field names. v0 compression is HTTP `Content-Encoding` (`zstd` or `gzip`) on the CBOR body.

Packed CBOR (RFC 9395) may be negotiated later. Plain CBOR stays the canonical form. Do not add field numbers to make it fast.

## 5. Lists

Every list selection is bounded.

- `$slice: [start, end)` returns an array of the authorized window. `end - start` above the slice max is `bad_selection`. The tail past the end of the authorized list is omitted, not padded.
- Inside that produced array, a failed element is `$error` at that index. Failures are not dropped. The array stays aligned with the window.
- `$at: n` is the element at that index of the authorized list. Out of range is `$error` / `out_of_range` on that slot, not null.
- Neither `$at` nor `$slice`, and the field is `@bounded(n)`: the whole authorized list. More than n elements from a resolver is `$error` / `internal` on the list.
- Neither operator, and the field is not `@bounded`: `bad_selection`. No silent truncation.

Negative indexes are illegal. `$at` is not identity. The element at index 2 can change after an insert. Stable access is a method: `get(id)` or `friend(id)`. Several ids in one call are aliases of that method. `@batch` groups them. There is no list operator for identity. Whether a miss and a denial use the same error code is the method's choice. The wire does not rewrite it.

### Range resolvers

An unbounded list's Rust resolver receives `Window::At` or `Window::Slice` through `Ctx`. It must load only the requested authorized window. The runtime must not call a full-list loader to satisfy `$at` or `$slice`. A resolver that returns more than the asked length is `internal`.

An `@bounded` list may be a full-list resolver, or already filled on the parent record. `$slice` and `$at` are projections of that authorized list.

Indexes apply after authorization filtering. The sequence the client sees is the sequence it may read. A list resolver does not insert `forbidden` holes. Those holes are existence oracles.

## 6. Execution

### What aborts

1. Authenticate on the headers. Failure is an envelope error. The body is not read or inflated.
2. Read and decompress the body under the byte limit.
3. Decode under the byte and depth limits. Check version and id.
4. Type-check every known node, including cost. Unknown fields become slot errors and are not resolved. Over budget is an envelope error.
5. Run resolvers for the remaining nodes.

Static cost, before execution:

```
each selected field costs the product of the enclosing window sizes
```

`$at` has window 1. `$slice` has window `end - start`. An `@bounded` field selected whole has window `n`. Default max cost is 1000. Over budget is an envelope `bad_selection`.

Cost is the upper bound on scheduled field resolvers, not on rows a badly written resolver might scan. The range rule is what keeps `$at` from becoming a table scan. A runtime cap of 1000 resolver invocations is a backstop, charged per unary call and per live snapshot. A batch of N costs N before the batch runs. If the group does not fit, none of it runs. Cancellation is the only state that lives for a live stream.

The deadline is per call, default 5 seconds, starting when execution starts. It does not stack per resolver or per wave. It covers execution, not body read or response compression. A subscription snapshot uses the same deadline and a fresh invocation budget. Exceeding it on a call is envelope `timeout`. Exceeding it on a snapshot sends `error` with `timeout`, then end. The client may resubscribe.

### Null and error

- Parent `null`: do not call children. Result is `null`.
- Parent `$error`: do not call children.
- List element `$error`: siblings in the window still run.

### Calls

Every call is breadth-first waves. A wave runs on the calling thread, one resolver after another. It is not a thread pool. Sibling order is not a promise. `@batch` groups same-field, same-parent-type calls and invokes `Resolve::resolve_batch` once. The default implementation may loop. An embedder who needs one query writes that function. The annotation does not generate a loader. A `@mutate` method is a resolver that has a side effect. It is not a different phase, not a barrier, and not limited to one per call.

The authorizer runs per parent before that parent joins a batch. A denied parent is `$error` / `forbidden` or `unauthorized` and is not passed to the batch function. The field authorizer does not see list elements. Element visibility is the list resolver's job.

A field resolver is skipped when the parent record already contains that field.

Children run after the parent function returns. That is the only ordering. A nested selection on `create` sees whatever `create` returned, the same way a nested selection on `get` sees whatever `get` returned. Sibling calls do not wait for each other and are not promised to observe each other's side effects.

`@mutate` exists so the transport does not repeat the function by accident:

- A live POST must not contain one. Snapshots re-execute. That is `bad_selection`.
- The client attaches an idempotency key to that call object. A second fetch on the same call reuses it. A new call is a new submission. A reload is a new submission.

If the function returns `Ok`, the side effect has happened, even when a nested resolver later fails. That failure is a `$error` under the result. `status` is `partial`. If the function returns `Err`, the slot is `$error`, children do not run, and the function is responsible for not having left a side effect. A disconnect does not un-call a function that already returned `Ok`.

### Idempotency

The runtime dedupes `@mutate` functions. It does not freeze the rendered tree.

If `idempotency` is set, the store key is `(caller, key, hash)`. `hash` is a SHA-256 digest of the name-ordered canonical CBOR of `$root`. Reordering declarations does not change it. The digest does not retain the selection bytes. Anonymous callers cannot set the key. That is `bad_request`. The same key with a different hash is `conflict`, and no `@mutate` function runs.

- Completed key, same hash: do not run the `@mutate` functions that already returned `Ok`. Inject each stored return record and re-execute the other resolvers against current state. A mutate that failed last time and returns `Ok` on this retry is stored. Echo the new request's `id`. A nested resolver that failed the first time is not frozen.
- Stored returns are keyed by parent type, parent `@key`, method name, and argument values, not by list index. `Int(1)` and `Text("1")` are different. Two aliases with different arguments do not share a record. An idempotent mutate whose parent has no `@key` is `conflict` and does not run.
- If the memory store cannot keep the return record, the call is `unavailable`. The write may already have happened. A retry of that key is `conflict` until the in-flight entry expires.
- In-flight key, same hash: `conflict`. This version does not wait. An in-flight entry expires with the same TTL. The memory store has a max entry count and sweeps expired keys without waiting for that key to be looked up again.
- A `@mutate` function returned `Ok`: store that return record, not the response tree. TTL 24 hours. Store it even if a nested resolver failed, and even if the client has disconnected. An expired key is a miss. The write can run again.
- A `@mutate` function returned `Err`: store nothing for that function. A retry runs it again.

The default store is in-memory and correct for one process. An in-flight key is `conflict`. This protocol does not store keys on disk and does not talk to a database. Loopback is the default bind. A public address is refused while the idempotency store or the notifier is in-memory.

The runtime client sends a key on every POST marked `{ mutate: true }`. The key belongs to that call object. A second `fetch` on the same call reuses it, including after a network error. A new call with equal arguments is a new submission. Other resolvers on a replay run again and see current state.

### Authn

Identity comes from HTTP headers, never from a selection argument. A credential in the body is ignored. Default is closed: if the authenticator sets no caller, the response is `unauthorized` and no resolver runs. Anonymous is off unless the server enables it.

The server calls `authenticate(headers)`. It does not see the selection. It may reject or set the caller. It runs before the body is read to completion and before decompression, so a missing caller is `unauthorized` even when the body is garbage, and the body is not inflated. The caller is fixed for that POST, including a live stream. The next POST authenticates again.

```rust
fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, ExecError>;
```

Nothing in the protocol reads `Authorization`, a cookie name, or a JWT claim. A bearer token, an API key, `Cookie`, `X-Api-Key`, and a tenant header are all just headers the authenticator may look at. The library trait is one synchronous call over the headers, not an ordered async chain. `Bearer` and `CookieOrigin` are sample implementations.

An authenticator that trusts `Cookie` must also require `Origin` in the server allowlist. A missing or foreign `Origin`, or `Sec-Fetch-Site: cross-site`, is `unauthorized`. An authenticator that does not trust `Cookie` has no `Origin` rule.

The client sends a header map, or a function that returns one, on every POST:

```js
new Wire({
  url,
  headers: async () => ({
    authorization: `Bearer ${token}`,
    "x-api-key": key,
    "x-tenant": tenant,
  }),
  timeoutMs: 5000,
})
```

A non-200 response is still an envelope. The client reads the body and uses `error.code` and `error.message`. `timeoutMs` and `signal` abort a unary POST. Live already closes on abort.

The HTTP stack owns hop-by-hop headers (`Host`, `Content-Length`, `Transfer-Encoding`). The application does not set those through this hook.

A route handler in front of Rust may forward the incoming headers, replace them, or set its own. This release does not include that adapter. The protocol does not mint a token for it.

### Authz

If an authorizer is installed, it runs before each field resolver and each method resolver, including on every subscription snapshot:

```rust
fn allow(caller: &Caller, field: &Field, parent: &Parent) -> Result<(), ExecError>;
```

Deny means the slot is `$error` and children do not run. The resolver does not run.

No authorizer: allowed. A non-loopback bind is refused while the idempotency store or the notifier is in-memory.

Envelope `unauthorized` happens before any method runs, when the transport itself has no credentials. The server library does not name a header. `authenticate(headers)` returns a caller or a rejection. `Bearer` and `CookieOrigin` are two implementations. A cookie authenticator must require `Origin` in the allowlist.

A field denial is `forbidden` on that slot. Denying a by-id method in the authorizer tells the caller the id exists, because the method never runs. Do not do that. The method returns `not_found` for both a miss and a hidden row. The runtime does not rewrite one error code into another.

`@batch` groups calls to that member in the wave. Several friends are aliases of `friend`, not a list operator.

List indexes refer to the already-filtered list. A list field the caller cannot see at all is `forbidden` on that field. That does not reveal a member.

## 7. Subscriptions

Live is the same POST. The request sets `live: true`, so the response stays open. `Content-Type: application/cbor-seq`. Each item is a CBOR map. There is no second URL and no upgrade. `live` is a request flag, not a field annotation.

The first item is the initial snapshot, same shape as a unary response, plus `seq`. Later items replace it. `seq` starts at 1 and increases by one. A reconnect starts at 1 again.

```json
{ "v": 1, "id": "req-1", "status": "ok", "seq": 1, "data": {} }
{ "v": 1, "id": "req-1", "status": "ok", "seq": 2, "data": {} }
```

An item with `status: "error"` ends the stream. The client aborting the POST ends it. That is unsubscribe.

Rules:

- The selection must type-check as a call and contain no `@mutate`. `live` must be a bool. Otherwise the response is one unary map, or an envelope error.
- A notify re-executes the whole selection and appends a new snapshot. The client replaces local state. It does not merge.
- Every selected field is re-read. None of them fire the stream by themselves. `notify` does.
- Authz runs on every snapshot.
- A notify during execution schedules one more execution after the current one. No pile-up. Snapshots are written in order.
- Caps: 32 live POSTs per caller, and a process-wide cap. Anonymous, if enabled, uses the caller id `anonymous` for that cap. A live selection whose cost exceeds the live cost cap is `bad_selection`.
- The server writes a `{ "v": 1, "id": "req-1", "kind": "ping" }` item every 30 seconds. That may refresh an idle timer. It does not disable proxy response buffering. A proxy that buffers a POST response until close will not deliver snapshots. Operators who terminate TLS in nginx must set `proxy_buffering off`. The handler sends `X-Accel-Buffering: no`. This is not a general internet subscription protocol.
- A slow consumer does not get a silently truncated snapshot. The server drops an unsent snapshot once, then ends the stream with `status: error` / `unavailable` if the client is still behind.
- There is no resume token. A reconnect is a new POST. The first item is the state.
- Server Components do not hold a live POST.

### Watches

`live: true` is not magic. Some resolver in the request registers at least one topic:

```rust
ctx.watch(b"book-comments:<id>");
```

If a live request finishes a snapshot with no `watch`, the subscription fails with `internal`. A resolver may watch on a unary request. That watch is ignored.

Topics are opaque bytes. They are not schema names and not sent to the client.

`notify(topic)` wakes subscribers in this process. `MemoryNotifier` is that bus. This protocol does not ship a cross-process bus.

When the last subscription watching a topic ends, that topic is dropped. There is no separate `unwatch` callback in this version.

Each live POST is its own execution and its own stream. Subscriptions woken by the same topic do not share a `@batch` window. N subscribers are N executions. There is no resume. A live selection over the live cost cap is `bad_selection`. A caller is limited to 32 live POSTs. Use live only for a small selection.

v0 snapshots can be wasteful. Patches need stable list identity and a merge algorithm. They are not in this version. `kind: "patch"` can be added later without changing unary call.

## 8. Rust server

```
crates/
  growler
  growler-example
```

Applications depend on `growler`. That is the only package they add. Schema, wire, execution, and the HTTP server are modules of it. `server` and `macros` are default features. `playground` is separate and enables `server`. `exec` is the feature `server` and `macros` enable. `growler-example` is a demo, not part of the protocol. The server module takes the checked schema, an execute function, an authenticator, and a notifier. It serves `POST /growler` and does not know an API key. The playground feature serves the explorer.

Procedural macros cannot live in the library crate. The `macros` feature depends on `growler-macros`. That crate is an implementation detail. Do not add it. The release uploads it first so `cargo add growler` can enable the feature. It must not depend on `growler`, including as a dev-dependency. Cargo resolves that dependency against the index, so the upload cannot start.

Rust types and resolver impls define the API directly. `#[derive(GrowlType)]` and `#[object]` register metadata and dispatchers. `registered_schema(&limits)` validates the registered API at startup. Arguments are ordinary Rust parameters:

```rust
async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Flight, ExecError>;

async fn file_delay(&self, ctx: &Ctx<'_>, input: DelayInput) -> Result<Flight, ExecError>;

async fn origin(&self, ctx: &Ctx<'_>) -> Result<Airport, ExecError>;
```

The macro dispatcher decodes arguments and passes them. `ctx` is the caller, the list window, `watch`, `spend`, and cancellation. It is not an argument bag. A list method reads the window from `ctx`, charges examined rows with `spend`, and must not return more than that window. An object or list-of-object field that the parent record did not fill is a resolver on that object. The parent value is the object's `@key` fields, in declaration order. One key field is that value. Several are a map of those fields. No `@key` means missing fields are not resolvable. The runtime does not invent a second slice method. Resolvers are `async`. A method that does not wait is still an `async fn`. Dropping the response cancels the call. A by-id method is not denied by the field authorizer; the method returns `not_found` for a miss and a hidden row.

Transport: axum `POST /growler`. One codec. Direct CBOR encode. `Accept: application/json` is a debug encoding of the same response. It is not the protocol.

## 9. Browser and Node

```
js/
```

The runtime client constructs selections directly with `Wire` and `Call`. No query strings. Named argument objects.

The client package does not import `fs` or `net`. It runs in the browser and in Node. `growler-react` and `growler-next` are not in this release.

A page that must tolerate a missing field uses `fetch` and renders the slot error. `value` rejects. Do not hold a live POST during a server render. A live view is its own POST. Aborting it unsubscribes.

## 10. Evolution

Safe:

- Add a field, method, argument with a default, enum variant, or optional field on an existing data variant.
- Reorder declarations. Aliases keep creation order. The idempotency hash is name order, so a reorder does not change it.

A new client against an old server gets `bad_selection` on the unknown field and the rest of the call. Prefer shipping the server first. Do not require it.

Breaking:

- Rename or remove a field, method, argument, enum variant, or type.
- Change a type, or change `T?` to `T`.
- Add a field to a unit enum, or to a unit variant of a data enum.
- Lower a `@bounded` cap below what clients select.
- Change a method from read to `@mutate` or the reverse.

No wire ids. Two names means two fields.

## 11. Limits

Defaults. All configurable.

| limit | default |
|---|---|
| request bytes | 256 KiB |
| response / snapshot bytes | 8 MiB |
| CBOR nesting | 32 |
| selection depth | 16 |
| selection nodes | 256 |
| slice length | 100 |
| static cost | 1000 |
| resolver invocations | 1000 |
| call deadline | 5s |
| live POSTs / caller | 32 |
| live selection cost | 8 |
| ping interval | 30s |
| idempotency TTL | 24h |
| idempotency entries | 4096 |
| live POSTs / process | 256 |

Over the response byte limit: `too_large`, no partial body.

## 12. Logging

The server logs `id`, status, error code, duration, and slot-error paths. It does not log arguments, field values, request headers, or raw CBOR. An internal slot logs the path and the code, not the resolver message. The wire message is the fixed string `internal`. A resolver that attaches `details` still sends that map. Do not put secrets in either.

## 13. Accepted

These are not holes. They are the v0 shape.

- Field names repeat on the wire. HTTP compression is the answer until packed CBOR exists.
- Live updates are full snapshots. A hot field re-runs its selection. There is no patch merge.
- The transport is POST. Intermediaries do not cache it. The selection stays out of the URL.
- One schema per process. Sum types over objects use data enums, not interfaces. Registration is process-global. A dependency that derives `GrowlType` joins the host API.
- Positional `$at` exists because ordered windows exist. It is not how you name a person. Identity is a method such as `get(id)`.
- Miss and deny are application error codes. The wire does not collapse them. v0 does not require those paths to take the same time.
- Watch topics are opaque bytes. The application owns equality between `watch` and `notify`. A mismatch is an application bug. The runtime cannot see it.

## 14. Deferred

Not designed. Do not half-implement.

- Capabilities, pass-by-reference, and pipelining a second message against an in-flight promise. That is a new version, not a flag.
- Patches.
- Packed CBOR negotiation.
- Generics, interfaces, open maps.
- A mutate that automatically notifies. The handler calls `notify`.
- Federation, three-party routing, gRPC or GraphQL gateways.

## 15. Layout

```
growler/
  README.md
  CONCEPT.md
  WHY.md
  SECURITY.md
  neomake.conf
  examples/
    requests/tower/
  crates/growler/
  crates/growler-example/src/tower.rs
  js/
```

Rust types in an application binary are the schema. `Schema::print()` is the introspection text. `__schema: true` returns that string. `crates/growler` is the published package.
