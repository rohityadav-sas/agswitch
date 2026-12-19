# ag usage guide

`ag` switches accounts for the **Antigravity desktop app** and shows weekly and
5-hour quota headroom in a compact table.

## Everyday commands

```bash
ag                  # quota table (refreshes quotas older than 1 minute)
ag -r               # force refresh every quota now
ag work             # switch by email, local part, or unique prefix
ag 2                # switch by saved-list number
ag next             # switch to the next account in order
ag next -s gemini   # cycle accounts ordered by Gemini quota
```

`ag` accepts a list number, full e-mail, local part, or a prefix that matches
exactly one account. Ambiguous prefixes list the candidates instead of guessing.
Numbers stay tied to the saved account list, shown in the `#` column.

## Reading the table

```text
   #  ACCOUNT (gmail.com)       WEEKLY                      5H
  ──────────────────────────────────────────────────────────────
○  1  alice                     ▰▰▱▱▱▱▱▱▱▱  17% · 1d 7h     100%
○  2  work                      ▱▱▱▱▱▱▱▱▱▱   0% · 3d 18h
●  3  carol                     ▰▰▰▰▰▱▱▱▱▱  46% · 5d 11h    100%
○  4  sideproject               ▰▰▰▰▰▰▰▰▱▱  83% · 4d 2h     100%
○ 21  long.address.for.demos    ▰▱▱▱▱▱▱▱▱▱   9% · 16h 17m    100%
```

- `●` is the active account; `○` is saved but inactive. During a refresh a
  spinner replaces the marker for that row.
- With one visible quota group the table shows `WEEKLY` and `5H` columns. The
  10-cell bar and percentage are weekly headroom; `5H` is rolling five-hour
  headroom.
- Bars and percentages are green at 50% or more, yellow from 20–49%, and red
  below 20%. A reset countdown such as `· 1d 7h` appears when the window is not
  full and its reset time is known; an exhausted window shows its countdown in
  red.
- Rows without a five-hour bucket end after the weekly column, as `work` does
  above. `—` means an account has no quota data for a visible group.
- The most common email domain appears once in the header
  (`ACCOUNT (gmail.com)`) when at least two visible accounts share it. Those
  accounts show only their local part; accounts on other domains keep the full
  address.
- Quota groups that appear on fewer than half of accounts with quota data are
  hidden to keep the table compact. `ag --json` still includes every group.
- When the table is wider than the terminal, `ag` switches to compact rows
  automatically: a 6-cell bar and percentage, the group named once in the
  header, and short reset hints such as `0% 3d` for exhausted accounts.
- In the table, accounts with errors get a red `!` after the address. When
  quota is unavailable, the error replaces the quota cells; compact rows mark
  it with `✗`.

## Sorting and next

```bash
ag -s gemini        # highest Gemini remaining quota first
ag -s claude        # highest Claude/GPT remaining quota first
ag -s ready         # usable accounts first, exhausted last
ag -s email         # alphabetical by email
ag --desc           # reverse the default direction
ag next -s ready    # switch to the next account in ready order
```

| `--sort` value | Default order |
| --- | --- |
| `default` | Saved-account order |
| `gemini` | Gemini remaining quota, highest first |
| `claude` | Claude/GPT remaining quota, highest first |
| `ready` | Accounts with any quota left first, exhausted accounts next and dimmed, accounts without quota data last |
| `email` | Alphabetical by email |

`--asc` and `--desc` override the default direction; `-s` is short for
`--sort`. For `gemini` and `claude`, accounts without quota data always sort
last, regardless of direction. For `ready`, `--asc` reverses the grouping so
exhausted and unknown accounts come before usable ones.

`ag next` switches to the account after the active one in the selected order,
wrapping from the last account back to the first. It sorts the cached quota
table, so run `ag` or `ag -r` first if you want it ordered by fresh quota data.

## Refreshing quotas

`ag` shows cached rows immediately and refreshes any account whose quota is
older than one minute (`cache_ttl_secs` in the config, default `60`). In a
terminal the table redraws in place while accounts refresh. `ag -r` (or
`--refresh`) forces every account to refresh even when the cache is fresh.

When output is piped or `--json` is used, `ag` waits for the refresh to finish
and prints the final table or JSON once.

## Adding accounts

```bash
ag add              # sign in with Google in the browser
ag add --many       # add several accounts in a row (alias: -m)
ag add --via-cli    # capture the official agy CLI login instead
```

`ag add` opens Google's account chooser in your browser and saves the account
you sign in with. If the browser cannot open, the sign-in link is printed; it
is also shown if the browser has not returned after 45 seconds. Sign-in waits
up to five minutes.

Adding an account that is already saved refreshes its stored credentials and
keeps its name and position in the list. Use this to repair an expired or
invalid saved credential.

`ag add --many` prompts `↵ add another · q to finish` after each account. Press
Enter to add another, or `q` (or Ctrl-D) to finish.

`ag add --via-cli` temporarily signs out of the active account, runs
`agy login --no-browser`, captures the resulting credential, and restores the
previously active account. It looks for `agy` at `~/.gemini/bin/agy` and on
`PATH`.

## Removing accounts

```bash
ag remove 2            # alias: ag rm 2
ag remove work --yes   # skip the confirmation prompt
```

`ag remove` resolves the account the same way as switching and asks for
confirmation unless `-y`/`--yes` is passed. Non-interactive shells require
`-y`. The active account cannot be removed; switch to another account first.
Removing an account deletes its saved credential from the keyring and its entry
from the local account list.

## JSON

```bash
ag --json                 # quota list (same refresh and sort flags as the table)
ag -r --json              # force refresh, then JSON
ag -s ready --json        # sorted JSON
ag 2 --json               # switch result
ag next --json            # switch result
ag add --json             # {added, number, email}
ag remove 2 --yes --json  # {removed, email}
ag update --json          # {current, latest, update_available, updated}
```

The listing JSON has top-level `accounts`, `active`, `app_running`, and
`antigravity_version`. Each account includes `number`, `email`, `active`,
`tier`, `quota`, `fetched_at`, `fetched_at_iso`, `updated`, `error`,
`reauth_required`, `token_status`, and `token_level`. `number` is the
saved-list position used by `ag <number>`, and `quota` contains every quota
group and bucket, including groups hidden in the table. Sorting flags apply to
the JSON account list too.

Switch JSON includes `email`, `restarted`, `hot_swap`, `ui_reloaded`,
`app_was_running`, `already_active`, and `duration_ms`. If an error occurs with
`--json`, `ag` prints `{"error": "..."}` and exits with status 1.

## Switching behavior

The active Google credential lives in the keyring item
`service=gemini, username=antigravity`. Each saved account's credential lives
in its own keyring entry (`service=agswitch, username=account:<email>`).
Labels, order, and credential hashes live in
`~/.local/share/agswitch/accounts.json`, with a metadata backup in the keyring
(`service=agswitch, username=index`). The older single-vault entry is kept as a
migration backup.

When Antigravity is not running, `ag` updates the active credential and prints
`applies on next launch`. When it is running, a normal switch:

1. Refreshes or verifies the target account's access token.
2. Snapshots the active credential into its saved account entry.
3. Asks the language server to sign out.
4. Writes the target credential to the active keyring slot.
5. Polls `GetUserStatus` until Antigravity reports the target e-mail.
6. Reloads the window through its DevTools port when available.

If the in-place swap cannot be verified, `ag` falls back to restarting the
language server (or the app after repeated fallbacks) and verifies the active
account again. If verification still fails, it restores the previous credential
when possible.

A completed switch prints `✓ <email> · <seconds>` with a note such as
`window refreshed`, `switched in place`, `LS restarted`, or `keyring updated`.
Switching to the account that is already active prints `✓ <email> already
active` and does nothing.

Before reloading the window, `ag` marks the target account as having seen
Antigravity's post-onboarding terms modal in its `app_storage.json`. This is
equivalent to clicking Continue with both optional boxes unchecked and keeps
the modal from appearing on every switch. Write failures print a one-time
warning to stderr.

## Updating

```bash
ag update --check   # report current and latest versions
ag update           # download, verify, and replace the running binary
ag update --force   # reinstall the current release
```

`ag update` finds the latest GitHub release, downloads the single
`ag-linux-x86_64` asset, verifies it against `SHA256SUMS`, and replaces the
running executable. Accounts, config, and cached quota data are left alone. It
refuses corrupt downloads and fails cleanly when the install directory is not
writable. `--check` only reports whether an update is available; `--force`
reinstalls even when the current version is already latest (it never
downgrades).

## Global flags and subcommands

| Flag / command | Meaning |
| --- | --- |
| `-r`, `--refresh` | Force quota refresh instead of using cache up to 1 minute old |
| `-s`, `--sort <BY>` | `default`, `gemini`, `claude`, `ready`, or `email` |
| `--asc` / `--desc` | Override the default sort direction |
| `--json` | Machine-readable output |
| `--no-color` | Disable ANSI styling (`NO_COLOR` is also honored; color is off when stdout is not a terminal) |
| `next [-s BY] [--asc\|--desc]` | Switch to the next account in order |
| `add [-m] [--via-cli]` | Add one account, or several in a row |
| `remove <ACCOUNT> [-y]` | Remove a saved account (alias `rm`) |
| `update [-c] [-f]` | Check for or install the latest release |

## Troubleshooting

- **Saved account needs sign-in:** run `ag add` and choose the same Google
  account. It recognizes the existing account and refreshes its credentials in
  place. The table marks accounts with errors using `!`.
- **OAuth client not detected:** `ag` reads Antigravity's Google OAuth client
  from the installed language server binary. If detection fails, set
  `client_id` and `client_secret` in `~/.config/agswitch/config.json`, or set
  `AGSWITCH_CLIENT_ID` and `AGSWITCH_CLIENT_SECRET`. `AGSWITCH_LS_BINARY` can
  point at a different language server binary.
- **Google did not return a refresh token:** remove ag's access at
  `myaccount.google.com/permissions` and try `ag add` again, or use
  `ag add --via-cli`.
- **Window label is stale after switching:** launch Antigravity with
  `--remote-debugging-port=9333` (or set `AGSWITCH_CDP_PORT` to its DevTools
  port) so `ag` can reload the window after an in-place switch. Without it the
  switch still completes (`switched in place`).
- **`ag next` used old quota order:** it sorts from the cached table. Run `ag`
  or `ag -r` first to refresh.
- **`ag update` cannot write the binary:** reinstall with `install.sh` or run
  `ag update` with permission to write the install directory.
- **Antigravity not found:** `ag` looks at `/usr/bin/antigravity-app` and
  `/opt/antigravity-app/antigravity`; set `AGSWITCH_APP_BINARY` to override.

## Platform support

Linux x86_64 is the only officially supported release target. Official assets
do not include ARM64 or Windows builds; build from source if you need another
platform. Historical releases may still contain a Windows binary, but it is no
longer built, tested, or updated.

## Files

| Path | Purpose |
| --- | --- |
| `~/.config/agswitch/config.json` | Configuration (cache lifetime, optional OAuth overrides, and other settings) |
| `~/.cache/agswitch/state.json` | Cached quota/tier data and last-active metadata |
| `~/.cache/agswitch/restarts.json` | Recent fallback restart timestamps |
| `~/.local/share/agswitch/accounts.json` | Saved-account metadata and order; credentials stay in the system keyring |
