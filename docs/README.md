# Growler

Code-first nested RPC for Rust. A browser or Node client selects a tree of fields in one HTTP POST. The Rust server checks the selection, runs the selected resolvers and returns CBOR. Live calls stream snapshots on the same connection.

**[Quick start](guide.md)** · [Protocol](protocol.md) · [Rust API](https://docs.rs/growler) · [Security and reporting](SECURITY.md)

The 0.2.0 candidate targets a single process. Before deploying it, read the [architecture](architecture.md) and [threat model](THREAT_MODEL.md). Avoid 0.1.0. See the [upgrade notes](CHANGELOG.md) and [release status](verification.md).

From the checkout, run `cargo run -p growler-example` for the flight board at <http://127.0.0.1:7878>. Its pages expose the demo credential.

The book lives in `docs/`. Read `docs/SUMMARY.md` for the contents or run `mdbook serve docs --open` from the repository root. `mdbook build docs` writes `target/book/`.

[MIT](https://github.com/nullbadger/growler/blob/master/LICENSE)
