# Protocol v1

v1 protocol. The envelope is `v: 1`. “v0” below means cuts in this release, not a second wire version. Adding a field, method, argument with a default, or enum variant is allowed. Live, idempotency, error codes, and selection order do not change until `v: 2`. If code and this file disagree, the file wins until we change it.

Rust types and object impls define an application's schema. See the [worked API](https://github.com/nullbadger/growler/blob/master/crates/growler-example/src/tower.rs) and [sample requests](https://github.com/nullbadger/growler/tree/master/examples/requests/tower). For design rationale and implementation boundaries see [Architecture](architecture.md).

## Contract at a glance

- Code-first Rust server. A runtime client for the browser and Node. Next.js is not in this release.
- Transport is HTTP `POST /growler`, like GraphQL. One protocol URL. CBOR body in, CBOR body out. No GET for a call. No WebSocket. The server library also serves `GET /ready`. That route is not the protocol.
- Authn is one call over the HTTP headers. Any header may carry credentials. The protocol defines no token format and no required header.
- JSON data model. Field identity is the name. CBOR (RFC 8949). Object maps use text keys only. No field numbers, no ordinals, no CBOR tags.
- One operation: call `$root`. Its functions return the first objects. From an object you walk to nested objects. There is no service kind.
- Validate the envelope before any resolver runs. A bad field does not abort its siblings.
- The checker turns the selection into a plan. The executor runs that plan and nothing else. A node the checker did not see cannot run. A plan carries the schema it was made against, and that is the schema it runs on.
- Lists are bounded. An unbounded list must be selected with `$slice` or `$at`. The resolver receives that window and must not return more than it.
- A write is a call. `@mutate` means the function has a side effect. Execution is the same as a read.
- Subscriptions use the same selection and push full snapshots. `notify` is a topic bus. The default bus is one process.
- Errors are `{ "$error": { "code", "message", "details"? } }`. Check that key before treating a one-key map as a data enum.
- Identifiers match `[A-Za-z_][A-Za-z0-9_]*` and must not start with `$`. That covers schema names, and every selection key, because a selection key becomes a response key.

Cut from v0, on purpose: handles, cross-message pipelining, patches, schema generics, interfaces, open maps. See Deferred and Accepted. Introspection is in §2.

One request carries the nested call. Both sides build a value tree. The runtime JavaScript client names members with strings; it does not typecheck against the schema. Introspection is for humans and the playground.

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

The runtime JavaScript client does not know the schema, so it goes by the value. A `bigint` is sent as an integer. A `number` is sent as an integer when it is one: integral, not negative zero, and inside i64. Every other number is a float64. The server accepts an integer where the schema says `float`. On the way back an integer is a `number` up to `2^53-1` and a `bigint` above it; `new Wire({ ints: "bigint" })` makes every integer a `bigint`, so a field has one type. JSON debug output is not canonical. There is no generated client and no `.d.ts` for server fields.

`details`, when present, is a map of text to text. No nested maps. Omit it when empty.

No open maps in v0. That is why an error can be a reserved key instead of a tag. Clients check `$error` before reading a data-enum variant.

Codes:

`bad_request`, `bad_selection`, `unauthorized`, `forbidden`, `not_found`, `out_of_range`, `conflict`, `rate_limited`, `too_large`, `timeout`, `unavailable`, `internal`

Resolvers may only return those. Anything else is sent as `internal`. `details` hold a key once. Production responses omit panic text and datastore errors. A panic in a resolver is `internal` on that slot, and its siblings still answer. A panic anywhere else in the call is an `internal` envelope. The panic message goes to the panic hook, never to the client.

## 2. Schema

Rust types and `#[object]` impls define the schema. `#[derive(GrowlType)]` registers type metadata; `#[object(root)]` registers the entry point. `Schema::registered` builds and validates the runtime schema. The notation below is its canonical introspection representation. No ordinals. Renaming is breaking. Reordering declarations is not. Adding a field is not, if clients tolerate a slot error on a server that does not have it yet.

### Kinds

**scalar** — a built-in, or a name for one (`scalar Id = bytes` in runtime metadata). Same encoding as the underlying type. In Rust a named scalar is a one-field tuple struct with `#[growl(scalar)]`, and `timestamp` is `growler::Timestamp`.

Built-ins: `bool`, `int`, `float`, `string`, `bytes`, `timestamp`. Do not redeclare them.

**enum** — Rust-style variants with named fields. No tuple variants. No integer discriminants.

A unit enum has only field-less variants. Wire text. Unknown input variant is `bad_request`. Unknown output variant is kept as a string. A string that is not an identifier is not a variant: a resolver that returns one gets `internal` on that slot.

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

A struct can be selected whole, so its guarantees cannot depend on the selection. A list field of a struct must be `@bounded`, and so must a list of values in an enum variant. An unbounded one is a schema error. `true` still puts every member to the authorizer, at every depth; a denied member is `$error` in its place. A member the schema does not declare is not sent, a member that comes twice is sent once, and a member whose value is not of its declared type is `$error` / `internal` in its place.

**object** — graph node. The record is its scalar, enum, and struct fields, plus any object or list fields the parent resolver already filled. Missing fields have resolvers. May have methods. Cannot appear in an argument. `true` is `bad_selection`. From an object you walk to nested objects. A code-first object with data fields and resolvers needs a `@key`: without one the resolvers could never run, and `Schema::registered` refuses the schema at startup.

A page of objects is an object. `BookPage` is an object because `items` is `list<Book>`. A struct cannot say that.

**`$root`** — the only entry point. It is not an object and not a named type. A function named `__schema` is a schema error; that name is introspection. It has functions, and those functions return the first objects, or lists of them. A no-argument function may return a compartment object whose methods are the operations for that area (`$root.pets.add`, `$root.pets.filter`). A request starts at `$root`. The response mirrors it under `data.$root`. `$root: true` is `bad_selection`.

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

A unary request whose `$root` selection is exactly `__schema: true` returns the canonical runtime schema as a string at `data.__schema`. It is not a user field and does not appear in that document. Live is rejected. Authn still runs, and an anonymous request gets the schema only where anonymous calls are allowed. The server answers before user resolvers. The playground reads this metadata to show the API inferred from the registered Rust types and object impls.

The text is the notation of this section, and it is a contract: `Schema::parse` reads everything `Schema::print` writes and yields the same schema. A code-first schema prints its types in name order, so two builds of one program print the same text.

### Defaults

Argument defaults are scalar literals, including timestamp integers. Numbers may be negative. A string escapes `\\`, `\"`, `\n`, `\r` and `\t`. An omitted argument with a default gets the default: the checker fills it in, so every resolver sees it, whatever the Rust type of the parameter. An omitted `T?` without a default is null. Unknown argument keys are a slot error on that call, not an envelope error: `bad_selection`, like a missing argument. An argument value that is not of its declared type is `bad_request` on that call. The call does not run, and its siblings do.

## 3. Selection

A selection is a CBOR map. Clients do not concatenate query text.

Operators start with `$`. Unknown `$` keys are `bad_selection` on that node. Every other key is a field name or an alias. It becomes a key of the response, so it must be an identifier. A key that is not, at any depth and inside `$on`, is an envelope `bad_selection`: there is no legal slot to report it in.

| key | legal on | meaning |
|---|---|---|
| `$args` | method | argument map |
| `$field` | alias | schema name, when the map key is not the field name |
| `$at` | list | index, `int ≥ 0`. Result is the element. Positional, not identity |
| `$slice` | list | `[start, end)`, `0 ≤ start ≤ end`. Result is an array |
| `$on` | data enum | map of variant name → selection |

A node may carry every operator that is legal for its type. `$args` binds the call. Then at most one of `$at` or `$slice`. Then either `$on` on a single data enum or nested fields. Not both. `$slice` or `$at` on a non-list is `bad_selection`. Both on one node is `bad_selection`. `$on` on a list is `bad_selection`; use variant paths for its elements. `$args` on a field is `bad_selection`.

A field value is `true` or a map. `{}` is `bad_selection`. `true` on an object or service is `bad_selection`. `true` on a scalar, unit enum, or struct is the whole value. `true` on a data enum is the tag as text, never the fields. Nested fields on a scalar or a unit enum are `bad_selection`.

Calling the same field twice requires an alias. `$field` is not copied into the result.

### Data enums

Only the active variant's resolvers run. Other `$on` branches are still type-checked. A unit variant's result is `{ "available": null }`. If the active variant was not listed, the result is still `{ "<variant>": null }`. A branch selected with `true` is also `{ "<variant>": null }`: the tag, never the fields. A non-empty selection on a unit variant is `bad_selection`. A plain key next to `$on` is `bad_selection` on that node, and nothing beneath it runs: the answer to `$on` is keyed by variant, so a plain key could take the key of the active variant. `$on: {}` lists no variant and is answered like any `$on` whose active variant was not listed.

Path access names the variant: `state.checkedOut.by.name`. A different variant is `$error` / `conflict` on that slot, and the leaf promise rejects. `$on` does not reject. It returns the other variant's tag.

Both forms are checked the same way. Everything beneath a variant key goes through the same rules, the same cost, and the same limits, whichever form named the variant. On a list of data enums `$on` is not legal, and path access is how variant fields are selected: every element answers every named branch, with `conflict` for the variants it is not.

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

- `value()` resolves to the scalar, or rejects if that slot is `$error` or an ancestor is null or an error. The 0.2 client also rejects a null leaf as `not_found`. Use `fetch` to distinguish an absent optional from a failed slot. See [ADR 006](decisions/006-client.md).
- `fetch(select)` resolves when `status` is `ok` or `partial`. It rejects only on `status: error` or transport failure. If an ancestor is an error, it resolves to that `$error`.
- `read((row) => { row.title; row.author.name })` is `fetch` with the selection written as property reads.
- Server Components and any UI that can render a partial tree use `fetch(select)`. `value()` is for a value the page cannot do without.

Use `at(index)` and `slice(start, end)` to select list windows. Use `variant(name)` to traverse a data-enum variant.

The runtime client preserves the authored selection order. Aliases keep creation order. The server canonicalizes selections against its checked metadata for the idempotency hash.

Sibling reads created in the same turn and awaited together coalesce into one HTTP call. Sharing a POST does not change what a read receives. Two reads share a request node only when they make the same call, with the same arguments and window, in the same form: `true`, named fields, or `$on`. Otherwise the client gives the later read an alias. Two `$on` selections of one field share it when the branches they both name agree in form; a variant key has no alias. Each read resolves with the selection it made and nothing else, in a value of its own. Reads that only shared a POST do not share its limits either: if that POST fails as a whole with `bad_selection` or `too_large`, as an envelope failure or with `too_large` at `data.$root`, the client sends each read again on its own.

Mark a write with `openCall(path, args, { mutate: true })`. The write gets its own POST and one idempotency key. The key belongs to the write, not to one JavaScript object: the call and every call derived from it with `field`, `at`, `slice`, `variant` or `method` share it. Reads of one write that start in the same turn travel in that one POST, so reading two fields sends the write once. An alias of the write itself would be a second write, so reading one write whole and by field in the same turn is refused with `bad_selection` before anything is sent; one `fetch(select)` reads both. The same reads again are a retry: same key, same selection. A different selection under the same key is a `conflict` on the server, and a second write if the server has forgotten the key. The client rejects it with `conflict` before sending anything. A new `openCall` with the same arguments is a new submission and gets a new key. `method(name, args, { mutate: true })` on a value starts a write of its own. The caller may pass `idempotency` to supply the key. The client does not pipeline against a response that has not come back.

Clients ignore unknown keys on output maps, unknown unit-enum variants, and unknown data-enum variant names. `true` on a struct may include fields the client schema does not know. That is safe.

## 4. Wire

Canonical encoding is CBOR. Media type `application/cbor`.

Every Growler map:

- Text keys only. Integer keys are an envelope error.
- Duplicate keys are an envelope error. The server does not send one either: selection keys are unique, and a value a resolver returns is rebuilt against its type.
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
| `id` | yes | 1–64 bytes UTF-8, echoed after successful decoding. Earlier failures use `"0"`. |
| `$root` | yes | calls on the entry point |
| `idempotency` | no | 1–128 bytes. Only legal if the selection contains a `@mutate` method. See §6 |
| `live` | no | bool. `true` keeps the response open. See §7. Not valid with `@mutate`, and not with `idempotency`: that is `bad_request` |

Any other method is `405`. The selection is not put in the URL. Intermediaries do not cache this POST. The client uses `cache: 'no-store'`. An application cache must key on the caller and the selection, not on the URL.

A request without `live: true` has `Content-Type: application/cbor` both ways. One request map, one response map.

### Response

Call ran:

```json
{ "v": 1, "id": "req-1", "status": "ok", "data": {} }
```

`status` is `ok` or `partial`. `partial` means at least one `$error` in `data`. `data` is present in both. A call whose selected fields all fail is `partial`, not an envelope error.

For a unary call, the engine deadline, invocation cap, scan budget and cancellation stop further resolvers. When the engine can return a response, unrun slots are `$error` and completed slots keep their data. Above the response byte limit `data.$root` is `$error` / `too_large`, with status `partial` and no other data.

Envelope failure. The HTTP status is not 200. A 4xx means the request was refused and no resolver ran. A 5xx, including failed idempotency settlement or an executor timeout, can follow a committed write. A lost connection can leave no reply at all. See [Idempotency](#idempotency) before retrying.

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

The message of an envelope error does not repeat its code. Every response carries `Cache-Control: no-store`, `X-Content-Type-Options: nosniff` and `Vary: Accept, Accept-Encoding`. A 401 carries `WWW-Authenticate` when the authenticator names a challenge.

Envelope failures: bad CBOR, bad version, a selection key that is not an identifier, over the byte or cost limit, authn failure, missing `id`.

Slot failures: unknown field, unknown `$on` variant, bad arguments, resolver error, and a resolver return that is not of the declared type. That slot is `$error`. Siblings run. A client newer than the server degrades the unknown field instead of failing the page.

Unary execution finishes before encode, so `status` may be the first key. Unary bodies are not streamed.

### JSON debug

`Accept: application/json` on unary only.

- byte string → `{ "$bytes": "<base64url>" }`
- int or timestamp outside the JS safe range → `{ "$int": "<decimal>" }`
- `$error` maps unchanged

Live transport is CBOR only.

### Efficiency

CBOR removes JSON punctuation, base64, and decimal integers. It still repeats field names. v0 compression is HTTP `Content-Encoding` (`zstd` or `gzip`) on the CBOR body. A zstd request that asks the decoder for a window above 8 MiB is `bad_request`.

Packed CBOR (RFC 9395) may be negotiated later. Plain CBOR stays the canonical form. Do not add field numbers to make it fast.

## 5. Lists

Every list selection is bounded.

- `$slice: [start, end)` returns an array of the authorized window. `end - start` above the slice max is `bad_selection`. The tail past the end of the authorized list is omitted, not padded.
- Inside that produced array, a failed element is `$error` at that index. Failures are not dropped. The array stays aligned with the window.
- `$at: n` is the element at that index of the authorized list. Out of range is `$error` / `out_of_range` on that slot, not null.
- Neither `$at` nor `$slice`, and the field is `@bounded(n)`: the whole authorized list. More than n elements from a resolver is `$error` / `internal` on the list.
- Neither operator, and the field is not `@bounded`: `bad_selection`. No silent truncation.

These rules do not depend on where the list is. A list the parent record filled, a list inside a struct, and a list inside a variant are windowed the same way, and a `@bounded` list that holds more than its bound is `internal` wherever it came from.

Negative indexes are illegal. `$at` is not identity. The element at index 2 can change after an insert. Stable access is a method: `get(id)` or `friend(id)`. Several ids in one call are aliases of that method. `@batch` groups them. There is no list operator for identity. Whether a miss and a denial use the same error code is the method's choice. The wire does not rewrite it.

### Range resolvers

An unbounded list's Rust resolver receives `Window::At` or `Window::Slice` through `Ctx`. It must load only the requested authorized window. The runtime must not call a full-list loader to satisfy `$at` or `$slice`. A resolver that returns more than the asked length is `internal`.

An `@bounded` list may be a full-list resolver, or already filled on the parent record. `$slice` and `$at` are projections of that authorized list.

Indexes apply after authorization filtering. The sequence the client sees is the sequence it may read. A list resolver does not insert `forbidden` holes. Those holes are existence oracles.

## 6. Execution

### What aborts

1. Authenticate on the headers. Failure is an envelope error. So is an anonymous request, unless the server allows anonymous calls; that includes introspection. The body is not buffered, inflated, or decoded for a request that is refused here.
2. Check `Content-Type`. Anything but `application/cbor` is 415.
3. Read and decompress the body under the byte limit.
4. Decode under the byte and depth limits. Check version and id.
5. Type-check every known node, including cost. Unknown fields become slot errors and are not resolved. Over budget is an envelope error.
6. Run resolvers for the remaining nodes.

When the server refuses a request before step 3 it still takes what the client is sending off the socket, up to the request byte limit and for at most 2 seconds, and discards it. A server that answers and closes with a body in flight resets the connection, and the client may never see the answer.

Static cost, before execution:

```
each selected field costs the product of the enclosing window sizes
```

`$at` has window 1. `$slice` has window `end - start`. An `@bounded` field selected whole has window `n`. A list field itself costs its own window as well, and never less than one call per element around it: its resolver runs also when its window is empty. Default max cost is 1000. Over budget is an envelope `bad_selection`.

Cost is the upper bound on scheduled field resolvers, not on rows a badly written resolver might scan. The range rule is what keeps `$at` from becoming a table scan. A runtime cap of 1000 resolver invocations is a backstop, charged per unary call and per live snapshot. A batch of N costs N before the batch runs. If the group does not fit, none of it runs. Rows a resolver reports with `ctx.spend` draw on the same budget; a report that does not fit is a `too_large` for that resolver to return. When an invocation no longer fits the cap or the budget, resolvers stop and the slots that did not run are `too_large`. Cancellation is the only state that lives for a live stream.

The deadline is per call, default 5 seconds, starting when execution starts. It does not stack per resolver or per wave. It covers execution, not body read or response compression. A resolver that is still running at the deadline is dropped. Its slot and every slot that has not run are `timeout`, what already ran is returned, and the status is `partial`. A subscription snapshot uses the same deadline and a fresh invocation budget. Exceeding it on a snapshot sends `error` with `timeout`, then end. The client may resubscribe. If the executor has not returned 2 seconds after the deadline, the server answers with envelope `timeout` itself.

The response is weighed while it is built. When it passes the response byte limit, the call ends there: resolvers stop, none of the data is kept, and `data.$root` is `$error` / `too_large`. The limit counts 128 bytes for the envelope. Several keys may select one value that the parent record holds. Each takes its copy only when it is bound, and each copy counts, so aliases cannot make the server build more than the limit and one value.

When the deadline, the cap, or the budget stops resolvers, a value that a parent record already holds is still rendered. Only calls into the application stop.

### Null and error

- Parent `null`: do not call children. Result is `null`.
- Parent `$error`: do not call children.
- List element `$error`: siblings in the window still run.

### Resolver returns

A return is held to its schema type before it is sent. A scalar is the built-in its type declares; an integer is also accepted for `float`. An enum goes under the name of a variant, known to the schema or not. A list stays within its window or its bound. A struct selected with `true` is rebuilt member by member. An object is addressed by its `@key`: a null key is not a key. What does not fit is `$error` / `internal` on that slot, and its siblings are not affected. The server does not send a value of another type because a resolver returned one.

`null` is sent as it is, also where the type is not optional. That is not checked.

### Calls

Every call is breadth-first waves. A wave runs on the calling thread, one resolver after another. It is not a thread pool. Sibling order is not a promise. `@batch` groups same-field, same-parent-type calls and invokes `Resolve::resolve_batch` once. The default implementation calls `resolve` for each, and the code-first resolver uses that default: the body of a `#[growl(batch)]` method runs once per call. An embedder who needs one query writes that function. The annotation does not generate a loader. A `@mutate` method is a resolver that has a side effect. It is not a different phase, not a barrier, and not limited to one per call.

The authorizer runs per parent before that parent joins a batch. A denied parent is `$error` / `forbidden` or `unauthorized` and is not passed to the batch function. The field authorizer does not see list elements. Element visibility is the list resolver's job.

A field resolver is skipped when the parent record already contains that field. A code-first field resolver gets the parent record as `&self`: the object its parent resolver returned. The parent is not loaded again, however many of its fields have resolvers.

Children run after the parent function returns. That is the only ordering. A nested selection on `create` sees whatever `create` returned, the same way a nested selection on `get` sees whatever `get` returned. Sibling calls do not wait for each other and are not promised to observe each other's side effects.

`@mutate` exists so the transport does not repeat the function by accident:

- A live POST must not contain one. Snapshots re-execute. That is `bad_selection`.
- The client attaches one idempotency key to that write. Reading its fields again reuses the key. A new call is a new submission. A reload is a new submission.

If the function returns `Ok`, the side effect has happened, even when a nested resolver later fails. That failure is a `$error` under the result. `status` is `partial`. If the function returns `Err`, the slot is `$error`, children do not run, and the function is responsible for not having left a side effect. A disconnect does not un-call a function that already returned `Ok`.

A function may also not return at all: it is still running at the deadline, it panics, or the client leaves and the call is dropped. A resolver is dropped at an `await`, so what it did before that is not known. Its slot is `timeout` or `internal`.

A `$error` on or above a `@mutate` slot does not prove the function did not run. `timeout`, `internal`, `unavailable` and `too_large` can follow a side effect. Retry only with the same key and selection while the record is retained. If retention or the outcome is uncertain, reconcile with application state. Without a key, do not retry automatically.

### Idempotency

The runtime dedupes `@mutate` functions. It does not freeze the rendered tree.

If `idempotency` is set, the store key is `(caller, key, hash)`. `hash` is a SHA-256 digest of the name-ordered canonical CBOR of `$root`. Reordering declarations, selection keys, or argument keys does not change it. A node the server refuses on its own is part of that form, so the same key with that node corrected is another selection. The digest does not retain the selection bytes. Anonymous callers cannot set the key. That is `bad_request`. The same key with a different hash is `conflict`, and no `@mutate` function runs.

- Completed key, same hash: do not run the `@mutate` functions that already returned `Ok`. Inject each stored return record and re-execute the other resolvers against current state. A mutate that failed last time and returns `Ok` on this retry is stored. Echo the new request's `id`. A nested resolver that failed the first time is not frozen.
- Stored returns are keyed by parent type, parent `@key`, method name, argument values in name order, and the selected response path. The path contains aliases, never list indexes. Two aliases are two calls even with equal arguments: each replays its own return when keys are reordered. `Int(1)` and `Text("1")` are different. An idempotent mutate whose parent record has no `@key` is `conflict` and does not run.
- If the memory store cannot keep the return record, the call is `unavailable`. The write may already have happened. A retry of that key is `conflict` until the in-flight entry expires.
- In-flight key, same hash: `conflict`. This version does not wait. An in-flight entry expires with the same TTL. The memory store sweeps expired keys without waiting for that key to be looked up again.
- A full memory store evicts the least recently used completed key. A caller over its share of entries or bytes gives up its own oldest completed keys first. A return record above that share cannot be stored. In-flight keys are protected from eviction, but still expire. If no space can be made for a claim, it fails with `unavailable` before execution. A forgotten key is a miss: the write can run again. The byte limit measures records, not total process memory.
- A `@mutate` function returned `Ok`: store that return record, not the response tree. TTL 24 hours. Store it even if a nested resolver failed, and even if the client has disconnected. An expired key is a miss. The write can run again.
- A `@mutate` function returned `Err`: store nothing for that function. A retry runs it again.
- A `@mutate` function was started and did not return: store a mark for that function, not a return. Every retry answers its slot with `$error` / `conflict` and does not run it. The runtime does not guess what the first attempt did. The other functions of the call replay as above. A `@batch` group that did not return marks every function in it. To submit that write again, the application finds out what happened and uses a new key.

The default store is in-memory and correct for one process. An in-flight key is `conflict`. This protocol does not store keys on disk and does not talk to a database. `bind` and `serve` listen on a loopback address and refuse any other: the store and the bus of this package are one process. `router` hands the routes to a listener the application owns and checks nothing. Keeping that to one process, or giving it a store and a bus that several processes share, is then the application's job.

The runtime client sends a key on every POST marked `{ mutate: true }`. The key belongs to that write and is shared by every call derived from it. Reading the same fields again reuses it, including after a network error. If the write had finished, that retry answers with its stored return. If the server dropped it unfinished, the retry is `conflict` on the slot of the write. A new call with equal arguments is a new submission. Other resolvers on a replay run again and see current state.

### Authn

Identity comes from HTTP headers, never from a selection argument. A credential in the body is ignored. Default is closed: if the authenticator sets no caller, the response is `unauthorized` and no resolver runs. Anonymous is off unless the server enables it. The caller id `anonymous` belongs to anonymous requests; an authenticator cannot hand it out.

The server calls `authenticate(headers)`. It does not see the selection. It may reject or set the caller. It runs before the body is read to completion and before decompression, so a missing caller is `unauthorized` even when the body is garbage, and the body is not inflated. The caller is fixed for that POST, including a live stream. The next POST authenticates again.

```rust
fn authenticate(&self, headers: &HeaderMap) -> Result<Identity, exec::Error>;
```

Nothing in the protocol reads `Authorization`, a cookie name, or a JWT claim. A bearer token, an API key, `Cookie`, `X-Api-Key`, and a tenant header are all just headers the authenticator may look at. The library trait is one synchronous call over the headers, not an ordered async chain. An authenticator that needs a session store answers from a cache, or runs as a layer in front of the router and passes its result on in a header. `Bearer` and `CookieOrigin` are sample implementations. `Bearer` matches its scheme without regard to case and answers a 401 with `WWW-Authenticate: Bearer`.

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

A non-200 response is still an envelope. The client reads the body and uses `error.code` and `error.message`. `timeoutMs` aborts a unary POST, and the call rejects with code `timeout`: the client gave up, and whether the server ran the call is not known. `signal` aborts unary POSTs and live calls. `close()` ends one live call.

The HTTP stack owns hop-by-hop headers (`Host`, `Content-Length`, `Transfer-Encoding`). The application does not set those through this hook.

A route handler in front of Rust may forward the incoming headers, replace them, or set its own. This release does not include that adapter. The protocol does not mint a token for it.

### Authz

If an authorizer is installed, it runs before each field resolver and each method resolver, including on every subscription snapshot. It also runs before any member that a parent record already holds is rendered: an object field the parent filled, a struct member, a variant field, and every member of a struct selected with `true`. There is no way to render a member without asking it.

```rust
fn allow(caller: &Caller, field: &Field, parent: &Parent) -> Result<(), exec::Error>;
```

`field.owner()` names the type or variant that declares the member, so `User.email` and `Company.email` can be told apart. `parent` is the object the selection hangs off; for a member of a struct value it is the object that holds the struct. The call is synchronous, like `authenticate`.

Deny means the slot is `$error` and children do not run. The resolver does not run.

No authorizer: allowed. `bind` refuses an address that is not loopback.

Envelope `unauthorized` happens before any method runs, when the transport itself has no credentials. The server library does not name a header. `authenticate(headers)` returns a caller or a rejection. `Bearer` and `CookieOrigin` are two implementations. A cookie authenticator must require `Origin` in the allowlist.

A field denial is `forbidden` on that slot. To keep row existence private, perform the visibility check in the by-id lookup and return `not_found` for both a miss and a hidden row. The field authorizer does not see the row being fetched. The runtime does not rewrite one error code into another.

`@batch` groups calls to that member in the wave. Several friends are aliases of `friend`, not a list operator.

List indexes refer to the already-filtered list. A list field the caller cannot see at all is `forbidden` on that field. That does not reveal a member.

## 7. Subscriptions

Live is the same POST. The request sets `live: true`, so the response stays open. `Content-Type: application/cbor-seq`. Each item is a CBOR map. There is no second URL and no upgrade. `live` is a request flag, not a field annotation.

The first item is the initial snapshot, same shape as a unary response, plus `seq`. Later items replace it. `seq` starts at 1 and increases by one, with no gap: it is given out when an item is sent. The item that ends a stream carries the next `seq`. A reconnect starts at 1 again.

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
- A notify for a watched topic during execution schedules one more execution after the current one. No pile-up. Snapshots are written in order. A notify for a topic this call does not watch does not re-execute it. One exception: while the first snapshot of a call runs, and after a snapshot that watched other topics than the one before, the topics have no subscription yet, and any notify runs the snapshot once more.
- Caps: 32 live POSTs per caller, and a process-wide cap. Anonymous, if enabled, uses the caller id `anonymous` for that cap. A live selection whose cost exceeds the live cost cap is `bad_selection`.
- The server writes a `{ "v": 1, "id": "req-1", "kind": "ping" }` item every 30 seconds. That may refresh an idle timer. It does not disable proxy response buffering. A proxy that buffers a POST response until close will not deliver snapshots. Operators who terminate TLS in nginx must set `proxy_buffering off`. The handler sends `X-Accel-Buffering: no`. This is not a general internet subscription protocol.
- A slow consumer does not get a silently truncated snapshot. The server keeps one unsent snapshot. A newer one replaces it: the client would replace its state anyway, so only the latest matters. If a second snapshot would be replaced before the client has taken anything, the stream ends with `status: error` / `unavailable`.
- A snapshot that hits the deadline, a cap, or the response byte limit ends the stream with that error. A panic in a snapshot ends it with `internal`. When the server stops, every open stream gets a last item `status: error` / `unavailable`.
- There is no resume token. A reconnect is a new POST. The first item is the state.
- Server Components do not hold a live POST.

### Watches

`live: true` is not magic. Some resolver in the request registers at least one topic:

```rust
ctx.watch(b"book-comments:<id>");
```

If a live request finishes a snapshot with no `watch`, the subscription fails with `internal`. A resolver may watch on a unary request. That watch is ignored.

Topics are opaque bytes. They are not schema names and not sent to the client.

`notify(topic)` wakes subscribers in this process. `exec::live::Memory` is that bus. This protocol does not ship a cross-process bus. A live call keeps its subscription open while its next snapshot executes, so a subscription keeps a notify that arrives while nobody waits on it and reports it to the next wait.

When the last subscription watching a topic ends, that topic is dropped. There is no separate `unwatch` callback in this version.

Each live POST is its own execution and its own stream. Subscriptions woken by the same topic do not share a `@batch` window. N subscribers are N executions. There is no resume. A live selection over the live cost cap is `bad_selection`. A caller is limited to 32 live POSTs. Use live only for a small selection.

v0 snapshots can be wasteful. Patches need stable list identity and a merge algorithm. They are not in this version. `kind: "patch"` can be added later without changing unary call.

## 8. Rust server

```
crates/
  growler
  growler-macros
  growler-example
```

Applications depend on `growler`. That is the only package they add. Schema, wire, execution, and the HTTP server are modules of it. `server` and `macros` are default features. `playground` is separate and enables `server`. `exec` is the feature `server` and `macros` enable. `growler-example` is a demo, not part of the protocol. The server module takes an executor, an authenticator, and a notifier. It serves `POST /growler` and does not know an API key. The playground feature serves the explorer.

```rust
let service = Service::registered(&Limits::new())?.with_data(Arc::new(store));
let app = App::new(service, Bearer::new([("secret", "ada")]), live::Memory::new());
growler::server::serve("127.0.0.1:7878".parse()?, app).await?;
```

`Service` is the executor for a code-first API: the registered resolvers, request data for `ctx.data::<T>()`, an authorizer, and an in-memory idempotency store by default. `Service::with_store` supplies another `exec::idempotency::Store`. `Store::claim` returns a hold bound to the store, key and generation. `Claim::settle` consumes it once with what the writes returned. Both operations are synchronous, including settlement on cancellation. An application with a hand-written `Resolve` implements `Execute` itself. The executor owns the schema and the `exec::Config`; the server reads both from it. A checked selection carries its schema and the request id, so an engine cannot run it under another request or against another schema.

Procedural macros cannot live in the library crate. The `macros` feature depends on `growler-macros`. That crate is an implementation detail. Do not add it. The release uploads it first so `cargo add growler` can enable the feature. It must not depend on `growler`, including as a dev-dependency. Cargo resolves that dependency against the index, so the upload cannot start.

Rust types and resolver impls define the API directly. `#[derive(GrowlType)]` and `#[object]` register metadata and dispatchers. `Schema::registered(&limits)` validates the registered API at startup. It also refuses two Rust types that claim one schema name, and an object that has resolvers but no key.

The macros do not read type names. A Rust type is asked for its schema type through a trait, so an alias, a newtype, or a type from another crate maps like a built-in one, and a type that has no schema type is a compile error at the field. `bool` is `bool`. `i8`, `i16`, `i32`, `i64`, `u16` and `u32` are `int`. `f32` and `f64` are `float`. `String` is `string`, `Vec<u8>` is `bytes`, `Timestamp` is `timestamp`, `Option<T>` is `T?`, `Vec<T>` is `list<T>`. `u8`, `u64`, `usize` and `isize` are refused: an `int` is an i64. A resolver may return a value, an `Option`, a `Result`, or a `Vec<Result<T, exec::Error>>` whose failed elements become `$error` at their index. `#[growl(...)]` keys are checked by place: a key that means nothing where it stands, such as `mutate` on a field, is a compile error.

Arguments are ordinary Rust parameters:

```rust
async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Flight, exec::Error>;

async fn file_delay(&self, ctx: &Ctx<'_>, input: DelayInput) -> Result<Flight, exec::Error>;

async fn origin(&self, ctx: &Ctx<'_>) -> Result<Airport, exec::Error>;
```

The macro dispatcher decodes arguments and passes them. `ctx` is the caller, the list window, `watch`, `spend`, and cancellation. It is not an argument bag. A list method reads the window from `ctx`, charges examined rows with `spend`, and must not return more than that window. `ctx.window()` is `None` for a member that is not a list, and `Window::of` cuts a list that is held whole. An object or list-of-object field that the parent record did not fill is a resolver on that object. Its `&self` is the record the parent resolver returned. A field marked `#[growl(skip)]` is not part of the API and is not carried; in a resolver it has its default value. The parent key, `ctx.parent_key()`, is the object's `@key` fields, in declaration order. One key field is that value. Several are a map of those fields. No `@key` means there is no key, and missing fields are not resolvable. A hand-written resolver may return an object as its key alone; an optional `#[growl(skip)] async fn resolve(ctx, key..) -> Result<Self, exec::Error>` then loads the record. The runtime does not invent a second slice method. Resolvers are `async`. A method that does not wait is still an `async fn`. Dropping the response cancels the call. A by-id method is not denied by the field authorizer; the method returns `not_found` for a miss and a hidden row.

Transport: axum `POST /growler`. One codec. Direct CBOR encode. `Accept: application/json` is a debug encoding of the same response. It is not the protocol.

## 9. Browser and Node

```
js/
```

The runtime client constructs selections directly with `Wire` and `Call`. No query strings. Named argument objects.

The client is one ES module with no dependencies, `crates/growler/js/client.js`. It ships inside the Rust package: `growler::server::CLIENT_JS` is its text, for a server to serve next to the API, and the playground serves it at `/playground-client.js`. It is not on npm. The client does not import `fs` or `net`. It runs in the browser and in Node. `growler-react` and `growler-next` are not in this release.

A browser page on another origin needs a CORS layer in front of the router. The library adds none, and `OPTIONS` is 405. Every live call holds an HTTP/1.1 connection. Browser connection limits vary. HTTP/2 requires an appropriately configured listener or proxy; the packaged listener does not enable it.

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

Defaults. All configurable: `Limits` on the schema, `exec::Config` on the executor, `server::live::Limits` on the server, and `exec::idempotency::Memory::with_limits`.

| limit | default |
|---|---|
| request bytes | 256 KiB |
| response / snapshot bytes | 8 MiB |
| CBOR nesting of a request | 32 |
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
| idempotency entries / caller | half of the entries |
| idempotency bytes | 8 MiB |
| idempotency bytes / caller | half of the bytes |
| live POSTs / process | 256 |

Over the response byte limit: `too_large` at `data.$root`, no partial data. The call still answers as a call that ran. See §6. A response nests deeper than a request, because every list and every variant adds a level. The JavaScript client accepts 256 levels.

## 12. Logging

The server reports `id`, status, error code, duration, and slot-error paths, one entry per call and per live snapshot. It does not log arguments, field values, request headers, or raw CBOR. An internal slot logs the path and the code, not the resolver message. The wire message is the fixed string `internal`. A resolver that attaches `details` still sends that map. Do not put secrets in either.

Entries go to a hook, a function of the entry. The default prints them to standard error, one line per call and one per slot error. `App::with_log` installs another, and `|_| {}` drops them. The entry also names the caller, for an application that wants it; the default does not print it. The request id and the keys of a slot path are text the client chose. The default quotes them, so they cannot start a line or add a field.

## 13. Accepted

These are not holes. They are the v0 shape.

- Field names repeat on the wire. HTTP compression is the answer until packed CBOR exists.
- Live updates are full snapshots. A hot field re-runs its selection. There is no patch merge.
- The transport is POST. Intermediaries do not cache it. The selection stays out of the URL.
- One schema per process. Sum types over objects use data enums, not interfaces. Registration is process-global. A dependency that derives `GrowlType` joins the host API when the binary links it. A crate that is never named is not linked, and its types are absent without an error; `use that_crate as _;` is enough.
- `authenticate` and `allow` are synchronous. A check that needs I/O answers from a cache, or runs in a layer in front of the router.
- Waves are serial. Twenty fields that each wait on I/O wait one after another. `@batch` with a hand-written `resolve_batch` is the remedy.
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

Rust types in an application binary are the schema. `Schema::print()` is the introspection text. `__schema: true` returns that string. `crates/growler` is the published package. `crates/growler/tests/corpus/` holds the vectors the Rust and JavaScript codecs and the selection checker are both tested against.
