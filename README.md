# ag

[![CI](https://github.com/rohityadav-sas/agswitch/actions/workflows/ci.yml/badge.svg)](https://github.com/rohityadav-sas/agswitch/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/rohityadav-sas/agswitch)](https://github.com/rohityadav-sas/agswitch/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A fast account switcher and usage dashboard for the **Antigravity desktop app**.

```text
   #  Account                 │ Gemini                      │ Claude/GPT
  ─────────────────────────────────────────────────────────────────────────
●  1  you@gmail.com           │ ★━━━━━━╸─  83%  5h 100%     │ ★━╸──────  19%  5h 100%
○  2  work@example.com        │  ╸───────   6%              │ —

  app up · LS 2.39.0 :35747 · updated 42s ago
```

- One command switches the account Antigravity is using: `ag <name|email|number>`
- Dense usage table with weekly and five-hour headroom for every provider group
- Detailed cards with plan, token expiry, credits, and exact reset times
- Live table (`ag -w`) refreshed in place every minute with a countdown
- Credentials live in the GNOME keyring or Windows Credential Manager — no plaintext token files
- Quota history and low-quota notifications (`ag monitor`)

## Install

**Linux (x86_64)**

```sh
curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
```

**Windows (x64, experimental)**

```powershell
irm https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.ps1 | iex
```

The Linux installer puts `ag` in `~/.local/bin` and keeps `agswitch` as an alias.
Set `AGSWITCH_INSTALL_DIR` to use a different directory.

Release assets are single binaries: `ag-linux-x86_64`,
`ag-windows-x86_64.exe`, and `SHA256SUMS`. Official Linux builds are x86_64
only; build from source for ARM64.

Update an existing install in place:

```sh
ag update          # download, verify, and replace the running binary
ag update --check  # only report whether a newer release exists
```

### Build from source

```bash
cargo install --path .
# or
cargo build --release
install -Dm755 target/release/ag ~/.local/bin/ag
ln -sf ag ~/.local/bin/agswitch
```

`~/.local/bin` is normally on `PATH` on modern distributions. The `agswitch`
name keeps working; `ag` is the short command used by the examples below.

## Requirements

- Linux x86_64 with a running Secret Service provider (GNOME Keyring), or Windows 10/11 x64
- The Antigravity desktop app (the Hub app, not the IDE)
- Rust 1.88+ to build (edition 2024)

Linux x86_64 is the fully tested platform. Windows x64 builds and basic
commands are tested in CI, but process discovery and switching are experimental.
See [docs/USAGE.md](docs/USAGE.md) for details and troubleshooting.

## Quick start

```bash
# If you are already signed in through Antigravity, save that account:
ag adopt

# Add another Google account (opens your browser):
ag add

# Usage table from the cache:
ag

# Refresh every account and quota:
ag list

# Switch:
ag work            # custom name
ag you@gmail.com   # email
ag 2               # list number

# Refresh an expired saved session:
ag login 2

# Remove a saved account:
ag rm 2

# Live table, refreshed every minute:
ag -w

# Update ag itself:
ag update --check

# Refresh the app window without switching (if the label looks stale):
ag reload
```

When a switch succeeds while Antigravity is running, the app picks up the new
account without a full restart. If the in-place swap is not available (for
example, the language server is wedged), `ag` automatically falls back to
restarting only the language server, and finally the whole app.

## Commands

| Command | Description |
| --- | --- |
| `ag` | Cached usage table |
| `ag table` | Cached usage table |
| `ag list [--refresh] [--models]` | Refresh and show usage |
| `ag card [account]` | Detailed card(s); no account shows all |
| `ag -w` | Live table, refresh every 60 seconds |
| `ag <account>` | Switch |
| `ag add [--label NAME] [--use]` | Add a Google account |
| `ag login <account>` | Sign in again to refresh a saved session |
| `ag rm <account>` | Remove a saved account |
| `ag status` | Active account, exact token expiry, app state |
| `ag reload` | Refresh Antigravity's window without switching |
| `ag usage [account] [--all] [--models]` | Quota-only rows |
| `ag adopt [--label NAME]` | Save the account Antigravity is using |
| `ag rename <account> <name>` | Set a custom name |
| `ag monitor [--interval 5m] [--once]` | Poll quotas, record history, notify |
| `ag log [--account X] [--since 7d]` | Quota history |
| `ag update [--check] [--force]` | Update ag in place from GitHub Releases |
| `ag doctor` | Diagnose keyring, tokens, OAuth, LS, and APIs |
| `ag logout` | Sign out of the active keyring slot |
| `ag help` | Full command list |

### Reading the table

`●` marks the active account and `○` marks the others. Each provider column is
one quota group (`Gemini`, `Claude/GPT`). The bar and percentage are the weekly
headroom; the text on the right is the five-hour headroom. `★` marks the account
with the most headroom in that group. A dash (`—`) means the account has no data
for that group.

When a limit hits zero, the tail switches to a reset timer such as
`wk ↻6d 1h` or `5h ↻47m`. The footer shows app/language-server state and how old
the cached quota is.

`ag card` shows the full picture for one or all accounts: plan, weekly and 5h
bars, exact reset times, credits, token expiry, and cache age. The table uses the
cache so it is instant; `ag list` refreshes it, and `ag -w` keeps it live with a
`next refresh in Ns` countdown.

Global flags: `-w/--watch`, `--cards`, `--compact`, `--json`, `--no-color`,
`--force` (switch even if already active), `--restart` (with a switch, skip the
in-place swap and restart the language server), `--no-ui-reload` (with a switch,
leave Antigravity's window untouched afterwards), and `--skip-onboarding`
(pre-mark the target account as having seen Antigravity's onboarding terms).

## How switching works

Antigravity keeps the active Google credential in the keyring item
`service=gemini, username=antigravity`. Saved accounts are stored as one JSON
vault in `service=agswitch, username=vault`.

For a fast switch, `ag` asks the running language server to sign out,
writes the target credential to the active keyring slot, then nudges the server
to load it (`HasAuthToken`). The language server and every request it serves use
the new account immediately; the Google re-authentication usually takes two to
four seconds.

OAuth client credentials are read from the installed Antigravity language
server instead of being committed to this repository. Override them with
`client_id`/`client_secret` in the config or with `AGSWITCH_CLIENT_ID` and
`AGSWITCH_CLIENT_SECRET` if auto-detection fails.

Antigravity's window keeps its account label until the window reloads or its
ten-minute poll runs. When the app was started with a DevTools port
(`--remote-debugging-port=9333`), `ag` reloads the window automatically,
so the label updates right away. Without a DevTools port, the label updates on
the next window reload; run `ag reload` to refresh it now. That command
uses the DevTools port when available and otherwise restarts the language
server so Antigravity reloads its windows.

The reload can make Antigravity show its “One last thing before getting
started…” terms modal. The app compares the current account with
`agy.onboarding.lastLoginUsername` in
`~/.config/Antigravity/app_storage.json`; a different account is treated as an
account change. Pass `--skip-onboarding` (or set `"skip_onboarding": true`) to
write the target email there before reloading, equivalent to clicking Continue
with both optional boxes unchecked. It does not change telemetry or newsletter
settings.

If a fast switch cannot be verified, `ag` falls back to a language-server
restart (about 3–5 seconds), and then to a full app restart if the language
server will not come back. Every switch saves the previous credential in the
encrypted vault first; a failed verification restores it from there.

## Releasing

`Cargo.toml` is the single source of truth for the version. To publish a release:

1. Bump `version` in `Cargo.toml`.
2. Add a matching section at the top of `CHANGELOG.md`.
3. Run `cargo check` so `Cargo.lock` picks up the new version.
4. Push to `main`.

CI verifies that `Cargo.toml`, `Cargo.lock`, and `CHANGELOG.md` agree, runs the
tests, builds the single binaries, and creates `v<version>` with release notes
taken from the changelog. Pushing a `v*` tag directly does the same.

## Documentation

- [Usage guide](docs/USAGE.md)
- [Changelog](CHANGELOG.md)

## Files

| Path | Purpose |
| --- | --- |
| `~/.config/agswitch/config.json` | Configuration |
| `~/.cache/agswitch/state.json` | Quota/account metadata cache |
| `~/.local/share/agswitch/history.db` | Quota samples and switch events |

On Windows these live under `%APPDATA%\agswitch` and `%LOCALAPPDATA%\agswitch`;
Antigravity's onboarding storage is `%APPDATA%\Antigravity\app_storage.json`.

The config is created with defaults on first run:

```json
{
  "poll_interval_secs": 300,
  "cache_ttl_secs": 60,
  "low_quota_threshold": 0.2,
  "notify": true,
  "fast_switch": true,
  "ui_reload": true,
  "skip_onboarding": false,
  "app_binary": null,
  "ua_version_override": null,
  "client_id": null,
  "client_secret": null
}
```

Set `fast_switch` to `false` (or pass `--restart`) if you ever need every switch
to restart the language server. Set `ui_reload` to `false` if you never want
`ag` to reload Antigravity's window. Set `skip_onboarding` to `true` (or
pass `--skip-onboarding`) to suppress the post-onboarding terms modal after a
switch.

To enable automatic window refresh after fast switches, add
`--remote-debugging-port=9333` to `~/.config/antigravity-app-flags.conf` and
restart the app. That opens a localhost-only DevTools port; omit it if you do
not want that control surface. Without it, use `ag reload` when you need
the window label updated immediately.

## Notes and caveats

- `ag` writes only to your own keyring and uses the consumer OAuth client
  that ships with the Antigravity app. It does not modify the app bundle.
- The in-place switch relies on the language server re-reading the keyring after
  `HasAuthToken`. If a future app version changes that behavior, `ag`
  automatically falls back to the restart path.
- Rapidly cycling accounts can exhaust Electron's crash-restart budget. When
  `ag` sees two recent language-server kills, it uses a full app restart
  instead.
- **Terms of service:** switching between multiple Google accounts to work
  around per-account quota limits may violate Google's terms. Use this only with
  accounts you own and in ways you are allowed to.
- Quota reset times from the API are UTC; the CLI displays them in local time.
