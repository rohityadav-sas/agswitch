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
        die "this installer is for Linux x86_64 only."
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
    fetch_once() { wget -q --timeout=15 -O "$2" "$1" >/dev/null; }
else
    die "curl or wget is required"
fi

# Read headers from the same request as the binary, ignoring redirect sizes.
draw_progress() {
    bytes=$(stat -c %s "$TMP/$ASSET" 2>/dev/null || echo 0)
    now=$(date +%s%3N)
    if [ "$bytes" != "$previous" ]; then last=$now; previous=$bytes; fi
    LC_ALL=C awk -v n="$bytes" -v elapsed="$((now-start))" -v idle="$((now-last))" \
        -v done="$1" -v width="${COLUMNS:-80}" '
        function size(b) {
            if (b < 1000) return int(b) " B"
            if (b < 1000000) return int(b/1000) " KB"
            return sprintf("%.2f MB", b/1000000)
        }
        $1 ~ /^HTTP\// { ok=($2 == 200); total=0 }
        ok && tolower($1) == "content-length:" { total=$2+0 }
        END {
            printf "\r\033[K  "
            rate = idle >= 3000 && !done ? "waiting..." : size(n*1000/(elapsed>0 ? elapsed : 1)) "/s"
            if (done) total=n
            if (!done && (!total || n>total)) {
                printf "%s %s", substr("|/-\\", int(elapsed/150)%4+1, 1), n ? size(n) "   " rate : "Connecting..."
                exit
            }
            pct=done ? 100 : (n==total ? 99 : int(100*n/total))
            blocks=width<65 ? 10 : 20
            color=!length(ENVIRON["NO_COLOR"])
            if (color) printf "\033[32m"
            for (i=0; i<int(pct*blocks/100); i++) printf "▰"
            if (color) printf "\033[0;2m"
            for (; i<blocks; i++) printf "▱"
            if (color) printf "\033[0m"
            printf "  %3d%%", pct
            if (width>=51) printf "   %s / %s", size(n), size(total)
            printf "   %s", rate
        }' "$TMP/headers" >&2
}

fetch_attempt() {
    if [ "$2" != "$TMP/$ASSET" ] || [ ! -t 1 ] || [ ! -t 2 ] || [ "${TERM:-}" = dumb ]; then
        fetch_once "$1" "$2"
        return
    fi
    : > "$TMP/headers"
    : > "$2"
    start=$(date +%s%3N)
    last=$start
    previous=0
    (while :; do draw_progress 0; sleep 0.15; done) &
    ticker=$!
    status=0
    if command -v curl >/dev/null 2>&1; then
        curl -fsSLN --connect-timeout 15 -D "$TMP/headers" "$1" -o "$2" || status=$?
    else
        # Wget2 writes headers to stdout, classic wget to stderr. Flush both.
        set -- wget --server-response --timeout=15 -O "$2" "$1"
        if command -v stdbuf >/dev/null 2>&1; then set -- stdbuf -oL -eL "$@"; fi
        "$@" >"$TMP/headers" 2>&1 || status=$?
    fi
    kill "$ticker" 2>/dev/null || :
    wait "$ticker" 2>/dev/null || :
    ticker=''
    if [ "$status" -ne 0 ]; then
        printf '\r\033[K' >&2
        return 1
    fi
    draw_progress 1
    printf '\n' >&2
}

fetch() {
    attempt=0
    while [ "$attempt" -lt 3 ]; do
        fetch_attempt "$1" "$2" && return 0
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
ticker=''
trap 'if [ -n "$ticker" ]; then kill "$ticker" 2>/dev/null || :; fi; rm -rf "$TMP"' EXIT
trap 'exit 1' INT TERM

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
