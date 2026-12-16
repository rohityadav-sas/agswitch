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
ag --filter work    # show only matching accounts
```

`ag` accepts a list number, saved name, full e-mail, or a prefix that matches
exactly one account. Ambiguous prefixes list the candidates instead of guessing.

`--filter` (or `-f`) matches email, saved name, and label, case-insensitively.
It applies to the table, cards, `ag list`, `ag usage --all`, and live mode:

```bash
ag --filter work
ag list --filter gmail
ag --cards --filter alice
ag -w --filter work
```

The `#` column keeps the original saved-account number, so `ag 17` still
switches to account 17 even when the table is filtered. The footer reports the
match count, for example `showing 3 of 30 · filter "work"`.

The `★` marker is always computed from the complete account list, not just the
filtered rows. If the overall best account for a group is hidden, no star is
shown rather than starring a weaker match. `ag monitor -f work` limits both its
printed updates and its low-quota or sign-in alerts to matching accounts.

## Adding and repairing accounts

```bash
ag add                        # browser OAuth, then save the new account
ag add --many                 # add several accounts in a row (q to finish)
ag add --label work --use     # add and switch immediately
ag add --via-cli              # capture the official agy CLI login
ag login 2                    # sign in again for an expired account
ag login alice --via-cli      # same, using agy
ag adopt                      # save the account Antigravity already uses
ag rename 2 work              # set a friendly name
ag rm 2                       # remove a saved account (not the active one)
ag rm 2 --yes                 # skip the confirmation (scripts)
```

New accounts use a suggested name; pass `--label` or run `ag rename <n> <name>`
to change it. The browser always shows the account chooser, and the sign-in
link is only printed if the browser cannot open it or has not returned after
45 seconds. `ag add` clearly distinguishes a new account from one that was
already saved.

`ag add --many` cannot be combined with `--label`, `--email`, or `--use`,
because those options would apply to every account in the session. Press Enter
after each account to add another, or `q` (or Ctrl-D) to finish.

`ag login` keeps the existing name and position. If the account is active, the
fresh credential is applied to the running app and the window is refreshed.

## Reading the table

```text
   #  Account (gmail.com)     │ Gemini
  ─────────────────────────────────────────
●  1  you                    │ ★━━━━━━╸─  83%  5h 100%
○  2  work@example.com       │  ╸───────   6%
```

- `●` is active, `○` is saved but inactive.
- `★` is the best remaining headroom in that provider group, computed from the
  full saved list even when a filter is active.
- The bar and percentage are weekly headroom.
- `5h 100%` is the rolling five-hour headroom.
- `wk in 6d 1h` or `5h in 47m` appears when a window is exhausted.
- `—` means no quota data for that group on that account.
- The most common email domain is shown once in the header. Accounts on other
  domains keep their full address.
- A provider group that appears on fewer than half of the visible accounts is
  hidden to save width and summarised in the footer, for example
  `Claude/GPT: 1 of 28`. Use `ag card <number>` to see that group's detail.
- The footer shows app/language-server state, cache age, filter counts, and
  hidden groups.

Run `ag --sort ready` to put accounts with remaining quota first. Exhausted
accounts are dimmed, and the footer summarises them:

```text
  11 ready · 17 limited · next reset 3d 11h
```

Compact rows (`--compact`, or a narrow terminal) name a single provider group
once in the header and show a short reset such as `0% 4d` for exhausted rows.

The table uses the cache so it is instant. Run `ag list` to refresh it, or
`ag -w` for a live view.

## Live mode

`ag -w` redraws in place. The footer counts down to the next refresh:

```text
  app up · LS 2.39.0 :35747 · updated 15:42 · next refresh in 42s · Ctrl+C to stop
```

It records quota samples in the local history database. For low-quota desktop
notifications, use `ag monitor` (optionally with `--interval 5m` or `--once`).

## JSON

```bash
ag --json              # cached accounts, quota, token, and app state
ag list --json         # refresh first, then JSON
ag status --json       # active account + language server details
ag --json -f work      # only matching accounts, with their numbers
```

Each account in `--json` output includes its saved-list `number`, so scripts
can use the same identifier as `ag <number>`.

## Updating

```bash
ag update --check   # report current and latest versions
ag update           # download, verify, and replace the running binary
ag update --force   # reinstall the current release
```

`ag update` downloads the single `ag-linux-x86_64` asset, verifies it against
`SHA256SUMS`, and atomically replaces the executable. Accounts, config, and
quota history are left alone. It refuses corrupt downloads and fails cleanly
when the install directory is not writable.

## Uninstalling

```bash
ag uninstall              # confirm, then remove the CLI and its saved data
ag uninstall --yes        # skip the confirmation prompt
ag uninstall --keep-data  # remove the CLI but keep accounts and history
```

`ag uninstall` removes the running executable and the `agswitch` alias, saved
account credentials from the system keyring, and the `agswitch` config, cache,
and data directories. It leaves Antigravity's active credential in the keyring
untouched, so the desktop app stays signed in. Stop any running `ag monitor` or
`ag -w` session before uninstalling.

## Global flags

| Flag | Meaning |
| --- | --- |
| `--json` | Machine-readable output |
| `--no-color` | Disable ANSI styling |
| `--compact` | Force compact rows |
| `--cards` | Show cards instead of the table |
| `-f`, `--filter <QUERY>` | Show only accounts matching email, name, or label |
| `--sort <ORDER>` | `default` saved order, or `ready` to put usable accounts first |
| `-w`, `--watch` | Live table |
| `--force` | Switch even if the account is already active |
| `--restart` | Restart the language server instead of hot-swapping |
| `--no-ui-reload` | Do not reload Antigravity's window after a switch |

`NO_COLOR` is honored, and colors are suppressed automatically when stdout is
not a terminal.

## Switching behavior

The active Google credential lives in the keyring item
`service=gemini, username=antigravity`. Each saved account's credential lives
in its own keyring entry (`service=agswitch, username=account:<email>`); labels
and ordering live in `~/.local/share/agswitch/accounts.json`. The 1.1.x
single-vault entry is migrated automatically and kept as a recovery backup.

A switch performs:

1. Refresh or verify the target access token.
2. Snapshot the current credential into the account store.
3. Ask the language server to sign out.
4. Write the target credential to the active keyring slot.
5. Poll `GetUserStatus` until Antigravity reports the target e-mail.
6. Reload the window through the DevTools port when available.

The Google re-authentication usually takes 2-4 seconds. `ag` waits up to 6
seconds before falling back to a language-server restart, which adds several
seconds. A normal hot swap should finish in roughly 3-4 seconds.

Before reloading the window, `ag` marks the target account as having seen
Antigravity's post-onboarding terms modal, so it does not appear on every
switch. This is equivalent to clicking Continue with both optional boxes
unchecked. The first time a marker is written, the switch output includes a
one-line notice; it is not repeated. `ag reload` never changes this state.

The setting defaults to on. To change it:

```bash
ag onboarding       # show the current setting
ag onboarding off   # leave the terms modal alone
ag onboarding on    # mark it as seen on switches (default)
```

These commands update `skip_onboarding` and the config schema version in
`~/.config/agswitch/config.json`. Prefer them over editing the file by hand:
a config without a schema version is treated as legacy and migrated to the new
default. This behaviour is unrelated to the telemetry and newsletter
checkboxes, which are left unchecked.

## Troubleshooting

```bash
ag doctor          # keyring, token, OAuth client, language server, APIs
ag status          # active account and app/LS state
ag reload          # refresh the app window without switching
ag logout --yes    # sign out without the interactive confirmation
```

- **Window label is stale:** enable `--remote-debugging-port=9333` in
  `~/.config/antigravity-app-flags.conf`, or run `ag reload`.
- **Switches always restart:** check `fast_switch` in the config and run
  `ag doctor`.
- **Want the terms modal left alone:** run `ag onboarding off`; `ag onboarding
  on` restores the default.
- **Token expired:** run `ag login <account>`. Auto-refresh only works while the
  saved refresh token is valid.
- **OAuth client not detected:** `ag` reads the consumer OAuth client from the
  Antigravity language server binary. If that fails, set `client_id` and
  `client_secret` in the config, or set `AGSWITCH_CLIENT_ID` and
  `AGSWITCH_CLIENT_SECRET`. `AGSWITCH_LS_BINARY` can point at a custom
  language-server path.

## Platform support

Linux x86_64 is the only officially supported release target. Official assets
do not include ARM64 or Windows builds; build from source if you need another
platform. Historical releases may still contain a Windows binary, but it is no
longer built, tested, or updated.

## Files

| Path | Purpose |
| --- | --- |
| `~/.config/agswitch/config.json` | Configuration |
| `~/.cache/agswitch/state.json` | Quota/account metadata cache |
| `~/.local/share/agswitch/accounts.json` | Saved account labels, order, and credential hashes |
| `~/.local/share/agswitch/history.db` | Quota samples and switch events |
