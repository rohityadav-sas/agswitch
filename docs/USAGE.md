# ag usage guide

`ag` switches accounts for the **Antigravity desktop app** and shows quota
headroom without opening the app.

## Everyday commands

```bash
ag                  # cached usage table
ag list             # refresh quotas, then show the table
ag -w               # live table, refresh every 60 seconds
ag card             # detailed cards for every account
ag card 2           # detailed card for account 2
ag 2                # switch to account 2
ag alice            # switch by unique e-mail or name prefix
```

`ag` accepts a list number, saved name, full e-mail, or a prefix that matches
exactly one account. Ambiguous prefixes list the candidates instead of guessing.

## Adding and repairing accounts

```bash
ag add                        # browser OAuth, then save the new account
ag add --label work --use     # add and switch immediately
ag add --via-cli              # capture the official agy CLI login
ag login 2                    # sign in again for an expired account
ag login alice --via-cli      # same, using agy
ag adopt                      # save the account Antigravity already uses
ag rename 2 work              # set a friendly name
ag rm 2                       # remove a saved account (not the active one)
```

`ag login` keeps the existing name and position. If the account is active, the
fresh credential is applied to the running app and the window is refreshed.

## Reading the table

```text
   #  Account                 │ Gemini                      │ Claude/GPT
  ─────────────────────────────────────────────────────────────────────────
●  1  you@gmail.com           │ ★━━━━━━╸─  83%  5h 100%     │ ★━╸──────  19%  5h 100%
○  2  work@example.com        │  ╸───────   6%              │ —
```

- `●` is active, `○` is saved but inactive.
- `★` is the best remaining headroom in that provider group.
- The bar and percentage are weekly headroom.
- `5h 100%` is the rolling five-hour headroom.
- `wk ↻6d 1h` or `5h ↻47m` appears when a window is exhausted.
- `—` means no quota data for that group on that account.
- The footer shows app/language-server state and cache age.

The table uses the cache so it is instant. Run `ag list` to refresh it, or
`ag -w` for a live view.

## Live mode

`ag -w` redraws in place. The footer counts down to the next refresh:

```text
  app up · LS 2.39.0 :35747 · updated 15:42 · next refresh in 42s · Ctrl+C to stop
```

It records quota samples in the local history database and sends a desktop
notification when a bucket crosses the configured low threshold.

## JSON

```bash
ag --json              # cached accounts, quota, token, and app state
ag list --json         # refresh first, then JSON
ag status --json       # active account + language server details
```

## Updating

```bash
ag update --check   # report current and latest versions
ag update           # download, verify, and replace the running binary
ag update --force   # reinstall the current release
```

`ag update` downloads the single `ag-linux-x86_64` or
`ag-windows-x86_64.exe` asset, verifies it against `SHA256SUMS`, and atomically
replaces the executable. Accounts, config, and quota history are left alone. It
refuses corrupt downloads and fails cleanly when the install directory is not
writable.

## Global flags

| Flag | Meaning |
| --- | --- |
| `--json` | Machine-readable output |
| `--no-color` | Disable ANSI styling |
| `--compact` | Force compact rows |
| `--cards` | Show cards instead of the table |
| `-w`, `--watch` | Live table |
| `--force` | Switch even if the account is already active |
| `--restart` | Restart the language server instead of hot-swapping |
| `--no-ui-reload` | Do not reload Antigravity's window after a switch |
| `--skip-onboarding` | Pre-mark the target account as having seen the terms modal |

`NO_COLOR` is honored, and colors are suppressed automatically when stdout is
not a terminal.

## Switching behavior

The active Google credential lives in the keyring item
`service=gemini, username=antigravity`. Saved accounts live in one encrypted
vault under `service=agswitch, username=vault`.

A switch performs:

1. Refresh or verify the target access token.
2. Snapshot the current credential into the vault.
3. Ask the language server to sign out.
4. Write the target credential to the active keyring slot.
5. Poll `GetUserStatus` until Antigravity reports the target e-mail.
6. Reload the window through the DevTools port when available.

The Google re-authentication usually takes 2-4 seconds. `ag` waits up to 6
seconds before falling back to a language-server restart, which adds several
seconds. A normal hot swap should finish in roughly 3-4 seconds.

## Troubleshooting

```bash
ag doctor          # keyring, token, OAuth client, language server, APIs
ag status          # active account and app/LS state
ag reload          # refresh the app window without switching
```

- **Window label is stale:** enable `--remote-debugging-port=9333` in
  `~/.config/antigravity-app-flags.conf`, or run `ag reload`.
- **Switches always restart:** check `fast_switch` in the config and run
  `ag doctor`.
- **Terms modal appears after switching:** pass `--skip-onboarding`.
- **Token expired:** run `ag login <account>`. Auto-refresh only works while the
  saved refresh token is valid.
- **OAuth client not detected:** `ag` reads the consumer OAuth client from the
  Antigravity language server binary. If that fails, set `client_id` and
  `client_secret` in the config, or set `AGSWITCH_CLIENT_ID` and
  `AGSWITCH_CLIENT_SECRET`. `AGSWITCH_LS_BINARY` can point at a custom
  language-server path.

## Windows

Windows x64 has an experimental build and installer. The same commands work,
but process discovery and the Antigravity install path are less battle-tested
than on Linux. If `ag` cannot find the app, set `AGSWITCH_APP_BINARY` to the full
path of `Antigravity.exe`.

Linux x86_64 is the fully tested platform. Official Linux releases do not
include an ARM64 build; build from source if you need one.

## Files

| Path | Purpose |
| --- | --- |
| `~/.config/agswitch/config.json` | Configuration |
| `~/.cache/agswitch/state.json` | Quota/account metadata cache |
| `~/.local/share/agswitch/history.db` | Quota samples and switch events |

On Windows these live under `%APPDATA%\agswitch` and `%LOCALAPPDATA%\agswitch`.
