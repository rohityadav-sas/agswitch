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

**Windows (x86_64)**

Download `ag-windows-x86_64.exe` and `SHA256SUMS`. Compare the result of
`Get-FileHash .\ag-windows-x86_64.exe` with the Windows entry, then rename
the binary to `ag.exe` and put it on your user PATH.

You can also run `ag update` to replace an existing install in place.

### Changes
EOF

printf '%s\n' "$notes"

cat <<'EOF'

### Downloads

- `ag-linux-x86_64` - Linux x86_64 binary
- `ag-windows-x86_64.exe` - Windows x86_64 binary
- `SHA256SUMS` - SHA-256 checksums


EOF
