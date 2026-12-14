#!/bin/sh
# Keep Cargo.toml, Cargo.lock, CHANGELOG.md, and an optional release tag in sync.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
version=$("$root/scripts/version.sh")

printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$' || {
    echo "error: version '$version' in Cargo.toml is not semver" >&2
    exit 1
}

lock=$(sed -n '/^name = "agswitch"$/{n;s/^version = "\([^"]*\)"$/\1/p;}' "$root/Cargo.lock" | head -n1)
[ -n "$lock" ] || {
    echo "error: could not find the agswitch package in Cargo.lock" >&2
    exit 1
}
[ "$lock" = "$version" ] || {
    echo "error: Cargo.toml has $version but Cargo.lock has $lock; run cargo check" >&2
    exit 1
}

changelog=$(sed -n 's/^## \([0-9][^ ]*\) .*/\1/p' "$root/CHANGELOG.md" | head -n1)
[ -n "$changelog" ] || {
    echo "error: CHANGELOG.md has no version headings" >&2
    exit 1
}
[ "$changelog" = "$version" ] || {
    echo "error: Cargo.toml has $version but the newest CHANGELOG entry is $changelog" >&2
    exit 1
}

if [ "$#" -ge 1 ]; then
    tag_version=${1#v}
    [ "$tag_version" = "$version" ] || {
        echo "error: tag $1 does not match Cargo.toml version $version" >&2
        exit 1
    }
fi

echo "version $version is consistent"
