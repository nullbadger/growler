# Releasing

For maintainers. A release is two packages from one commit: `growler-macros`, then `growler`, with the same version, and a tag `release/v<version>` on that commit.

Check the [release gates](verification.md#release-gates) first. The pipeline is `neomake.conf`. It needs `neomake`, the pinned Rust toolchain, Node 20, mdBook 0.5, `curl`, `tar`, and, for a real release, `cargo login` and `gh auth login`.

Release from macOS or Linux with real symlinks. The crate READMEs point to `docs/guide.md` and `docs/macros.md`. `crates/growler/docs` points to the book sources. Both published crates link to the root license. Inspect the package contents before upload.

## Maintaining the book

The book configuration is `docs/book.toml`. Edit the Markdown under `docs/` and register every chapter in `docs/SUMMARY.md`. Run `mdbook serve docs --open` from the repository root for a preview, or `mdbook build docs` to generate `target/book/`. Keep Rust examples in the guide covered by `cargo test -p growler --doc --all-features --locked`. Update the [protocol](protocol.md), [decision records](architecture.md#decision-records), [threat model](THREAT_MODEL.md) and [verification register](verification.md) when an observable behavior, assumption or trust boundary changes.

## 1. Commit the version

The version is in the repository. The pipeline publishes what is committed and rewrites nothing.

1. In `Cargo.toml`, set `version` under `[workspace.package]`, and the same number in the `growler` and `growler-macros` entries under `[workspace.dependencies]`. `growler-macros` is pinned with `=`: the code it generates calls into growler's macro support module, so the two only work as a pair.
2. Set `version` in `js/package.json`.
3. Add a `## <version>` section to [docs/CHANGELOG.md](CHANGELOG.md). It becomes the text of the GitHub release.
4. Run `cargo check` so `Cargo.lock` follows, and commit.

## 2. Dry run

```sh
neomake plan -r '^release:' -aversion=0.2.0 -adry=true | neomake x
```

This builds, runs every test, and then packages both crates and builds them the way crates.io would. `growler` depends on a `growler-macros` that is not on the index yet, so its check runs with a patch that points at the sibling crate. Nothing is uploaded and nothing is tagged.

`version` must be the committed version. It is a confirmation, not a setting.

## 3. Release

```sh
neomake plan -r '^release:' -aversion=0.2.0 -adry=false | neomake x
```

In order:

1. The same checks as the dry run. Both packages are built before either is uploaded.
2. `growler-macros` is uploaded, then `growler`. The second upload is retried while the index catches up.
3. The pipeline downloads both packages from crates.io and reads the commit Cargo recorded in them. Only if that is `HEAD` does it create the tag and the GitHub release.

## When it stops halfway

An upload cannot be replaced or undone. If `growler-macros` went up and `growler` did not, fix the cause and run the same command again. The pipeline asks crates.io what is there:

- A version that is already uploaded from this commit is skipped.
- A version that is already uploaded from another commit stops the release. Commit a new version.

It never matches on Cargo's error messages, and it never tags a commit that crates.io does not have.

## After a release that fixes a security problem

Yanking keeps new projects from selecting a version and does not break existing lockfiles:

```sh
cargo yank --version 0.1.0 growler
cargo yank --version 0.1.0 growler-macros
```

Update the [security policy](SECURITY.md) and verify that its private reporting instructions work.

## Not part of this pipeline

The JavaScript client is not published to npm. It ships inside the `growler` package and is read from there.
