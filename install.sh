#!/bin/sh
# Install the latest ag release on Linux x86_64.
#
#   curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
#   curl -fsSL ... | sh -s -- vX.Y.Z
#   AGSWITCH_INSTALL_DIR="$HOME/bin" ./install.sh
set -eu

REPO="rohityadav-sas/agswitch"
BIN_DIR="${AGSWITCH_INSTALL_DIR:-${AG_INSTALL_DIR:-$HOME/.local/bin}}"
VERSION="${1:-latest}"
ASSET="ag-linux-x86_64"

die() {
    echo "error: $*" >&2
    exit 1
}

case "$(uname -s)" in
    Linux) ;;
    *)
        die "this installer is for Linux. On Windows use install.ps1."
        ;;
esac

case "$(uname -m)" in
    x86_64 | amd64) ;;
    aarch64 | arm64)
        die "official releases are x86_64 only. Build from source for ARM64."
        ;;
    *)
        die "unsupported architecture: $(uname -m)"
        ;;
esac

if command -v curl >/dev/null 2>&1; then
    fetch_once() { curl -fsSL --connect-timeout 15 "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
    fetch_once() { wget -q --timeout=15 -O "$2" "$1"; }
else
    die "curl or wget is required"
fi

fetch() {
    attempt=0
    while [ "$attempt" -lt 3 ]; do
        fetch_once "$1" "$2" && return 0
        attempt=$((attempt + 1))
        [ "$attempt" -ge 3 ] || {
            echo "  download failed, retrying ($attempt/2)..." >&2
            sleep 2
        }
    done
    return 1
}

if command -v sha256sum >/dev/null 2>&1; then
    check() { sha256sum -c -; }
elif command -v shasum >/dev/null 2>&1; then
    check() { shasum -a 256 -c -; }
else
    die "sha256sum or shasum is required to verify the download"
fi

if [ "$VERSION" = "latest" ]; then
    BASE="https://github.com/$REPO/releases/latest/download"
    LABEL="latest"
else
    VERSION="${VERSION#v}"
    BASE="https://github.com/$REPO/releases/download/v$VERSION"
    LABEL="v$VERSION"
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT INT TERM

old_ver=""
if [ -x "$BIN_DIR/ag" ]; then
    old_ver=$("$BIN_DIR/ag" --version 2>/dev/null | awk '{print $2}' || true)
fi

echo "Downloading ag ($LABEL) for Linux x86_64..."
fetch "$BASE/$ASSET" "$TMP/$ASSET" || die "could not download $ASSET"
fetch "$BASE/SHA256SUMS" "$TMP/SHA256SUMS" || die "the release has no SHA256SUMS"

line=$(grep " $ASSET\$" "$TMP/SHA256SUMS" || true)
[ -n "$line" ] || die "SHA256SUMS has no entry for $ASSET"
(cd "$TMP" && printf '%s\n' "$line" | check) >/dev/null 2>&1 ||
    die "checksum mismatch, refusing to install a corrupted download"

mkdir -p "$BIN_DIR"
chmod 755 "$TMP/$ASSET"
mv -f "$TMP/$ASSET" "$BIN_DIR/ag"
ln -sf ag "$BIN_DIR/agswitch"

new_ver=$("$BIN_DIR/ag" --version 2>/dev/null | awk '{print $2}' || true)
note=""
if [ -n "$old_ver" ] && [ -n "$new_ver" ] && [ "$old_ver" != "$new_ver" ]; then
    note=" (updated from $old_ver)"
fi

echo "Installed ag ${new_ver:-$LABEL} to $BIN_DIR/ag$note"
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
        echo "Add $BIN_DIR to PATH, for example:"
        echo "  export PATH=\"$BIN_DIR:\$PATH\""
        ;;
esac
"$BIN_DIR/ag" --version
