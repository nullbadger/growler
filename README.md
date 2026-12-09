# Growler

Code-first nested RPC. Rust types and object impls define the API.

JSON-shaped values. CBOR on the wire. Names, not field numbers. HTTP POST, one URL.

Rust server. Runtime JavaScript client for the browser and Node. The client names fields with strings. It does not typecheck against the schema.

```js
import { Wire } from "./js/client.js"

const wire = new Wire({ url: "http://127.0.0.1:7878/growler", headers: { "x-api-key": "example" } })
const flight = wire.openCall(["flights", "get"], { id: 1 })
await flight.field("ident").value()
await flight.field("origin").field("city").value()
```

A field read is a call. Reads started in the same turn share one POST. Two calls to the same method become aliases. `fetch` returns a partial tree. A leaf rejects if that slot is `$error`. Unselected fields are not sent.

## Read

- [CONCEPT.md](./CONCEPT.md) — v1 protocol
- [WHY.md](./WHY.md) — against GraphQL, gRPC, and Cap'n Proto
- [SECURITY.md](./SECURITY.md) — what the library enforces, and what the embedder owns
- [tower.rs](./crates/growler-example/src/tower.rs) — a worked API
- [examples/requests/tower/](./examples/requests/tower/) — selections

`Schema::print()` is the introspection text for a process. An authenticated `POST /growler` whose `$root` selection is exactly `__schema: true` returns that string. It is not a second source. The Rust types are the schema.

## Rust

The package is not published yet. In this checkout:

```toml
growler = { path = "path/to/growler/crates/growler" }
```

One dependency covers the code-first API and HTTP transport:

```rust
use growler::{object, registered_schema, Ctx, ExecError, GrowlType, Limits};

#[derive(GrowlType)]
struct Greeting {
    message: String,
}

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn hello(&self, _ctx: &Ctx<'_>) -> Result<Greeting, ExecError> {
        Ok(Greeting { message: "Hello!".into() })
    }
}

let schema = registered_schema(&Limits::new())?;
```

`growler` is the only package. Schema, wire, execution, and the HTTP server are modules: `growler::schema`, `growler::wire`, `growler::exec`, and `growler::server`. Macros and `registered_schema` are re-exported at the crate root. Types and resolver impls register themselves. `registered_schema` validates that metadata. The HTTP server uses the checked schema for selection validation and playground introspection.

| Feature | Provides |
|---|---|
| `server` (default) | HTTP transport; enables `exec` |
| `playground` | Schema explorer; enables `server` |
| `macros` (default) | `GrowlType`, `object`, `resolve`; enables `exec` |
| `exec` | Selection executor and resolver support |
| `full` | All features |

Runtime schema types and wire support are always available. Without the HTTP transport:

```toml
growler = { path = "path/to/growler/crates/growler", default-features = false, features = ["macros"] }
```

Registration is process-global. One binary has one schema.

## Browser / Node client

The package is private. It is not published, and it has no generated types.

```js
import { Wire } from "./js/client.js"

const wire = new Wire({ url: "/growler", headers: { "x-api-key": "example" } })
const flight = await wire.openCall(["flights", "get"], { id: 1 }).fetch({
  ident: true,
  origin: { code: true, city: true },
})
```

`fetch` returns a partial tree. `field(...).value()` rejects on a slot error. `at(index)` and `slice(start, end)` select list windows. Mark writes with `openCall(path, args, { mutate: true })`. The key belongs to that call object. A second `fetch` on the same call reuses it. A new `openCall` is a new submission. `live(select)` keeps a selection open. Closing it unsubscribes.

## Example

```sh
cargo run -p growler-example
```

Open http://127.0.0.1:7878 for the flight board. The playground is http://127.0.0.1:7878/playground. Both use `POST /growler` on the same process. The key is `example`.

`GROWLER_BIND` and `GROWLER_API_KEY` override the defaults `127.0.0.1:7878` and `example`. The bind must be loopback.

## Check

```sh
cargo test --workspace --all-features
node js/call.test.mjs
```

## Release

Maintainer pipeline. Not a user install. `neomake.conf` publishes the package, then tags `release/v<version>`.

```sh
neomake plan -r '^release:' -aversion=0.1.0 -adry=true | neomake x
```

`dry=false` uploads `growler` to crates.io and creates the GitHub release. The version argument is what gets published. It is applied in a temporary archive, not committed. Features select the server, the executor, and the macros. Rust cannot put those macros in the library crate, so the release uploads `growler-macros` first, then `growler`. Do not add `growler-macros`. It must not depend on `growler`, or the upload cannot start. A retry skips a version already uploaded. The JavaScript package is not part of this pipeline.

After that release, `cargo add growler` is the dependency. Until then, use the path dependency above.

## Status

Alpha. One process. Loopback only. The wire envelope is `v: 1`. The Rust and JavaScript APIs are `0.x`.

The JavaScript client is untyped. There is no generated client and no client cache. Idempotency is in-memory: in-flight is `conflict`, and a crash can double-apply. Live is snapshots, cost cap 8, no resume. A proxy that buffers POST responses will not deliver them. Waves are serial. `@batch` batches only if the embedder's `resolve_batch` does. No Next.js binding.
