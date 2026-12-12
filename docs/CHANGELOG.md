# Changelog

Versions of the `growler` package. `growler-macros` carries the same number.

## 0.2.0

0.2 fixes what a review of 0.1.0 found, and it is not compatible with it. Do not use 0.1.0: the [security policy](https://github.com/nullbadger/growler/blob/master/docs/SECURITY.md) lists why. The wire envelope is still `v: 1`. A client written for 0.1 keeps working, with the differences under "Protocol".

### Fixed

- **Checker bypass.** Naming a data-enum variant by path (`state.checkedOut.by`) skipped the selection checker for everything beneath it: slice length, list bounding, cost, the node limit, and the rule that a live call contains no `@mutate`. The checker now returns a plan, and the executor runs that plan and nothing else.
- **Authorizer bypass.** A struct selected with `true` was returned without asking the authorizer. Every member is asked now, at every depth.
- **List windows.** `$at` and `$slice` were ignored for lists inside structs and variants, and a list a parent record filled was not held to its `@bounded` cap.
- **Introspection as anonymous.** `__schema` answered before the anonymous policy was applied.
- **Quadratic decoding.** A map with many keys cost quadratic time. 50,000 keys took 3.2 s; they take milliseconds.
- **Idempotency store.** The default store refused every keyed write, from every caller, once it held 4,096 keys. It now forgets its oldest completed keys, per caller first. Its byte limit measures the stored records. A caller is held to half of the entries and to half of the bytes, so one caller cannot push out the keys of the others, with many keys or with large returns.
- **Cost of an empty window.** A list selected with `$slice: [n, n]` cost nothing, and neither did anything beneath it, although its resolver was called once for every element around it. A selection of such lists under a large window was priced at about that window and ran until the invocation cap stopped it. A list field now costs at least one call per element around it, so the cost is an upper bound on resolver calls again.
- **Resolver returns.** What a resolver returned was sent as it was. A resolver bug could make the server send a scalar of another type than the schema declares, an enum under a tag that is not a name, or a struct with one key twice, which no decoder of this protocol accepts. A return is now held to its schema type, and what does not fit is `internal` on that slot.
- **Double writes.** A replay whose `$args` keys came in another order ran the write again. The JavaScript client sent a write once per field read. Both are fixed.
- **Interrupted writes.** A keyed write that was still running at the deadline, that panicked, or whose client disconnected, ran again when the client retried with the same key. It is now remembered as unfinished, and a retry answers its slot with `conflict` instead of running it.
- **Write identity.** Two aliases of the same method with equal arguments overwrote each other's returns on retry. Each now replays its own return, independently of selection order. Stored effect ids use SHA-256 of canonical CBOR. A parent record cannot supply a method result. A malformed `@key` is `internal` before any child resolver runs.
- **Envelope failure after a write.** A call that hit the invocation cap, the scan budget, the deadline, or the response byte limit answered with an envelope failure even when a write had already happened. It now answers with data.
- **Response size.** The response byte limit was applied after the whole response had been built, and aliases could multiply a value a parent record held. The response is weighed while it is built, and the call stops at the limit.
- **Panics.** A panic in a resolver dropped the connection. It is an `internal` slot now, and a panic anywhere else is an `internal` envelope.
- **Live.** A notify on any topic re-executed every live call. A dropped snapshot left a gap in `seq` and could leave the client stale. A panic ended a stream silently.
- **Selection keys.** `$error`, the empty string, `a.b`, and keys with newlines were accepted as aliases.
- **Logging.** Slot-error paths were never logged. Client text could forge log lines.
- **Refusals.** A refusal sent while the client was still sending its body could be lost to a connection reset. The server now takes the rest of that body off the socket first, up to the request limit.
- **JavaScript client.** An error on an intermediate path segment was lost. `-0` was sent as `0`, and `1e19` threw. A negative integer one below the i64 range was accepted and decoded to the wrong value. Inherited properties such as `constructor` were read as response fields. `open()` ignored `signal`. Reads merged into one POST could resolve with another read's data, reject with a false `conflict`, or all fail before anything was sent, when they selected one field in two forms, with two argument sets, or with two windows. `fetch` resolved with the union of every selection merged into its call, in an object all of them shared.
- **Macros.** A `#[growl(...)]` key in a place where it means nothing was ignored: `mutate` on a field left a write unmarked. It is a compile error now. `i32` and the other integer and float widths did not compile. Negative and quoted defaults failed at startup. A default on an `Option` parameter was ignored. `#[growl(name)]` on a type was ignored. Two types with one name were merged and panicked on the first request. The entity was loaded once per resolver field.
- **Packaging.** No license file, no repository link, a README that said the package was unpublished, conformance tests that could not run from the package, and a lockfile with yanked and vulnerable versions.

### Protocol

- A selection key that is not an identifier is an envelope `bad_selection`.
- Variant path access is checked exactly like `$on`. A variant selected with `true` is `{ "<variant>": null }` in both forms. On a list of data enums, path access selects variant fields.
- Nested fields on a scalar are `bad_selection`.
- A plain key next to `$on` is `bad_selection` on that node, and nothing beneath it runs. Before, it was an error on that key, next to the answer to `$on`, where a key named like the active variant met the key of that variant. `$on: {}` is answered like any `$on` that does not list the active variant. Such a node is refused when the selection is read, like any malformed node, so a write in it is not a write of the selection: it does not make a live request illegal, and it does not make an idempotency key legal.
- `$field` that is not an identifier refuses its node as `invalid field name` wherever it stands. On a variant path it was `unknown variant`.
- An argument value that is not of its declared type, an unknown enum variant among them, is `bad_request` on that call. Before, it was `bad_selection`. An unknown or missing argument is still `bad_selection`.
- `$root: true` is an envelope `bad_selection`. Before, it was `bad_request`.
- `live: true` with `idempotency` is an envelope `bad_request`, whatever the selection holds.
- A list field costs at least one call per element around it, also when its own window is empty.
- A resolver return that is not of its declared type is `internal` on that slot. An enum tag must be an identifier; a variant the schema does not know is still kept.
- A node the server refuses on its own is part of the idempotency hash.
- A list field of a struct, and a list of values in an enum variant, must be `@bounded`. `$root.__schema` and a type named `list` are schema errors.
- A unary call that has started always answers with data. When the deadline, the invocation cap, or the scan budget stops it, the status is `partial` and the slots that did not run are `timeout` or `too_large`. Before, these were envelope failures, and the cap and the budget were `bad_selection`.
- A response over the byte limit is `partial` with `too_large` at `data.$root`, and none of its data. Before, it was an envelope `too_large`.
- "not resolvable" is `internal`, not `bad_selection`: it is the server's mistake.
- A 4xx envelope failure means no resolver ran. A 5xx means the outcome is not known.
- A keyed `@mutate` function that was started and did not return is `conflict` on its slot for every retry of that key. Before, the retry ran it again.
- Envelope messages no longer repeat the code.
- An anonymous request is refused before its `Content-Type` is checked.
- Live: `seq` has no gaps. An unsent snapshot is replaced by a newer one. Every stream the server ends has a last item that says why, also when the server stops. A notify re-executes a call only for a topic the call watches, except while its topics are not subscribed yet: during its first snapshot, and after a snapshot that watched other topics.
- Responses carry `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, and `Vary`. A 401 may carry `WWW-Authenticate`.
- `Bearer` matches its scheme without regard to case.

### Rust API

Names. A type is named in the module that gives it its context, and the module is part of the name where it is used: `exec::Error`, `idempotency::Memory`, `selection::Checker`.

| 0.1 | 0.2 |
|---|---|
| `WireValue` | `wire::Value`, also `growler::Value` |
| `WireError`, `SchemaError`, `ExecError` | `wire::Error`, `schema::Error`, `exec::Error` |
| `ExecConfig` | `exec::Config` |
| `SelectionChecker`, `CheckedSelection`, `SlotFailure` | `wire::selection::{Checker, Checked, Refusal}` |
| `wire::{Selection, Selected, Node}` | `wire::selection::{Selection, Selected, Node}` |
| `Idempotency`, `MemoryIdempotency`, `IdemKey`, `IdemLookup`, `Claim` | `exec::idempotency::{Store, Memory, Key, Lookup, Claim}` |
| `Notify`, `LiveWait`, `MemoryNotifier`, `Subscription`, `Wait` | `exec::live::{Notify, Waiter, Memory, Subscription, Wait}` |
| `ServerHandle` | `server::Handle` |
| `registered_schema`, `schema_source` | `Schema::registered`, `Schema::registered_source` |
| `output_wire(output)` | `output.into_wire()` |

Types. Where 0.1 held a combination that must not occur, 0.2 has a type that cannot hold it:

- `Window` has no `Scalar`. `FieldCall::window` and `Ctx::window` return `Option<Window>`: only a list has one. `Window::Slice` holds a `selection::Slice`, which is built with `Slice::new(start, end)` and never ends before it starts. `Window::limit` returns a number, and `Window::of(items)` is public.
- `Output::Object { key, filled }` accepts `Option<Value>`: `None` is an object without a key, where 0.1 wrote `id: Value::Null`. The executor checks the declaration and passes `Option<exec::ObjectKey>` to `Parent::Entity`. `ObjectKey::value()` exposes the checked value. `Ctx::parent_key()` replaces `Ctx::parent_value()`.
- `schema::TypeId::Defined` takes an opaque `schema::Index`. Obtain an id through `Schema::lookup` or a checked member.
- Hand-written executors use `Response::from_root(id, root)?` instead of `Response::ok` or `partial`. Pass the map below `data.$root`. The constructor validates slot envelopes and infers status. `Codec::encode_value` rejects repeated keys at any depth.
- A selection key holds `Body::Refused(reason)` or `Body::Asked(node)`. A node has at most one of `$at` and `$slice` (`selection::Part`), and selects `Node::Leaf`, `Node::Fields`, or `Node::On`.
- `Request::from_value` refuses a value that holds a key twice, at any depth, and `live` with `idempotency`.
- `schema::MemberKind` is `Field { key }` or `Method { args, mutate }`: only a field has a key, only a method has arguments and can mutate. `ResolvedType::list_bound` returns `Option<Bound>`, with `Bound::Unbounded` and `Bound::AtMost(n)`. `Schema::type_name` and `Schema::keys` are gone.
- `Store::claim` answers `Lookup::Claimed { claim, returns }`. `Claim::new` captures a one-shot settlement callback. `claim.settle(returns)` consumes the claim, so callers cannot substitute another key or store. `commit`, `merge`, `abort`, and `release` are gone.
- `exec::Error::with_details` keeps a key once.
- Both crates forbid `unsafe` code.

Serving:

- `server::Service` serves a code-first API: `Service::registered(&limits)?`, then `with_data`, `with_authorizer`, `with_store`, `with_config`. It replaces the hand-written `Execute`, `Resolve`, engine-per-request and `scope` glue.
- `App::new(execute, authenticate, notifier)`. The schema comes from the executor: `Execute::schema`. `Execute::config` replaces `deadline` and `max_invocations`. `Execute::call` takes the checked selection, the identity, and the budget.
- `bind(addr, app)` and `serve(addr, app)` take the address and return `std::io::Result`, as does `server::Handle::shutdown`. `Listen`, `BindMode`, and `prepare` are gone.
- `App::with_log(|entry| ..)`, `App::with_live_limits`, `App::with_routes`, `App::stop`, `App::live`. `stop_flag`, `invocation_budget`, and `stream_live` are gone.
- `server::log::{Entry, SlotError}`, `server::live::{Limits, Frames}`, `Stop`, `CLIENT_JS`, `constant_time_eq`. `Authenticate::challenge`.
- The playground takes any credential header: `playground::page(endpoint)` and `playground::page_with_header`. `playground::mount` adds its routes. `playground_page_with_key`, `playground_client_js`, `request_from_json`, and `response_json` are gone; the client text is `CLIENT_JS`.
- `server::ExecCode` and `server::CallerIdentity` are gone. Use `ErrorCode` and `exec::Identity`.

Executing:

- A `selection::Checked` carries the schema it was checked against and the id of its request. `Engine::new(resolver, authorizer, idempotency, config)` takes no schema, and `Engine::execute(&checked, &identity, &budget)` takes no request.
- `Schema` is cheap to clone: clones share one schema.
- `Resolve::resolve_batch` has a default that loops. `exec::Registered` is the resolver for code-first APIs; `exec::dispatch` is gone.
- `FieldCall::record` and `FieldCall::decode`. The typed argument helpers on `FieldCall` are gone.
- `Caller::new("anonymous")` is an error. `Caller::is_anonymous`.
- `Field::owner` and `schema::Owner`, for authorizers.
- `Authorize` is implemented for `&T`.
- `selection::Checked::id`, `schema`, and `cost`. `selection::Refusal::code`. `wire::Error::message`, `Response::too_large`, `Response::http_status`, `schema::Location`.
- `Schema::registered(&limits)` and `Schema::registered_source()` replace `registered_schema` and `schema_source`. `Schema::document` is gone.
- `Response` and `ErrorBody` implement `Debug`, `Clone`, and `PartialEq`.
- `schema::Error` and `wire::Error` are `#[non_exhaustive]`.

Macros:

- Types map through traits (`SchemaType`, `Fill`, `ToWire`, `FromWire`, `FromOutput`), not by name. An unsupported type is a compile error at the field.
- `i8`, `i16`, `i32`, `i64`, `u16`, `u32`, `f32`, `f64`, `growler::Timestamp`, and `#[growl(scalar)]` newtypes.
- `&self` in an `#[object]` method is the record the parent resolver returned. `resolve(ctx, key..)` is an optional fallback and no longer required.
- `#[growl(wire)]` is now `#[growl(skip)]`. On a method it keeps a helper out of the API. On a field it keeps the field out of the API; the field needs `Default`.
- The derive no longer implements `Default` and no longer adds `GROWL_TYPE`, `resolve_entity`, or a `<Type>Field` enum to your module.
- `#[growl(bounded = n)]` on a list in an enum variant.
- Each place takes its own `#[growl(...)]` keys: a type `name`, `object`, `scalar`; a field `name`, `key`, `bounded`, `skip`; a variant `name`; a method `name`, `mutate`, `batch`, `bounded`, `field`, `skip`; an argument `name`, `default`. Any other key there is a compile error, and so are `field` with `mutate`, `object` with `scalar`, `skip` with another key, and a key given twice.
- Several `#[object]` blocks for one type.
- `#[resolve]` is gone.

### JavaScript client

- A write and everything derived from it share one idempotency key, and reads of one write in one turn are one POST. Another selection under the same key is refused with `conflict` before it is sent.
- Reads that shared a POST are sent again one by one when the POST fails as a whole with `bad_selection` or `too_large`.
- Reads share a request node only when they make the same call in the same form. Otherwise the later read gets an alias. Every read resolves with the selection it made, in a value of its own: `fetch` no longer returns what other reads selected.
- A write that is read whole and by field in one turn is refused with `bad_selection` before it is sent. Read it with one `fetch(select)`.
- A selection with `$on` next to plain keys is refused by the server as a whole. It shares a request node only with a read that is the same, so its error stays with the read that wrote it.
- `new Wire({ ints: "bigint" })`. The `signal` of the wire also ends live calls.
- A client timeout rejects with code `timeout`.
- `Wire.object`, `Wire.scalar`, `Wire.prepare`, and `ObjectCall` are gone.

### Upgrading from 0.1

1. Replace your `Execute` and `Resolve` glue with `Service::registered(&limits)?.with_data(..)`, and pass it to `App::new(service, authenticate, notifier)`.
2. Pass the address to `bind` and `serve`: `serve("127.0.0.1:7878".parse()?, app)`.
3. Delete the `resolve` functions that only rebuilt `Self` from an id. Remove `..Self::default()`; derive `Default` yourself where you still want it.
4. Give every list in a struct a `#[growl(bounded = n)]`. Rename `#[growl(wire)]` to `#[growl(skip)]`.
5. Replace `stop_flag` with `App::stop`, and `stream_live` with `App::live`.
6. In a hand-written `Execute`, add `schema()` and `config()`, drop the schema from `Engine::new`, and drop the request from `call` and `Engine::execute`.
7. Rename by the table under "Rust API". In a hand-written `Resolve`, write `key: Some(value)` or `key: None` where 0.1 had `id: value` or `id: Value::Null`, and match `ctx.window()` as an `Option`.
8. A custom idempotency store implements `claim`. Return `Claim::new(move |returns| ...)` capturing the store handle, key and generation. Check ownership, add the returns, and forget an empty key. Release the lock before returning the claim.
9. A client that treated an envelope `bad_selection`, `timeout`, or `too_large` as "the call hit a limit" should look at `partial` responses: for `timeout` and `too_large` slots, and for `too_large` at `data.$root`.
10. A client that wrote plain keys next to `$on` gets `bad_selection` for that node. Select by `$on` or by variant path, not both in one node.

## 0.1.0

First upload, 2026-12-09. Superseded by 0.2.0.
