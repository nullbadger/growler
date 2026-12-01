#!/bin/sh
# Publish the one crates.io package, growler. Called by neomake release:cratesio.
# Usage: release-crates.sh <version> <true|false>
set -eu

version="${1:?version}"
dry="${2:?dry}"

if ! printf '%s' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
  echo "argument version must be semver, for example 0.1.0" >&2
  exit 1
fi
if [ "$dry" != "true" ] && [ "$dry" != "false" ]; then
  echo "argument dry must be \"true\" or \"false\"" >&2
  exit 1
fi
if [ "$dry" = "false" ]; then
  if [ -z "${CARGO_REGISTRY_TOKEN:-}" ] && [ ! -f "$HOME/.cargo/credentials.toml" ] && [ ! -f "$HOME/.cargo/credentials" ]; then
    echo "crates.io token missing. Run cargo login, or set CARGO_REGISTRY_TOKEN." >&2
    exit 1
  fi
fi

tmpdir=$(mktemp -d)
cleanup() { rm -rf "$tmpdir"; }
trap cleanup EXIT
git archive --format=tar HEAD | tar -x -C "$tmpdir"

for crate in growler growler-macros; do
  perl -i -pe 'if (!$done && /^version = "/) { s/^version = "[^"]+"/version = "'"$version"'"/; $done = 1 }' \
    "$tmpdir/crates/$crate/Cargo.toml"
done
perl -i -pe 's/^(growler-macros = \{ version = ")[^"]+"/${1}'"$version"'"/' \
  "$tmpdir/Cargo.toml"
perl -i -pe 's/^(growler-macros = \{ path = "[^"]+", version = ")[^"]+"/${1}'"$version"'"/' \
  "$tmpdir/crates/growler/Cargo.toml"

# Procedural macros cannot live in the library crate. The macros feature
# depends on growler-macros. That crate is not a package users add. Cargo
# still has to find it on the index, so it is uploaded first and not advertised.
perl -i -pe 's/^publish = false$/publish = true/' "$tmpdir/crates/growler-macros/Cargo.toml"

publish_one() {
  crate="$1"
  echo "=== ${crate} ${version} ==="
  set +e
  if [ "$dry" = "true" ]; then
    log=$(cargo publish -p "$crate" --manifest-path "$tmpdir/Cargo.toml" --allow-dirty --dry-run 2>&1)
  else
    log=$(cargo publish -p "$crate" --manifest-path "$tmpdir/Cargo.toml" --allow-dirty 2>&1)
  fi
  status=$?
  set -e
  printf '%s\n' "$log"
  if [ "$status" -eq 0 ]; then
    return 0
  fi
  if printf '%s\n' "$log" | grep -q "already uploaded"; then
    echo "already on crates.io, continuing"
    return 0
  fi
  if [ "$dry" = "true" ] && printf '%s\n' "$log" | grep -q "no matching package named"; then
    echo "dry-run: ${crate} depends on a sibling version that is not on crates.io yet"
    return 0
  fi
  exit "$status"
}

publish_one growler-macros
publish_one growler

if [ "$dry" = "true" ]; then
  echo "Dry run: skipped crates.io publish of ${version}"
fi
