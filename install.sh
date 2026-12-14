#!/bin/sh
# Install the latest ag release on Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
#   curl -fsSL ... | sh -s -- v1.0.0
#   AGSWITCH_INSTALL_DIR="$HOME/bin" ./install.sh
set -eu

REPO="rohityadav-sas/agswitch"
BIN_DIR="${AGSWITCH_INSTALL_DIR:-${AG_INSTALL_DIR:-$HOME/.local/bin}}"
VERSION="${1:-latest}"

case "$(uname -s)" in
    Linux) ;;
    *)
        echo "error: this installer is for Linux. On Windows use install.ps1." >&2
        exit 1
        ;;
esac

case "$(uname -m)" in
    x86_64 | amd64) TARGET="x86_64-unknown-linux-gnu" ;;
    aarch64 | arm64) TARGET="aarch64-unknown-linux-gnu" ;;
    *)
        echo "error: unsupported architecture: $(uname -m)" >&2
        exit 1
        ;;
esac

if command -v curl >/dev/null 2>&1; then
    fetch() { curl -fsSL "$1"; }
    download() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
    fetch() { wget -qO- "$1"; }
    download() { wget -qO "$2" "$1"; }
else
    echo "error: curl or wget is required" >&2
    exit 1
fi

if [ "$VERSION" = "latest" ]; then
    RELEASE_JSON=$(fetch "https://api.github.com/repos/$REPO/releases/latest")
    VERSION=$(printf '%s\n' "$RELEASE_JSON" |
        grep -m1 '"tag_name"' |
        sed -E 's/.*"v?([^"]+)".*/\1/')
fi
VERSION="${VERSION#v}"
[ -n "$VERSION" ] || {
    echo "error: could not determine the latest version" >&2
    exit 1
}

ASSET="ag-v${VERSION}-${TARGET}.tar.gz"
BASE="https://github.com/$REPO/releases/download/v${VERSION}"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT INT TERM

echo "Downloading ag v${VERSION} for ${TARGET}..."
download "$BASE/$ASSET" "$TMP/$ASSET"
if download "$BASE/checksums.txt" "$TMP/checksums.txt" 2>/dev/null; then
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$TMP" && grep "  $ASSET\$" checksums.txt | sha256sum -c -) || {
            echo "error: checksum verification failed" >&2
            exit 1
        }
    fi
fi

tar -xzf "$TMP/$ASSET" -C "$TMP"
[ -f "$TMP/ag" ] || {
    echo "error: release archive did not contain ag" >&2
    exit 1
}

mkdir -p "$BIN_DIR"
install -m 755 "$TMP/ag" "$BIN_DIR/ag"
ln -sf ag "$BIN_DIR/agswitch"

echo "Installed ag to $BIN_DIR/ag"
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) echo "Add $BIN_DIR to PATH to run ag from anywhere." ;;
esac
"$BIN_DIR/ag" --version
