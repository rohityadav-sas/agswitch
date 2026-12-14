#!/bin/sh
# Render release notes from the current CHANGELOG.md section.
# Usage: scripts/release-notes.sh v1.1.0
set -eu

tag=${1:?usage: release-notes.sh <tag>}
version=${tag#v}
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

notes=$(awk -v ver="$version" '
    $0 ~ ("^## " ver "([ ]|$)") { inside = 1; next }
    inside && /^## / { exit }
    inside { print }
' "$root/CHANGELOG.md")

[ -n "$notes" ] || {
    echo "error: CHANGELOG.md has no section for $version" >&2
    exit 1
}

cat <<'EOF'
`ag` is a fast account switcher and live usage dashboard for the Google
Antigravity desktop app.

### Install

**Linux (x86_64)**
```sh
curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
```

**Windows (x64, experimental)**
```powershell
irm https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.ps1 | iex
```

You can also run `ag update` to replace an existing install in place.

### Changes
EOF

printf '%s\n' "$notes"

cat <<'EOF'

### Downloads

- `ag-linux-x86_64` - Linux x86_64 binary
- `ag-windows-x86_64.exe` - Windows x64 binary
- `SHA256SUMS` - SHA-256 checksums

Linux x86_64 is the fully tested platform. Windows support is experimental
and uses the native Antigravity install location.
EOF
