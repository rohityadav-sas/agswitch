#!/bin/bash
# End-to-end test on Fedora with oo7-daemon, dbus-run-session and secret-tool.
# The private bus, keyring, XDG paths and installation all live under mktemp.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --locked --release
root=$(mktemp -d)
trap 'rm -r -- "$root"' EXIT
mkdir "$root/tools" "$root/assets"
cp target/release/ag "$root/assets/ag-linux-x86_64"
(cd "$root/assets" && sha256sum ag-linux-x86_64 >SHA256SUMS)
# Exercise install.sh normally, substituting local files for GitHub downloads.
cat > "$root/tools/curl" <<'CURL'
#!/bin/sh
set -eu
while [ "$1" != "-o" ]; do url=$1; shift; done
cp "$HOME/assets/${url##*/}" "$2"
CURL
chmod +x "$root/tools/curl"

env -i HOME="$root" XDG_RUNTIME_DIR="$root" PATH="$root/tools:/usr/bin:/bin" \
    dbus-run-session -- bash -euo pipefail <<'TEST'
export AGSWITCH_INSTALL_DIR="$HOME/custom bin"
export XDG_CONFIG_HOME="$HOME/config" XDG_DATA_HOME="$HOME/data" XDG_CACHE_HOME="$HOME/cache"
export PATH="$AGSWITCH_INSTALL_DIR:$PATH"
printf test-password | /usr/libexec/oo7-daemon --login >"$HOME/daemon.log" 2>&1 &
daemon=$!
trap 'kill "$daemon" || true' EXIT
gdbus wait --session --timeout 10 org.freedesktop.secrets
kill -0 "$daemon"
for name in account:one account:orphan index vault; do
    printf fake | secret-tool store --label=test service agswitch username "$name"
done
printf session | secret-tool store --label=test service gemini username antigravity
printf other | secret-tool store --label=test service unrelated username index
mkdir -p "$HOME"/{config,cache,data}/agswitch
echo '{}' > "$HOME/config/agswitch/config.json"
echo '{"accounts":[{"email":"one@example.org","order":0}]}' > "$HOME/data/agswitch/accounts.json"
echo '{}' > "$HOME/cache/agswitch/state.json"
touch "$HOME/data/agswitch/history.db" "$HOME/cache/agswitch/async-switch.json"
ln -s "$HOME/assets" "$HOME/cache/agswitch/external"
sh install.sh
ag --cached --json | grep -q one@example.org
agswitch uninstall
test ! -e "$AGSWITCH_INSTALL_DIR/ag"
test ! -L "$AGSWITCH_INSTALL_DIR/agswitch"
test -f "$HOME/config/agswitch/config.json"
test -f "$HOME/cache/agswitch/state.json"
test "$(secret-tool lookup service agswitch username account:one)" = fake
sh install.sh
ag --cached --json | grep -q one@example.org
ag uninstall --purge
test ! -e "$AGSWITCH_INSTALL_DIR/ag"
test ! -L "$AGSWITCH_INSTALL_DIR/agswitch"
for dir in config data cache; do test ! -e "$HOME/$dir/agswitch"; done
test -f "$HOME/assets/ag-linux-x86_64"
test "$(gdbus call --session --dest org.freedesktop.secrets --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.SearchItems "{'service':'agswitch'}")" = '(@ao [], @ao [])'
test "$(secret-tool lookup service gemini username antigravity)" = session
test "$(secret-tool lookup service unrelated username index)" = other
sh install.sh
test "$(ag --cached --json)" = '[]'
ag uninstall --purge
echo "Linux uninstall and purge passed"
TEST
