# ag usage guide

`ag` switches accounts for the **Antigravity desktop app** and shows weekly and
5-hour quota headroom in a compact table.

## Everyday commands

```bash
ag                  # quota table (refreshes quotas older than 1 minute)
ag -r               # force refresh every quota now
ag -r 1,4,7         # refresh only these accounts
ag best             # switch to the account with the most usable quota
ag repair           # repair broken sign-ins one at a time
ag --cached         # read the last local snapshot offline
ag --json -s        # print a quota-sorted JSON array
ag next --ready     # switch to another account with usable cached quota
ag work             # switch by email, local part, or unique prefix
ag 2                # switch by saved-list number
ag next             # switch to the next account in order
ag next -s quota    # cycle accounts ordered by highest available quota
```

`ag` accepts a list number, full e-mail, local part, a prefix, or a
substring/fuzzy match (e.g. `ag spam` or `ag rohityadavspam`). Matching runs
in tiers — exact address, exact local part, prefix, substring (including
display name), then subsequence — and the best tier wins. If several
accounts match at the best tier, `ag` lists them and asks which to switch
to (enter a list number or `q`; in non-interactive shells it errors with
the candidates instead). Numbers stay tied to the saved account list, shown
in the `#` column, and are never reinterpreted as text matches.

## Reading the table

```text
   #  ACCOUNT (gmail.com)       WEEKLY                      5H
  ──────────────────────────────────────────────────────────────
○  1  alice                     ▰▰▱▱▱▱▱▱▱▱  17% · 1d 7h     100%
○  2  work                      ▱▱▱▱▱▱▱▱▱▱   0% · 3d 18h    —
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
- `—` marks a missing window or group. A five-hour value always stays
  in its own column. Compact rows label the windows `wk` and `5h`.
- If Google returns only individual model limits, `ag` asks Google's other
  Cloud Code endpoint for the same project's usage. If neither reports
  windows, `MODEL MIN` shows the lowest reported model percentage. This
  refresh runs in memory without switching accounts or creating token files.
- The most common email domain appears once in the header
  (`ACCOUNT (gmail.com)`) when at least two visible accounts share it. Those
  accounts show only their local part; accounts on other domains keep the full
  address.
- Quota groups that appear on fewer than half of accounts with quota data are
  hidden to keep the table compact. If that would leave a row empty, its
  groups stay visible.
- When the table is wider than the terminal, `ag` switches to compact rows
  automatically: a 6-cell bar and percentage, the group named once in the
  header, and short reset hints such as `0% wk 3d` for exhausted accounts.
- In the table, accounts with errors get a red `!` after the address. When
  quota is unavailable, the error replaces the quota cells; compact rows mark
  it with `✗`. When a refresh fails and cached quota is available, the row
  shows its age, such as `(cached 5m ago)`. Reset times under a minute use seconds.

## Sorting and next

```bash
ag -s               # highest available quota first (default)
ag -s --asc         # lowest available quota first
ag -s --desc        # highest available quota first
ag --desc           # reverse saved-account order
ag next -s quota    # switch to the next account in quota order
```

`-s` / `--sort` defaults to `quota` (highest available quota first). Sorting uses the best visible group for each account, limited by its lowest remaining window. Accounts without visible quota data always sort last, regardless of direction.
`--asc` and `--desc` override the sort direction.

`ag next` switches to the account after the active one in the selected order,
wrapping from the last account back to the first. It sorts the cached quota
table, so run `ag` or `ag -r` first if you want it ordered by fresh quota data.

`ag next --ready` skips the active account, accounts with refresh or sign-in errors, and
accounts without a visible quota group showing positive headroom in every
window. It follows the same order and wraps around. If no other account
qualifies, it exits with an error and leaves the active account unchanged.

### Choosing the best account

`ag best` refreshes stale quotas and switches to the account with the most
usable quota. Use `ag best -r` to check all accounts first, even those with
recent data. It compares the lower of the weekly and five-hour percentages
in the first quota group. If only one window is present, that window counts.
It uses the full values before rounding and ignores additional groups.

Accounts with errors, missing or stale limits, exhausted windows or a
sign-in requirement are skipped. A tie favors the active account, then
saved order. If no account qualifies, the command leaves the session alone
and exits with an error.

## Offline and JSON output

`ag --cached` reads only the local account index and quota cache. It skips
the keyring, language server and network. The active marker and sign-in
status reflect the last saved snapshot. An absent index produces an empty
list. This option conflicts with `--refresh`.

`ag --json` prints one JSON array after refresh, without a spinner or styling.
Each row includes its saved `number`, `email`, `active`, `quota`, `fetched_at`
(Unix seconds or null), `error` and `reauth_required`. Rows include all quota
groups, even those hidden in the table. Sorting preserves saved numbers.
Use `ag --cached --json` for offline scripts or `ag -r --json` to force a refresh.

## Refreshing quotas

In a terminal, `ag` displays the last saved quota snapshot before opening
the keyring. The active marker can change once the current account is known.
Rows normally refresh after one minute (`cache_ttl_secs` in the config,
default `60`). When Antigravity IDE reports the same signed-in account,
`ag` checks its View Usage backend for that account even inside this minute.
Use `ag --cached` to skip live checks.

For the active account, `ag` prefers a matching IDE backend and otherwise
looks for the desktop language server. A normal request can reuse the server’s cache. If the server is
unavailable, reports a different account, or returns no usable quota, `ag`
queries the cloud directly. Other accounts refresh through the cloud in
parallel. Automatic refreshes use up to eight workers. `ag -r` (or
`--refresh`) uses up to 32 workers, bypasses the CLI quota cache and asks
the language server to force a fresh quota lookup.

Run `AGSWITCH_TIMING=1 ag -r` to see the worker count, how long the last
account waited to start, and the time spent refreshing and saving. The
refresh time includes the wait. Diagnostics go to standard error, so they
also work with `--json`.

When output is piped, `ag` waits for the refresh to finish and prints the final
table once without ANSI styling (`NO_COLOR` is also honored).

### Refreshing selected accounts

`ag -r 2` refreshes account 2 without switching. Use a comma-separated list
such as `ag -r 2,5,work` to mix saved numbers, email addresses and unique
prefixes. The command checks the entire list before refreshing and ignores
duplicates. Only selected rows appear, with their original account numbers.
Sorting and JSON output work as usual, for example `ag -r 2,5 -s --json`.

### Repairing saved sign-ins

`ag repair` refreshes all accounts first. It opens Google sign-in only for
accounts with missing credentials, missing refresh tokens or a required
sign-in. Sign in as the displayed email. Each successful repair is saved
in place before the next tab opens. No Enter key is needed.

Ctrl+C, a failed sign-in or a different email stops the sequence. Completed
repairs are kept. If Google requests additional verification, follow the
browser and Antigravity prompts. Temporary quota errors are reported and
skipped. Run `ag repair` again to resume.

## Adding accounts

```bash
ag add              # sign in with Google in the browser
ag add -m           # add several accounts in a row (alias: --many)
```

`ag add` opens Google's account chooser in your browser and saves the account
you sign in with. If the browser cannot open, the sign-in link is printed; it
is also shown if the browser has not returned after 45 seconds. Sign-in waits
up to five minutes.

Adding an account that is already saved refreshes its stored credentials and
keeps its position in the list. Use this to repair an expired or invalid saved
credential.

Some Google accounts are flagged by the quota API as `VALIDATION_REQUIRED`
("Verify your account to continue") and will not work until re-verified.
`ag add` detects this after saving and completes it in one go: it drives
Antigravity to its sign-in screen, opens Google's verification page in your
browser, then waits (up to 5 minutes) for verification to finish before
reporting success. Complete both the browser verification and any in-app
sign-in prompt. If the wait times out, finish verification in the browser
and run `ag add` again.

`ag add --many` opens the next sign-in tab automatically after each account
is saved and verified. Press Ctrl+C to stop. The loop also stops if sign-in,
saving or verification fails.

## Removing accounts

```bash
ag remove 2            # alias: ag rm 2
ag remove work --yes   # skip the confirmation prompt
```

`ag remove` resolves the account the same way as switching and asks for
confirmation unless `-y`/`--yes` is passed. Non-interactive shells require
`-y`. Switch away from the active account before removing it. Removal clears the account’s cached data.
Removing an account deletes its saved credential from the vault and its entry
from the local account list.

## Moving saved accounts to another PC

Install a version of `ag` that supports account transfer on both PCs.
On the source PC, open a terminal in a private folder and run

```sh
ag export
```

Enter a strong, unique passphrase of at least 12 characters twice. The
prompt hides your input. Keep the passphrase in a password manager.
There is no recovery option if you lose it. The command creates
`ag-accounts.agx` in the current folder and refuses to overwrite a file.
You can also specify a path, for example `ag export "my accounts.agx"`.

Move the encrypted file to the destination PC. Keep the passphrase separate.
From the folder containing the file, run

```sh
ag import
ag --cached
```

Use `ag import "my accounts.agx"` for a custom filename. Only import a
backup you trust. The file contains reusable sign-in credentials. Anyone
with both the file and the passphrase may be able to use the accounts.
Delete extra copies once you have verified the transfer.

- The archive includes saved account identities, ordering and credentials.
  It excludes configuration, OAuth client overrides and quota cache.
  Export stops if a saved account lacks a usable refresh credential.
- Import appends accounts in backup order and skips emails already saved
  on the destination. It leaves the current Antigravity login unchanged.
  Run `ag -r` to refresh quotas, then switch as usual.
- For built-in consumer sign-ins, `ag` uses the original sign-in format to
  select the OAuth client, even after moving between Linux and Windows.
  If an earlier import reported `unauthorized_client`, try `ag -r` again
  with the updated CLI. You can keep the existing import.
- A quota of 100% describes usage only. An access token can still return quota
  after its renewal fails. Check any refresh warning beside the percentage
  before switching. A revoked sign-in requires `ag add`.
- The destination uses its own system credential store. If you configured
  a custom OAuth client, configure the same client there. Google can
  expire or revoke access. Use `ag add` to sign in again when needed.
- The version 1 format uses Argon2id with a random salt and
  XChaCha20-Poly1305 authenticated encryption. Backups are limited to 16 MiB.

## Switching behavior

On Windows, the active credential is the generic Credential Manager item `gemini:antigravity-unified`. Saved accounts use Windows DPAPI as described below.

On Linux, the active Google credential lives in the keyring item
`service=gemini, username=antigravity`. Each saved account's credential lives
in its own keyring entry (`service=agswitch, username=account:<email>`).
Order and credential hashes live in `~/.local/share/agswitch/accounts.json`,
with a metadata backup in the keyring (`service=agswitch, username=index`). The
older single-vault entry is kept as a migration backup.

When Antigravity is not running, `ag` updates the active credential and prints
`applies on next launch`. When it is running, a normal switch:

1. Refreshes or verifies the target account's access token.
2. Snapshots the active credential into its saved account entry.
3. Asks the language server to sign out.
4. Writes the target credential to the active keyring slot.
5. Polls `GetUserStatus` until Antigravity reports the target e-mail.
6. Reloads the window through its DevTools port when available.

A direct switch normally reads only the outgoing and target saved credentials.
`ag next` can choose from the saved index and cached quota when the active
email is known. `ag next --ready` also checks saved credentials before choosing.

Use `AGSWITCH_TIMING=1 ag 2` to time a real switch to account 2. The
`[timing]` lines show elapsed time from switch preparation, and `[fast]`
lines measure the in-place switch, including the wait for the language
server to confirm the target email.

If the in-place swap cannot be verified, `ag` falls back to restarting the
language server (or the app after repeated fallbacks) and verifies the active
account again. If startup, verification or saving fails after the keyring changes,
`ag` attempts to restore the previous keyring state and reports any rollback failure.

A completed switch prints `✓ <email> · <seconds>` with a note such as
`window refreshed`, `switched in place`, `LS restarted`, or `keyring updated`.
Selecting the active account updates its saved credential and usage metadata
without restarting the application.

Before reloading the window, `ag` marks the target account as having seen
Antigravity's post-onboarding terms modal in its `app_storage.json`. This is
equivalent to clicking Continue with both optional boxes unchecked and keeps
the modal from appearing on every switch. Write failures print a one-time
warning to stderr. Set `"skip_onboarding": false` in the configuration to
let the desktop handle the modal itself.

## Updating

```bash
ag update           # download, verify, and install the latest release
```

`ag update` finds the latest GitHub release, downloads the matching
`ag-linux-x86_64` or `ag-windows-x86_64.exe` asset, verifies it against `SHA256SUMS`, and replaces the
running executable. Accounts, config, and cached quota data are left alone. It
refuses corrupt downloads and fails cleanly when the install directory is not
writable. Note the checksum file is unsigned and served from the same
release: it guarantees integrity against corruption/mixed transfers, while
authenticity rests on the TLS connection to GitHub and control of the
release itself.

## Uninstalling on Linux

Run `ag uninstall` to remove the executable you invoked and its matching
`agswitch` link. Saved accounts, configuration and cached quotas stay
available for a later installation. Other copies on your PATH are left alone.

Use `ag uninstall --purge` **instead** to permanently remove all agswitch
keyring entries and the entire `agswitch` directories under the Linux
configuration, data and cache roots. This includes settings shared by other
copies of `ag`. The [Linux files](#linux-files) table shows the defaults.
The command respects `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_CACHE_HOME`.

Run it as the account that installed `ag`, with your desktop keyring
unlocked. If keyring cleanup fails, the executable stays available for
a retry. Neither command removes Antigravity, signs you out of it, or
revokes your Google account permissions.

## Uninstalling on Windows

Run `ag uninstall` to remove the copy you invoked. Reinstalling restores
access to the saved accounts, settings and cached quotas for that Windows
user. The command also handles the old `agswitch.exe` alias and update
backups in the same folder. Open a new terminal to pick up user PATH changes.
Shared directories and unrelated files stay in place.

To permanently delete agswitch data for this Windows user, run
`ag uninstall --purge` and confirm. This deletes the encrypted vault,
saved account index, config, cache and legacy agswitch credentials.
Other agswitch installations for the same user share this data.
For unattended removal, use `ag uninstall --purge --yes`.
Neither command removes Antigravity, signs it out or revokes Google access.

## Flags and subcommands

| Flag / command | Meaning |
| --- | --- |
| `--cached` | Read local account metadata and quota cache offline |
| `--json` | Print the account list as a JSON array |
| `-r`, `--refresh` | Force refresh for all accounts or a comma-separated selection |
| `best [-r]` | Choose the account with the most usable quota |
| `repair` | Check saved accounts and repair broken sign-ins |
| `-s`, `--sort [quota]` | Sort by remaining quota (highest first by default) |
| `--asc` / `--desc` | Override the default sort direction |
| `next [--ready] [-s [quota]] [--asc\|--desc]` | Switch to the next account in order |
| `add [-m]` | Add one account, or several in a row |
| `remove <ACCOUNT> [-y]` | Remove a saved account (alias `rm`) |
| `update` | Install the latest release |
| `export [FILE]` | Create an encrypted backup of saved accounts |
| `import [FILE]` | Merge saved accounts from an encrypted backup |
| `uninstall [--purge]` | Remove this installation. Windows also accepts `-y` or `--yes` to skip purge confirmation. |

## Troubleshooting

- **Saved account needs sign-in:** run `ag add` and choose the same Google
  account. It recognizes the existing account and refreshes its credentials in
  place. The table marks accounts with errors using `!`.
- **OAuth client not detected**. On Windows, open the IDE and allow the backend
  installation to finish. Since v3.5.1, `ag` checks an explicit
  `AGSWITCH_LS_BINARY` path first, then Desktop's `language_server.exe`, then
  `%USERPROFILE%\.gemini\bin\agy.exe`. If you use v3.5.0 or a custom install,
  point PowerShell at the installed backend and retry in the same terminal.

  ```powershell
  $backend = "$HOME\.gemini\bin\agy.exe"
  if (Test-Path -LiteralPath $backend -PathType Leaf) {
      $env:AGSWITCH_LS_BINARY = $backend
      ag add
  }
  ```

  For a custom Desktop install, use the full path of `language_server.exe`
  instead. You can also configure your own `client_id` and `client_secret`
  or set `AGSWITCH_CLIENT_ID` and `AGSWITCH_CLIENT_SECRET`.
- **Google did not return a refresh token:** remove ag's access at
  `myaccount.google.com/permissions` and try `ag add` again.
- **Window label is stale after switching:** launch Antigravity with
  `--remote-debugging-port=9333` (or set `AGSWITCH_CDP_PORT` to its DevTools
  port) so `ag` can reload the window after an in-place switch. Without it the
  switch still completes (`switched in place`).
- **`ag next` used old quota order:** it sorts from the cached table. Run `ag`
  or `ag -r` first to refresh.
- **`ag update` cannot write the binary:** reinstall in a user-writable directory or run
  `ag update` with permission to write the install directory.
- **Antigravity not found on Linux:** `ag` looks at `/usr/bin/antigravity-app` and
  `/opt/antigravity-app/antigravity`; set `AGSWITCH_APP_BINARY` to override.

## Platform support

Linux and Windows x86_64 are release targets. On Windows use a current
Windows 10 or 11 installation with the system `curl.exe`, Windows PowerShell
and Antigravity Desktop with unified login or Antigravity IDE. Run as an ordinary
user in the same session as the app, including on Remote Desktop.

The [Windows installer](../install.ps1) installs the latest `ag.exe` in
`%LOCALAPPDATA%\Programs\agswitch` and updates your user PATH. Set
`$env:AGSWITCH_INSTALL_DIR` to choose a different folder. For a manual install,
download `ag-windows-x86_64.exe` and `SHA256SUMS` from the [latest release](https://github.com/rohityadav-sas/agswitch/releases/latest).
Check `Get-FileHash .\ag-windows-x86_64.exe` against the Windows entry,
rename the binary to `ag.exe` and place it on your PATH.

The default Desktop executable is `%LOCALAPPDATA%\Programs\Antigravity\Antigravity.exe`
or `%ProgramFiles%\Antigravity\Antigravity.exe`. For a custom installation,
set `$env:AGSWITCH_APP_BINARY` to the full path of the desktop executable.
The language server is located under `resources\bin\language_server.exe`.

| Windows path | Purpose |
| --- | --- |
| `%APPDATA%\agswitch\config.json` | Configuration and optional OAuth overrides |
| `%LOCALAPPDATA%\agswitch` | Account metadata, quota cache, restart history and lock |
| `%LOCALAPPDATA%\agswitch\vault` | Per-user DPAPI-encrypted credentials and index backup |
| `%APPDATA%\Antigravity` | Antigravity profile unless overridden by its launch arguments |
| `%USERPROFILE%\.gemini\antigravity-unified-session` | Empty marker that tells the desktop to load the unified credential |

If a previously saved account can read quota but the desktop cannot load
the account, run `ag add` again and select that same address. The Windows
login requests the unified API permission needed by Antigravity Desktop.

The vault belongs to the Windows user who saved it. Copying the directory
to another machine is not a supported way to transfer accounts.

### Antigravity IDE on Linux and Windows

With the IDE open, run `ag next`. The CLI asks each IDE backend to reread
the shared session and checks its reported email before completing the
switch. This works with or without the desktop app running. No separate
extension is needed.

On Linux, `ag` looks for `~/.gemini/bin/agy` running as a hub under
`antigravity-ide`. Standalone CLI hubs are ignored. For a renamed IDE binary
set `AGSWITCH_IDE_BINARY` to its absolute executable path. On Windows set
`$env:AGSWITCH_IDE_BINARY` to the full path of `Antigravity IDE.exe` for a
custom installation.

On IDE 2.10.0, changing `antigravity.showInstanceHeader` rerenders the
built-in panel. To trigger this, `ag` temporarily changes the active IDE
profile's `User/settings.json` for about half a second. It restores the
original bytes or removes the temporary file if none existed. Windows locks
out other writers. Linux uses an advisory lock and skips restoration if it
detects a concurrent edit or replacement. An abrupt exit during refresh can
leave the display setting in place. Finish panel drafts before switching.
The IDE window stays open.

With the default `skip_onboarding` setting, a background helper looks for
**Before you get started** in the verified IDE's Agent and Settings views.
It only presses Continue when the signed-in label matches the requested
account, the English dialog is recognized and both optional boxes are
unchecked. A later switch cancels the previous helper.

- **Linux** uses AT-SPI through `/usr/bin/python3`, PyGObject and the Atspi
  2.0 bindings. If the IDE is missing from the accessibility tree, close
  it and launch it with the following command. This enables accessibility
  for that process without changing the desktop's global settings.

  ```sh
  env -u NO_AT_BRIDGE ACCESSIBILITY_ENABLED=1 GTK_MODULES=atk-bridge antigravity-ide --force-renderer-accessibility
  ```

  If accessibility is unavailable, dismiss the dialog manually. To check
  a signed-in IDE from a source checkout without switching accounts, run
  `cargo test --locked linux_ide_smoke -- --ignored`.
- **Windows** uses UI Automation and may retry the display change once for
  1.2 seconds if the label is stale and `ui_reload` is enabled.

Wait for the Agent panel and signed-in status label to load before switching.
Keep the IDE panel and status bar visible. Set `"skip_onboarding": false`
in the existing version 1 configuration to handle onboarding manually.
With a locked file, a different settings
profile or an incompatible IDE build, the label may stay stale. Run the same
account number again to retry. Set `ui_reload` to false to disable the
settings change and panel refresh.

### Windows tests

Run `cargo test --locked` for the isolated switch test. It uses synthetic
accounts and a temporary Credential Manager target. To check a real desktop,
sign in, close Antigravity and run
`cargo test --locked windows_desktop_smoke -- --ignored`. This opens the app,
checks the signed-in identity through the language server, restarts it,
checks again and closes it.

To test real accounts, save them with `ag add`, check that `ag -r`
shows at least two healthy accounts and close Antigravity. The following
opt-in test cycles through all saved accounts with `ag next`, then
switches while closed and checks the next launch. It checks the desktop
identity, Credential Manager and live quota after each switch and attempts
to restore the starting account before exiting.
Leave Antigravity IDE open during this test to
also check its original backend PID, identity, live quota and panel
refresh errors. Check the visible status bar separately.

```powershell
cargo build --locked --release
$env:AG_TEST_EXE = (Resolve-Path .\target\release\ag.exe).Path
cargo test --locked windows_live_roundtrip -- --ignored --nocapture
```

## Linux files

| Path | Purpose |
| --- | --- |
| `~/.config/agswitch/config.json` | Configuration (cache lifetime, optional OAuth overrides, and other settings) |
| `~/.cache/agswitch/state.json` | Cached quota/tier data and last-active metadata |
| `~/.cache/agswitch/restarts.json` | Recent fallback restart timestamps |
| `~/.local/share/agswitch/accounts.json` | Saved-account metadata and order; credentials stay in the system keyring |
