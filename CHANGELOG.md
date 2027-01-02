# Changelog

## 3.7.0 - 2027-01-02

### Added

- `ag best` switches to the healthy account with the most usable quota,
  keeping the current account on a tie. Use `ag best -r` for a full refresh.
- `ag -r 1,4,7` refreshes only selected accounts without switching. Saved
  numbers, emails and unique prefixes work with sorting and JSON output.
- `ag repair` checks saved sign-ins and opens consecutive browser tabs for
  broken credentials. It verifies the email before saving each repair and
  preserves account order. Press Ctrl+C to stop.

## 3.6.7 - 2027-01-02

### Fixed

- `ag update` now overwrites the progress line before clearing any leftover
  text, skips unchanged frames and hides the cursor during interactive
  updates. This reduces flicker in Windows terminals and over Remote Desktop.
- Ctrl+C now cancels release checks, downloads, retries and checksum
  requests. Cancelling before installation keeps the existing executable
  and removes the partial download.

## 3.6.6 - 2027-01-02

### Changed

- `ag add -m` and `ag add --many` now open the next Google sign-in tab
  automatically after each account is saved and verified. Press Ctrl+C to
  stop. A sign-in, save or verification failure also stops the loop.
  Regular `ag add` still adds one account.

## 3.6.5 - 2027-01-02

### Added

- `ag update` and the Linux and Windows quick installers now show a live
  download bar with percentage, bytes transferred, total size and speed.
  If the server omits the file size, the display shows bytes and speed.
- A spinner shows when the download is connecting, and a waiting message
  appears if the transfer stalls. Redirected output skips the live display.

## 3.6.4 - 2027-01-02

### Fixed

- The terminal cursor stays hidden while `ag` and `ag -r` refresh the
  interactive dashboard. It reappears when the refresh finishes, fails,
  or is interrupted with Ctrl+C. Cached, JSON and piped output are unchanged.

## 3.6.3 - 2027-01-02

### Fixed

- Windows releases now link the Visual C++ runtime statically. This fixes
  silent startup failures on PCs missing `VCRUNTIME140.dll`. If v3.6.2
  exits without printing a version, rerun the PowerShell installer.
- The Windows installer and `ag update` now check that the downloaded
  executable starts and reports its version before replacing the installed
  copy. Release checks also reject external Visual C++ runtime dependencies.

## 3.6.2 - 2027-01-02

### Fixed

- Fixed `unauthorized_client` errors when refreshing accounts transferred
  between Linux and Windows. For built-in consumer sign-ins, `ag` now
  selects the OAuth client using the original sign-in format. Run `ag -r`
  to retry an existing import without importing the backup again.
- The dashboard now shows token renewal failures even when Google still
  returns quota. `ag next --ready` skips accounts with refresh errors.
- Desktop sync preserves newer saved credentials. Token renewal keeps the
  existing refresh token if Google returns an empty replacement and avoids
  a second renewal when a newly issued access token is rejected.
- Import clears stale quota and sign-in errors for newly added accounts
  while preserving cached data for skipped duplicates.

## 3.6.1 - 2027-01-01

### Fixed

- Fixed missing weekly and five-hour limits for inactive accounts on Windows.
  For unified consumer sign-ins, `ag` now sends the account track header
  Google needs to return these limits without switching accounts.

## 3.6.0 - 2027-01-01

### Added

- Transfer saved accounts between PCs with passphrase-encrypted `ag export`
  and `ag import` backups. Import skips existing accounts and leaves the
  active login unchanged.
- Remove the CLI on Linux and Windows with `ag uninstall`. Saved accounts
  and configuration are kept by default. Use `--purge` to remove them too.

### Changed

- IDE switches now refresh the panel while verifying each running IDE
  backend in parallel. The CLI still waits for the expected account before
  reporting success.
- When Google returns only per-model limits, `ag` checks a second Cloud Code
  endpoint for weekly and five-hour usage without creating token files.

### Fixed

- Check the active IDE account before and after reading live usage to avoid
  assigning limits to the wrong account during a switch.
- Label per-model availability as `MODEL MIN` when usage windows are missing.
  Keep five-hour limits separate from weekly limits and skip invalid readings
  instead of showing full quota.
- Keep quota groups visible when hiding uncommon groups would leave an
  account with no displayed limits or exclude it from quota sorting.

## 3.5.1 - 2027-01-01

### Added

- Linux switches now verify the running Antigravity IDE backend and refresh
  its panel. An optional AT-SPI helper dismisses the recognized onboarding
  dialog when both choices are unchecked.
- A PowerShell installer for Windows x64 that checks the release checksum and adds `ag` to your user PATH.

### Fixed

- Desktop switches now notify the running app of onboarding changes, even
  when the saved account already matches. This fixes a stale dialog after
  switching back to a previous account.
- Linux distinguishes the desktop language server from IDE and CLI hubs.
- Windows `ag add` and token refresh now detect the IDE backend when
  Antigravity Desktop is missing or lacks a compatible OAuth client.
- OAuth discovery keeps each backend's configuration together and continues
  past incompatible installations. Windows errors now explain how to locate
  the backend.

## 3.5.0 - 2027-01-01

### Added

- Windows x64 support for Antigravity Desktop with Unified Google Login.
  The active account uses Windows Credential Manager. Saved accounts and
  the recovery index use per-user DPAPI encryption.
- Native process detection, restart and verification in the current desktop
  session, plus PowerShell installation instructions and Windows self-update.
- Windows CI, isolated account switching tests and an opt-in desktop test.
- Windows switches now ask the running Antigravity IDE backend to reread the
  session and verify its account. The built-in panel refreshes the native
  status bar without installing an extension or restarting the IDE.
- Windows IDE onboarding runs in the background after the switch succeeds.
  Set `skip_onboarding` to false to leave the dialog open.

## 3.4.0 - 2026-12-31

### Removed

- Windows support removed entirely: source-level platform branches, Windows
  CI jobs, and the `ag-windows-x86_64.exe` release asset. `ag` is now
  Linux x86_64 only. Historical Windows binaries in old releases are
  unsupported.

### Added

- Free-text account queries now match in tiers (exact, prefix, substring,
  fuzzy subsequence — `ag spam`, `ag rohityadavspam`) and prompt with a
  numbered picker when several accounts match at the best tier, instead of
  erroring. Serial numbers keep their strict index semantics.

### Fixed

- Switch verification no longer false-negatives against a freshly restarted
  language server: per-attempt RPC timeout is 1s with an adaptive deadline
  (long while the LS is still initializing, 8s after it first answers), and
  errors now include their cause chain. Full app restarts also wait for the
  old DevTools port to be released before relaunching (a linger-bound port
  silently disabled DevTools for the whole session), and DevTools port
  discovery validates candidates against a live probe.
- `ag add` now completes Google's `VALIDATION_REQUIRED` account verification
  in one go: after saving, it drives Antigravity to its sign-in screen,
  opens the validation URL from the quota API's 403 response in the browser,
  polls until verification clears, syncs the rotated credential back, and
  finishes the in-app sign-in by clicking "Continue with Google" over
  DevTools when the window is stuck on onboarding.
- Switch rollback now also triggers when failure happens after the language
  server/app was killed or signed out but before the credential write, and
  restore relaunches Antigravity and verifies the restored account instead
  of reporting success blindly.
- Ctrl-C during a switch or refresh now unwinds through the normal error
  paths (including rollback) instead of killing the process mid-transaction.
- The DevTools reload and the local language-server client have overall
  deadlines; a slow or trickling server can no longer hang a switch.
- OAuth callback `error` responses are honored only after the `state` check,
  and token refresh falls back to alternate detected client secrets when
  Google answers `invalid_client`.
- Randomness for OAuth state/PKCE and WebSocket keys fails closed when the
  system RNG is unavailable instead of degrading to a predictable PRNG.
- The legacy all-credentials vault entry is deleted after migration, vault
  writes verify the real keyring entry (not just the index hash), and a
  corrupt `accounts.json` is quarantined and restored from the keyring
  backup instead of bricking every command.
- HTTPS redirects are restricted to HTTPS (no plaintext downgrade of
  credential-bearing requests), the curl fallback ignores `~/.curlrc`, and
  truncated curl output is no longer parsed as a complete response.
- Quota calls retry 429/5xx responses with backoff (honoring `Retry-After`)
  and each refresh job has a wall-clock budget.
- `ag -s <account>` no longer eats the account as the sort value; listing
  flags combined with an account are now an error instead of being silently
  ignored. Bundled short flags (`-rs`, `-squota`), negative account
  references, and `--` in `ag remove` are supported.
- Live redraws size columns from actual cell contents and hard-truncate to
  the terminal width, eliminating frame drift on narrow terminals; tiny
  terminal heights now get a fitted frame.
- Declining an `ag remove` confirmation exits non-zero; writing help,
  tables, and status lines to a broken pipe or full disk no longer panics.

### Changed

- Account switching is faster: the credential is written before the LS
  kill, kill grace periods are tighter, daemon/verify polling is
  finer-grained (sub-second HTTP timeouts), and the window's conversation
  route is captured before the switch and restored afterwards (the window
  is also brought to front and focus is emulated over DevTools, since an
  occluded Electron window throttles JS timers and may not load the new
  account or accept navigation until focused; restoration also waits for
  the app's router to settle instead of trusting the URL during reload).
- CI gains an MSRV (1.88) check job and a `cargo audit` job gating releases.
- Self-update version comparison handles extra components and prereleases;
  update temp files are created exclusively with random names.

## 3.3.4 - 2026-12-27

### Fixed

- Collapse newlines and control characters in `truncate_display`, extract
  `error.message` from JSON quota API errors, and count physical emitted lines
  in `redraw_in_place` so multi-line API errors never corrupt live table
  redraws or duplicate headers.

## 3.3.3 - 2026-12-21

### Changed

- Speed up direct switches by reading only the outgoing and target accounts’
  saved credentials, skipping redundant vault writes, and reusing the
  running app’s launch arguments.
- Let `ag next` choose from the saved index and cached quota when the active
  account is known. `ag next --ready` still checks saved credentials.
- Remove redundant language-server requests during in-place switches.
  Verification still requires an exact email match, with rollback on failure.
- In a live benchmark alternating between two accounts, median switch time
  fell from 4.34 seconds to 3.23 seconds across four switches per build.

### Added

- Add regression tests for selective credential loading and exact email
  verification when the language server initially reports a different account.

## 3.3.2 - 2026-12-21

### Changed

- Speed up `ag -r` by refreshing up to 32 accounts concurrently. Automatic
  refreshes still use up to eight workers. If the OS limits thread creation,
  existing workers finish the queue.
- In a live benchmark with 28 accounts and five runs per build, median
  forced-refresh time fell from 5.78 seconds to 2.11 seconds.

### Added

- Run `AGSWITCH_TIMING=1 ag -r` to see the worker count, the wait before
  the last job started, and the time spent refreshing and saving results.

## 3.3.1 - 2026-12-21

### Changed

- Show cached quotas in the interactive dashboard before opening the keyring
  or contacting Antigravity. Piped and JSON output still print once.
- Fetch active-account quota from Antigravity’s language server when the
  account matches. Fall back to the cloud if the local lookup fails or has
  no usable quota. Other accounts continue refreshing in parallel.
- Allow normal reads to reuse the language server’s cache. `ag -r` requests
  fresh quota from the server and bypasses the CLI cache.
- Fetch account status once during dashboard startup while loading saved
  accounts. Discard local results if the active session changes mid-refresh.

### Added

- Add regression coverage for local quota requests and an opt-in benchmark
  comparing direct cloud requests with cached and forced local requests.

## 3.3.0 - 2026-12-20

### Added

- Use `ag --cached` to read local account metadata and quotas offline, or
  `ag --json` for scriptable output. Both flags work together.
- Use `ag next --ready` to skip accounts that need sign-in or lack usable
  cached quota.
- Show cache age after a failed refresh and seconds for resets under a minute.

### Changed

- Limit quota refreshes to eight workers and queue the active account first.
- Reuse refresh snapshots, compute each quota sort key once per sort, and
  share sort option parsing between the dashboard and `ag next`.

### Fixed

- Match previously selected accounts by exact email during removal and
  switching. Clear cached data when an account is removed.
- Attempt to restore the previous keyring state if startup, verification,
  or saving fails after applying a new credential.
- Discard refresh results when credentials or cached data changed concurrently.
- Rank accounts by visible quota groups and show all groups when filtering
  would otherwise hide every quota column.

## 3.2.1 - 2026-12-19

### Fixed

- Compute the `WEEKLY` column width dynamically so the `5H` column stays
  aligned when weekly reset times span 7+ characters (e.g. `20h 41m`).

## 3.2.0 - 2026-12-19

### Added

- Windows x86_64 support (`ag-windows-x86_64.exe`) with zero additional Rust
  dependencies and zero impact on the Linux binary size:
  - HTTPS via built-in `curl.exe` (`-K -` over stdin with `CREATE_NO_WINDOW`).
  - Native Windows Credential Manager FFI (`advapi32.dll`, compatible with
    `keyring = "4"` entries).
  - Browser launch via `ShellExecuteW` (`shell32.dll`) and cryptographic
    randomness via `BCryptGenRandom` (`bcrypt.dll`).
  - Self-update (`ag update`) with Windows rename-aside executable replacement.
  - Windows CI (`clippy`, `test`, release build) and release asset publishing.

## 3.1.0 - 2026-12-19

### Changed

- Dropped the embedded TLS stack (`ureq` + `rustls`), reducing `ag-linux-x86_64`
  from 2.0 MB to 881 KB (-56%; -81% from v2.0.0) while keeping identical live
  refresh speed and full PIE/RELRO hardening.
- Added runtime `dlopen` support for system `libcurl` (`libcurl.so.4`, then
  `libcurl-gnutls.so.4`) with a cross-thread handle pool for TLS/HTTP2
  connection reuse, falling back to the `curl` CLI (`-K -` via stdin) if
  libcurl is unavailable.
- Added a direct localhost `TcpStream` HTTP client for the language server and
  DevTools endpoints with `Content-Length` and chunked early completion.
- Tightened the CI release binary size gate from 7 MB to 1.2 MB and documented
  the runtime `libcurl`/`curl` requirement in `README.md`.

## 3.0.0 - 2026-12-19

### Changed

- Rebuilt the runtime stack for an ultra-minimal release binary, reducing
  `ag-linux-x86_64` from 4.7 MB to 2.0 MB (-57%) with zero feature loss.
- Replaced `reqwest` (and `tokio`/`hyper`/`tower`) with `ureq` v3 using
  `rustls` + `ring` + `platform-verifier`.
- Replaced `keyring` (and `zbus`/`async-io`) with a direct `libsecret-1.so.0`
  `dlopen` backend (plus `secret-tool` fallback) using the exact same Secret
  Service attributes and labels for full backward compatibility.
- Replaced `clap` with a lightweight hand-written CLI parser, `tungstenite`
  with a minimal RFC 6455 localhost WebSocket client, and `chrono`, `url`,
  `open`, `directories`, `fs2`, `rand`, `thiserror`, and `self-replace` with
  minimal `std`/`libc` helpers.
- Enabled fat LTO (`lto = true`) in the release profile and deduplicated
  `base64` to v0.23.

## 2.0.0 - 2026-12-19

### Changed

- Streamlined the CLI to six core actions: `ag`, `ag <ACCOUNT>`, `ag next`,
  `ag add [-m]`, `ag remove <ACCOUNT> [-y]` (`rm`), and `ag update`.
- Simplified `-s`/`--sort` to `quota` (defaulting to highest available quota
  when `-s` is passed without a value, with `--asc`/`--desc`).
- Redesigned the dashboard into a clean 3-column table (`#`, `ACCOUNT`,
  `WEEKLY`, `5H`) with optimistic streaming updates, live spinners, and
  viewport-capped redraws.
- Prioritized the active account on its own dedicated connection when
  refreshing quotas, while keeping full parallel refresh for all other accounts.
- Added an animated spinner with elapsed seconds during account switching and a
  dimmed `·` separator between email and duration.

### Fixed

- Fixed Proto3 JSON `0.0` `remainingFraction` omission so exhausted accounts
  display `0%` instead of `100%`.
- Prevented stale local Language Server quota data from overwriting freshly
  fetched cloud quotas for the active account.

### Removed

- Removed legacy commands, custom account names/labels, `--json`, `--no-color`,
  `--via-cli`, `update --check`/`--force`, and unused dependencies (`rusqlite`,
  `humantime`).

## 1.5.0 - 2026-12-16

### Added

- `--sort ready` puts accounts with remaining quota first, dims exhausted
  accounts, and adds a ready/limited summary with the next reset to the footer.
- The table hides quota groups that appear on fewer than half of the visible
  accounts and notes them in the footer, for example `Claude/GPT: 1 of 28`.

### Changed

- The account column shows the most common email domain once in the header and
  keeps full addresses for accounts on other domains.
- Compact rows name a single quota group once in a header and show a short
  reset such as `0% 4d` for exhausted accounts.
- Reset hints now read `wk in 4d 1h` instead of using the `↻` glyph, which some
  terminal fonts render poorly.
- The `★` best-account marker is yellow and bold for better visibility.

### Fixed

- Compact rows pad account numbers to two columns, so rows 10 and above no
  longer shift right by one character.

## 1.4.0 - 2026-12-16

### Added

- `-f, --filter <QUERY>` narrows the table, cards, usage, `ag list`, and live
  mode to accounts matching an email, saved name, or label. Account numbers
  stay tied to the full list, so filtered rows still show the number to switch.
  The footer reports how many accounts matched, `★` is still computed from the
  full list, JSON includes each account number, and `ag monitor -f` limits both
  output and alerts to matching accounts.

### Changed

- `ag doctor` now warns when the last onboarding marker write failed, so the
  failure is still visible after the one-time switch warning.

## 1.3.3 - 2026-12-16

### Added

- `ag onboarding` without an argument shows the current setting. `ag doctor`
  now includes the onboarding setting too.

### Changed

- A failed write to Antigravity's onboarding storage is reported once until a
  later write succeeds, instead of on every switch.
- `ag onboarding off` now says that `ag` will no longer mark the terms modal as
  seen, instead of saying the modal will be "left unchanged".

## 1.3.2 - 2026-12-16

### Added

- `ag onboarding on|off` turns automatic acceptance of Antigravity's terms
  modal on or off, and writes the config schema fields in one step.

### Fixed

- The onboarding notice is now shown once, tracked in local state, instead of
  on every switch between different accounts.
- `ag onboarding off` writes the config schema version along with
  `"skip_onboarding": false`, so an opt-out is not mistaken for a legacy config
  and migrated back to on.
- Config migration is best-effort when an existing config cannot be rewritten,
  so a read-only config directory does not break every command.
- A failed write to Antigravity's `app_storage.json` now prints a warning to
  stderr instead of being silently ignored.

## 1.3.1 - 2026-12-16

### Fixed

- `ag add --many` now exits on Ctrl-D instead of starting another browser
  sign-in. `--many` also rejects `--label`, `--email`, and `--use`, which
  cannot be applied sensibly to every account in one session.
- Error status lines now go to stderr, and the browser-failure sign-in URL is
  printed plainly instead of dimmed. `ag doctor` uses the shared status glyphs.
- The sign-in URL fallback now waits 45 seconds instead of 10, so password and
  2FA flows are not interrupted.

### Changed

- Onboarding marking is configurable again. `skip_onboarding` defaults to
  `true`; set it to `false` to stop accepting Antigravity's terms modal on the
  user's behalf. Existing configs are migrated to the new default, switches
  show a one-line notice the first time an account is marked, and `ag reload`
  no longer writes the marker.
- The sign-in countdown uses the plain `◐` glyph, and the `--many` prompt is
  styled like the rest of the CLI.

## 1.3.0 - 2026-12-15

### Added

- `ag add --many` adds several accounts in one session. Press Enter to keep
  going or `q` to finish.
- `ag add` now uses the suggested account name without prompting. Pass
  `--label` or run `ag rename <number> <name>` to change it.
- Re-adding an existing account is reported as already saved instead of
  "Updated", so it is clear when Google returned a previously saved account.
- Status lines across the CLI now use the same `✓` / `!` / `✗` glyphs and dim
  follow-up hints.

### Changed

- OAuth always shows Google's account chooser. The sign-in link is only printed
  when the browser cannot open or has not returned within 10 seconds, and the
  terminal shows a sign-in countdown while waiting.
- The onboarding terms modal is now skipped automatically on switches and
  reloads. The `--skip-onboarding` flag and the old config field were removed.

## 1.2.3 - 2026-12-15

### Added

- `ag uninstall` removes the CLI, its `agswitch` alias, saved account
  credentials from the keyring, and the config, cache, and data directories.
  Use `--keep-data` to keep saved accounts and history, or `--yes` to skip the
  confirmation prompt. Antigravity's active credential is left untouched, so
  the desktop app stays signed in.

## 1.2.2 - 2026-12-14

### Changed

- Release binaries are about half the size: roughly 6 MiB instead of
  11.9 MiB. This comes from size-optimized code generation, abort-on-panic,
  dropping unused HTTP/2 and charset support from the HTTP client, hiding
  internal symbols from the dynamic symbol table, and using rustls's smaller
  `ring` crypto backend instead of `aws-lc-rs`.
- TLS 1.2/1.3, the system trust store, and proxy support are retained. The
  `ring` backend does not provide post-quantum key exchange.

## 1.2.1 - 2026-12-14

### Fixed

- A saved account whose keyring credential is missing or unreadable is now
  shown with a clear `ag login` warning instead of displaying stale cached
  quota as if the account were healthy.
- `ag doctor` reports whether the keyring metadata backup is in sync.
- `ag update` allows slow-but-healthy downloads (15-minute cap) and retries a
  failed download, instead of giving up after five minutes.

## 1.2.0 - 2026-12-14

### Changed

- Saved credentials now live in one keyring entry per account
  (`service=agswitch, username=account:<email>`) instead of one vault blob.
  Labels, ordering, and credential hashes live in
  `~/.local/share/agswitch/accounts.json`.
- Refreshes and switches rewrite only credentials that changed, and skip the
  account-index file when nothing changed.
- The 1.1.x single-vault keyring entry is migrated automatically on first run
  and kept untouched as a recovery backup.

### Fixed

- Migration quarantines a credential whose embedded email does not match its
  saved account instead of copying the wrong secret forward.
- Duplicate account entries in the old vault are collapsed during migration.
- Piping output into `head` or a pager no longer panics with a broken pipe.

### Performance

- Quota history stays in SQLite. On a 5,000-sample microbenchmark, inserts cost
  about 30 us/row and indexed reads about 0.3 ms, versus 6 us/row appends and a
  0.5 ms full scan for JSONL. At this volume the difference is negligible, and
  SQLite preserves existing history and stores it more compactly.

## 1.1.2 - 2026-12-14

### Fixed

- The active account is now identified from the keyring credential rather than
  the language server. A delayed language-server response can no longer save
  one account's tokens under another account's email.
- Vault writes from `ag add`, `ag login`, `ag adopt`, and quota refresh re-read
  and merge under the store lock, so long-running commands cannot overwrite a
  concurrent switch. Refresh no longer holds the lock during network calls.
- `ag 7` with only three accounts reports an error instead of falling through
  to a matching email or label. Duplicate labels and local parts are reported
  as ambiguous instead of silently selecting the first account.
- `ag rm` and `ag logout` ask for confirmation in interactive shells and
  require `--yes` otherwise.
- Switching or reloading the active account keeps the newer credential instead
  of replacing it with an older vault copy. A credential whose embedded email
  does not match its saved account is refused.
- Language-server quota, name, and tier data is only applied when it belongs to
  the active credential. Cached quota stays visible with a warning when a
  refresh fails.
- History write failures no longer abort a refresh or discard freshly saved
  tokens.
- `--json` output is clean: OAuth progress goes to stderr, and `ag add --use`
  and `ag login` include the switch outcome.
- `ag doctor` reads the Antigravity version from `app.asar` again; the ASAR
  pickle header was parsed eight bytes too early.
- `ag update` skips blank or malformed `SHA256SUMS` lines. The monitor rejects
  a zero interval and survives transient refresh failures.

### Changed

- Official releases are Linux x86_64 only. Windows builds, assets, the
  PowerShell installer, and release-path claims were removed.
- `ag add --via-cli` holds the store lock while the keyring is temporarily
  signed out, and restores the previous credential even when login fails.
- Regression tests cover account resolution, vault upserts, credential
  identity, ASAR parsing, and checksum parsing.

## 1.1.1 - 2026-12-14

### Changed

- `ag update --force` reports a reinstall when the latest release is already
  installed, instead of showing the same version on both sides of an arrow.
- Release builds smoke-test the packaged Linux and Windows binaries before
  uploading them.
- The unwritable-directory error from `ag update` no longer has doubled
  punctuation.

## 1.1.0 - 2026-12-14

### Added

- `ag update` downloads the latest release, verifies its SHA-256 checksum, and
  atomically replaces the running binary. `ag update --check` only reports
  whether a newer version exists, and `--force` reinstalls the current release.
- `ag upgrade` is an alias for `ag update`.

### Changed

- Releases are now created automatically when the `Cargo.toml` version changes
  on `main`, or when a `v*` tag is pushed. The tag and release name are derived
  from that single version value.
- CI checks that `Cargo.toml`, `Cargo.lock`, `CHANGELOG.md`, and the release tag
  all agree before building or publishing.
- Release notes are rendered from the matching `CHANGELOG.md` section.
- Installers use GitHub's `releases/latest/download` URL instead of the API,
  retry failed downloads, and refuse to install without a valid `SHA256SUMS`
  entry.
- The Linux and Windows installers report the installed version and show whether
  an existing install was updated.

## 1.0.1 - 2026-12-14

Packaging release that matches the sdm release layout.

### Changed

- Linux downloads are a single bare `ag-linux-x86_64` binary instead of
  per-target tarballs.
- Windows downloads are a bare `ag-windows-x86_64.exe` instead of a zip.
- Checksums are published as `SHA256SUMS`.
- Official Linux builds now target x86_64 only; the ARM64 build was removed.

### Fixed

- `install.sh` no longer prints a `curl: Failed writing body` warning while
  resolving the latest release.

## 1.0.0 - 2026-12-14

First public release.

### Added

- Dense usage table with provider columns, headroom bars, five-hour tails, reset
  timers, active marker, and best-headroom star.
- Detailed cards with plan, weekly/5h bars, exact reset times, credits, token
  expiry, and cache age.
- `ag -w` live table that refreshes in place every 60 seconds and shows a
  countdown.
- `ag add`, `ag login <account>`, `ag rm <account>`, and `ag help`.
- `ag table`, `ag card [account]`, `ag --cards`, `ag --compact`, and bare
  `ag --json`.
- Linux install script and experimental Windows x64 installer.
- GitHub Actions CI and tagged release builds for Linux x86_64, Linux aarch64,
  and Windows x64.

### Changed

- The primary command is now `ag`. `agswitch` remains available as an alias.
- Account selection accepts numbers, e-mail, names, and unique prefixes.
- Fast-swap verification waits 6 seconds with a 2-second RPC timeout, avoiding
  unnecessary language-server restarts.
- The table is cache-first; `ag list` refreshes and `ag -w` keeps it live.

### Fixed

- Switches no longer fall back to a 9-12 second language-server restart when the
  language server is still completing Google re-authentication. Normal hot swaps
  finish in roughly 3-4 seconds, dominated by that Google round trip.
- ANSI-aware width calculation keeps colored columns aligned.
- `NO_COLOR`, `--no-color`, and piped output suppress styling consistently.
