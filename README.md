<div align="center">
  <h1>ag</h1>
  <p><strong>Antigravity account switcher and live quota dashboard</strong></p>

  <p>
    <a href="https://github.com/rohityadav-sas/agswitch/releases/latest"><img src="https://img.shields.io/github/v/release/rohityadav-sas/agswitch?style=for-the-badge&label=release&color=6366F1&logo=github&logoColor=white" alt="Latest release"></a>
    <img src="https://img.shields.io/badge/platform-Linux%20x86__64-0EA5E9?style=for-the-badge&logo=linux&logoColor=white" alt="Linux x86_64">
    <img src="https://img.shields.io/badge/keyring-secured-8B5CF6?style=for-the-badge&logo=gnome&logoColor=white" alt="System keyring secured">
    <img src="https://img.shields.io/badge/telemetry-none-EF4444?style=for-the-badge" alt="No telemetry">
  </p>

  <h3>Switch Antigravity accounts without logging out.</h3>

  <p>See weekly and 5-hour quota for every saved account in one compact table,<br>and keep your sessions safely in your system keyring.</p>

  <p>
    <a href="#install"><img src="https://img.shields.io/badge/Install%20now-6366F1?style=for-the-badge&logo=gnometerminal&logoColor=white" alt="Install now"></a>
    <a href="docs/USAGE.md"><img src="https://img.shields.io/badge/Read%20the%20guide-0F172A?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Read the guide"></a>
  </p>
</div>

<p align="center">
  <img src="assets/readme/usage.svg" alt="ag table showing weekly and 5-hour quota for five accounts" width="100%">
</p>
<p align="center"><sub>Every account. Every quota. One table.</sub></p>

## ✨ What you get

- 🔁 **Switch in one command** — `ag work` or `ag 2` moves Antigravity to another account while it stays open.
- 📊 **See every quota** — weekly and 5-hour headroom for every saved account at a glance, with reset times.
- ⚡ **Refresh as you look** — cached rows appear immediately and update as stale quotas refresh; `ag -r` forces every account to refresh.
- 🔎 **Sort what's left** — order by Gemini or Claude/GPT quota, put usable accounts first, or sort by email; `ag next` cycles in the same order.
- 🔐 **Private by default** — sessions stay in your system keyring, never in plaintext files.
- 📥 **Updates built in** — `ag update` verifies and replaces the binary in place.

## 🔁 Switch in seconds

<p align="center">
  <img src="assets/readme/switch.svg" alt="Switching accounts with ag work in 2.4 seconds" width="100%">
</p>
<p align="center"><sub>No logout. No browser. Antigravity stays open.</sub></p>

## 📊 Sort by what's left

<p align="center">
  <img src="assets/readme/ready.svg" alt="ag -s ready showing accounts with quota left first and exhausted accounts dimmed" width="100%">
</p>
<p align="center"><sub><code>ag -s ready</code> puts accounts with quota left first and dims exhausted ones.</sub></p>

## 🚀 Install

**Linux x86_64** — paste this in your terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
```

Then run `ag` to see your accounts. You’ll need the **Antigravity desktop app** (the Hub app, not the IDE) and a running **system keyring** such as GNOME Keyring.

Update anytime with `ag update`.

## ⚡ Quick start

```sh
ag add          # add a Google account
ag add -m       # add several accounts in a row (press q to finish)
ag              # see weekly and 5-hour quota for every saved account
ag 2            # switch by number, email, or unique email prefix
ag next         # switch to the next account in order
ag -s ready     # put accounts with quota left first
ag -s gemini    # sort by Gemini remaining quota (highest first)
ag -r           # force refresh every account's quota
ag remove 2     # remove a saved account
ag update       # update ag to the latest release
```

Need more? See the [usage guide](docs/USAGE.md) for every command and troubleshooting.

<div align="center">
  <sub>Official releases are Linux x86_64 only. Made for the Antigravity desktop app.</sub>
  <br><br>
  <a href="docs/USAGE.md">Usage guide</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="https://github.com/rohityadav-sas/agswitch/releases">Releases</a> ·
  <a href="https://github.com/rohityadav-sas/agswitch/issues">Issues</a> ·
  <a href="LICENSE">MIT License</a>
</div>
