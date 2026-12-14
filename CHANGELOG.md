# Changelog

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
