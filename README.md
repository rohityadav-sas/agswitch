<div align="center">
  <h1>ag</h1>
  <p><strong>Antigravity account switcher and live quota dashboard</strong></p>
  <p>Linux x86_64 · Windows x64 · <a href="https://github.com/rohityadav-sas/agswitch/releases/latest">Latest release</a></p>
  
  <p>
    <a href="#-installation"><img src="https://img.shields.io/badge/Install%20now-6366F1?style=for-the-badge&logo=gnometerminal&logoColor=white" alt="Install now"></a>
    <a href="docs/USAGE.md"><img src="https://img.shields.io/badge/Read%20the%20guide-0F172A?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Read the guide"></a>
  </p>
</div>

## 🚀 Installation

Install Antigravity Desktop and sign in once. Run `ag` as the same user
in the same desktop session as Antigravity.

### Windows x64

Download `ag-windows-x86_64.exe` and `SHA256SUMS` from the
[latest release](https://github.com/rohityadav-sas/agswitch/releases/latest).
Open PowerShell in the download folder. These commands check the download,
install `ag.exe` for your user and add it to PATH.

```powershell
$ErrorActionPreference = 'Stop'
$asset = 'ag-windows-x86_64.exe'
$expected = Get-Content .\SHA256SUMS | Where-Object { $_ -match '^[a-f0-9]{64}  ag-windows-x86_64\.exe$' }
if (!$expected -or (Get-FileHash $asset).Hash -ne ($expected -split ' ')[0]) {
    throw 'Missing or incorrect SHA-256 checksum'
}
$bin = Join-Path $env:LOCALAPPDATA 'Programs\agswitch'
New-Item -ItemType Directory -Force -Path $bin | Out-Null
Copy-Item $asset (Join-Path $bin 'ag.exe') -Force
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($path -split ';') -notcontains $bin) {
    [Environment]::SetEnvironmentVariable('Path', ("$path;$bin").TrimStart(';'), 'User')
}
$env:Path = "$bin;$env:Path"
ag --version
```

Windows Credential Manager holds the active session. Saved accounts are
encrypted with Windows DPAPI for your user. See [Windows setup and
testing](docs/USAGE.md#platform-support) for custom install paths and RDP.

### Linux x86_64

`ag` has no built-in TLS stack: HTTPS uses the system `libcurl` (loaded at runtime) or falls back to the `curl` command.

```sh
curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
```

For a manual install, download `ag-linux-x86_64` and `SHA256SUMS` from
the [latest release](https://github.com/rohityadav-sas/agswitch/releases/latest).

```sh
grep -E '^[a-f0-9]{64}  ag-linux-x86_64$' SHA256SUMS | sha256sum --check - &&
  install -Dm755 ag-linux-x86_64 "$HOME/.local/bin/ag"
```

### First switch

Run `ag add` for each Google account you want to save. Run `ag` to see
account numbers and quota, then `ag 2` to switch to the second account.
Use `ag update` to install future releases.

### Antigravity IDE on Windows

Keep the IDE open. `ag` verifies the new account with the IDE backend and
refreshes the built-in panel without restarting the IDE or installing an
extension. Finish panel drafts before switching because the panel reloads.

The status label can take a few seconds to catch up. By default, a background
helper dismisses **Before you get started** only when both optional boxes
are unchecked. The dialog may briefly appear after the command returns.
Set `"skip_onboarding": false` in `%APPDATA%\agswitch\config.json` to
handle it yourself. See [IDE behavior and settings](docs/USAGE.md#antigravity-ide-on-windows).

<p align="center">
  <img src="assets/readme/usage.svg" alt="ag table showing weekly and 5-hour quota for five accounts" width="100%">
</p>

## 🔁 Switch in seconds

<p align="center">
  <img src="assets/readme/switch.svg" alt="Switching accounts with ag work in 2.4 seconds" width="100%">
</p>

## 📊 Sort by quota

<p align="center">
  <img src="assets/readme/ready.svg" alt="ag -s quota showing accounts sorted by highest available quota" width="100%">
</p>


## ⚡ Usage

```sh
ag add          # add a Google account
ag add -m       # add several accounts in a row (press q to finish)
ag              # see weekly and 5-hour quota for every saved account
ag 2            # switch by number, email, or unique email prefix
ag next         # switch to the next account in order
ag next --ready # skip exhausted accounts and those needing sign-in
ag --cached     # show the last local snapshot offline
ag --json       # output the account list as JSON
ag -s           # sort by highest available quota (--asc for lowest)
ag -r           # force refresh every account's quota
ag remove 2     # remove a saved account
ag update       # update ag to the latest release
```

See the [usage guide](docs/USAGE.md) for every command and troubleshooting.
