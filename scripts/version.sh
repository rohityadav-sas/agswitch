#!/bin/sh
# Print the package version from Cargo.toml. This file is the single source of
# truth for the release version; CI creates v<version> from it.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$root/Cargo.toml" | head -n1)
[ -n "$version" ] || {
    echo "error: could not read the package version from Cargo.toml" >&2
    exit 1
}
printf '%s\n' "$version"
