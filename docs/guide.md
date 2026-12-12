# Growler: quick start

Code-first nested RPC for Rust. Rust types and `#[object]` impls are the API.

A client selects fields of that graph in one HTTP POST and gets back exactly the tree it asked for. Values are JSON-shaped and travel as CBOR. A selection is data, not a query language. Fields have names, not numbers. There is one URL.

This guide targets the 0.2.0 candidate. The [book](https://github.com/nullbadger/growler/blob/master/docs/SUMMARY.md) covers the protocol, architecture, decision records, security and releases. Avoid 0.1.0.

## Serve an API

For a checkout before publication, replace the first command with `cargo add growler --path /path/to/growler/crates/growler`. For a published 0.2 release:

```sh
cargo add growler@0.2
cargo add tokio --features macros,rt-multi-thread
```

```rust,no_run
use std::sync::Arc;

use growler::exec::{self, live};
use growler::server::{serve, App, Bearer, Service};
use growler::{object, Ctx, GrowlType, Limits};

/// Request data. A resolver reaches it with `ctx.data::<Greetings>()`.
struct Greetings {
    prefix: String,
}

/// A value. Clients may select it whole or by field.
#[derive(GrowlType)]
struct Greeting {
    message: String,
}

#[derive(GrowlType)]
#[growl(object)]
struct Root;

/// The entry point. Each `async fn` is a function of `$root`.
#[object(root)]
impl Root {
    async fn hello(
        &self,
        ctx: &Ctx<'_>,
        #[growl(default = "world")] name: String,
    ) -> Result<Greeting, exec::Error> {
        let greetings = ctx.data::<Greetings>()?;
        Ok(Greeting {
            message: format!("{}, {name}!", greetings.prefix),
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The schema is built from what this binary registered, and checked.
    let service = Service::registered(&Limits::new())?.with_data(Arc::new(Greetings {
        prefix: "Hello".into(),
    }));
    // Who is calling is decided from the request headers. Here: a token table.
    let authenticate = Bearer::new([("secret-token", "ada")]);
    let app = App::new(service, authenticate, live::Memory::new());
    serve("127.0.0.1:7878".parse()?, app).await?;
    Ok(())
}
```

The request is a CBOR map. As JSON:

```json
{ "v": 1, "id": "req-1", "$root": { "hello": { "$args": { "name": "Grace" }, "message": true } } }
```

The response is `{ "v": 1, "id": "req-1", "status": "ok", "data": { "$root": { "hello": { "message": "Hello, Grace!" } } } }`.

`App` takes three things: what runs a call, who is calling, and what wakes live calls. `Service` runs the registered `#[object]` impls. `Bearer` is a token table for tests and small tools; an authenticator is any `Fn(&HeaderMap) -> Result<Identity, exec::Error>`. `serve` listens on a loopback address and refuses any other.

## What it holds to

- A selection is checked and priced before any resolver runs. The executor runs the checker's plan and nothing else, and the price is an upper bound on resolver calls.
- Every list is bounded: by `@bounded` in the schema, or by the window the client sends.
- A failing field is an error in its slot. Its siblings still answer.
- What a resolver returns is held to its schema type before it is sent. A value of another type is an error in its slot, not a surprise for the client.
- The authorizer is asked before a resolver runs and before any value a parent already holds is rendered.
- A unary call stopped by an execution budget can still return partial data. A transport failure or `5xx` can leave a write's outcome unknown.
- Marked client writes carry idempotency keys. While the record survives, retries replay completed writes and report interrupted writes as `conflict`.
- A live call is the same POST kept open. It sends full snapshots.

## Who this release is for

0.x is for a Rust service on one host with its own browser or Node client: an internal tool, a dashboard, a prototype of a product API.

It runs in one process. The default idempotency store and notifier are in memory, the JavaScript client is untyped, and resolvers of one call run one after another. `Service::with_store` accepts a custom `exec::idempotency::Store`. Claim, settlement and `exec::live::Notify` subscription setup are synchronous: network I/O there blocks a runtime thread. Multi-process coordination is outside the supported scope. [Status](#status) lists what is missing.

## Rust types

| Rust | Schema |
|---|---|
| `bool` | `bool` |
| `i8`, `i16`, `i32`, `i64`, `u16`, `u32` | `int` |
| `f32`, `f64` | `float` |
| `String` | `string` |
| `Vec<u8>` | `bytes` |
| `growler::Timestamp` | `timestamp` |
| `Option<T>` | `T?` |
| `Vec<T>` | `list<T>` |
| `#[derive(GrowlType)] struct` | `struct`, or `object` with `#[growl(object)]` |
| `#[derive(GrowlType)] enum` | `enum` |
| `#[derive(GrowlType)] #[growl(scalar)] struct Id(String);` | `scalar Id = string` |

Unsupported leaf types fail to compile. `u8`, `u64`, `usize` and `isize` are refused on purpose: an `int` is an i64. Some unsupported combinations such as nested lists fail during schema registration.

A field resolver gets the record its parent returned as `&self`:

```rust
use growler::{exec, object, GrowlType};

#[derive(GrowlType)]
#[growl(object)]
struct Flight {
    #[growl(key)]
    id: i64,
    ident: String,
}

#[object]
impl Flight {
    #[growl(field)]
    async fn label(&self) -> String {
        format!("{} (#{})", self.ident, self.id)
    }
}

let flight = Flight { id: 1, ident: "UA100".into() };
assert_eq!(exec::drive(flight.label()), "UA100 (#1)");
```

`#[growl(...)]` keys are checked by place: `mutate` on a field, or `key` on a method, is a compile error and not a key that is ignored.

Types and resolver impls register themselves. Registration is per binary, and one binary has one schema. It fails at startup when two types claim one name or an object has resolvers that could never run. A dependency that derives `GrowlType` joins the schema only if the binary links that crate: write `use that_crate as _;` once, or its types are absent without an error.

`Schema::print()` is the schema as text. A `POST /growler` whose `$root` selection is exactly `__schema: true` returns that text. It is not a second source: the Rust types are the schema.

## Features

| Feature | Provides |
|---|---|
| `server` (default) | HTTP transport, `growler::server`; enables `exec` |
| `macros` (default) | `GrowlType` and `object`; enables `exec` |
| `playground` | Schema explorer page; enables `server` |
| `exec` | Selection executor and resolver support, `growler::exec` |
| `full` | All of the above |

`growler::schema` and `growler::wire` are always available. Without the HTTP transport:

```toml
growler = { version = "0.2", default-features = false, features = ["macros"] }
```

`growler` is the only package to add. `growler-macros` is its implementation detail.

## Browser and Node client

The client is one ES module with no dependencies. It ships inside the Rust package: `growler::server::CLIENT_JS` is its text, for a server to serve next to the API. It is not on npm and it has no generated types.

```js
import { Wire } from "./client.js"

const wire = new Wire({ url: "/growler", headers: { authorization: "Bearer secret-token" } })
const flight = wire.openCall(["flights", "get"], { id: 1 })
await flight.field("ident").value()
await flight.field("origin").field("city").value()
```

A field read is a call. Reads started in the same turn share one POST, and each gets its own projection. `value()` rejects for `$error` and currently for null, including a null leaf. Use `fetch(select)` for optional values and partial trees. `at(index)` and `slice(start, end)` select list windows. `variant(name)` steps into a data enum. `read((row) => { row.ident })` is `fetch` with the selection written as property reads. `live(select)` keeps a selection open; closing it unsubscribes.

Mark a write with `openCall(path, args, { mutate: true })`. The write is sent once, with one idempotency key, however many of its fields you read in that turn:

```js
const add = wire.openCall(["pets", "add"], { name: "rex" }, { mutate: true })
const [id, name] = await Promise.all([add.field("id").value(), add.field("name").value()])
```

Reading the same fields again is a retry with the same key. A new `openCall` is a new submission. While the store retains an interrupted attempt, a retry reports `conflict` instead of repeating the write. Check the business outcome before resubmitting.

An integer arrives as a `number` up to `2^53-1` and as a `bigint` above it. `new Wire({ ints: "bigint" })` makes every integer a `bigint`.

The server has no CORS layer. A page on another origin cannot call it until you wrap the router in one.

## In the repository

`crates/growler-example` is a worked API, a flight board with a browser page and the playground:

```sh
cargo run -p growler-example
```

Open http://127.0.0.1:7878 for the board and http://127.0.0.1:7878/playground for the explorer. `GROWLER_BIND` and `GROWLER_API_KEY` override the defaults `127.0.0.1:7878` and `example`. The example is a demo. Its pages hand the API key to anyone who can load them, so that they work without a login. Do not copy that part.

```sh
cargo test --workspace --all-features --locked
node js/call.test.mjs
```

The `growler` package includes the book under `docs/`, starting with `SUMMARY.md`. The [Rust API reference](https://docs.rs/growler) is generated from the code.

## Status

Alpha. One process. The wire envelope is `v: 1`. The Rust and JavaScript APIs are `0.x`, and 0.2 breaks 0.1.

- The JavaScript client is untyped. There is no generated client and no client cache.
- Idempotency is in memory: in-flight is `conflict`, a write that was cut off stays `conflict`, a full store forgets its oldest keys, and a crash can double-apply.
- `bind` and `serve` listen on loopback only. `router` gives you the routes for a listener of your own.
- Live is snapshots, cost cap 8, no resume. A proxy that buffers POST responses will not deliver them.
- Waves are serial. `@batch` groups calls; it runs one query only if the embedder writes `resolve_batch`.
- `authenticate` and `allow` are synchronous.
- No CORS layer, no Next.js binding.

MIT.
