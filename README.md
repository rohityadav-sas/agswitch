<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/readme/banner-dark.svg">
    <img src="assets/readme/banner-light.svg" alt="ag — Antigravity account switcher and live quota dashboard" width="100%">
  </picture>

  <p>
    <a href="https://github.com/rohityadav-sas/agswitch/releases/latest"><img src="https://img.shields.io/github/v/release/rohityadav-sas/agswitch?style=for-the-badge&label=release&color=6366F1&logo=github&logoColor=white" alt="Latest release"></a>
    <img src="https://img.shields.io/badge/platform-Linux%20x86__64-0EA5E9?style=for-the-badge&logo=linux&logoColor=white" alt="Linux x86_64">
    <img src="https://img.shields.io/badge/license-MIT-22C55E?style=for-the-badge&logo=opensourceinitiative&logoColor=white" alt="MIT license">
    <img src="https://img.shields.io/badge/keyring-secured-8B5CF6?style=for-the-badge&logo=gnome&logoColor=white" alt="System keyring secured">
    <img src="https://img.shields.io/badge/telemetry-none-EF4444?style=for-the-badge" alt="No telemetry">
  </p>

  <h3>Switch Antigravity accounts without logging out.</h3>

  <p>See live quota for every account, switch in one command,<br>and keep your sessions safely in your system keyring.</p>

  <p>
    <a href="#install"><img src="https://img.shields.io/badge/Install%20now-6366F1?style=for-the-badge&logo=gnometerminal&logoColor=white" alt="Install now"></a>
    <a href="docs/USAGE.md"><img src="https://img.shields.io/badge/Read%20the%20guide-0F172A?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Read the guide"></a>
  </p>
</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/wave-dark.svg">
  <img src="assets/readme/wave-light.svg" alt="" width="100%">
</picture>

## ✨ What you get

- 🔁 **Switch in one command** — `ag work` moves Antigravity to another account while it stays open.
- 📊 **See every quota** — weekly and 5-hour quota for all saved accounts at a glance.
- ⚡ **Fast switching** — switches usually finish in 2–4 seconds.
- 🔐 **Private by default** — sessions stay in your system keyring, never in plaintext files.
- 🔔 **Stay ahead of limits** — live watch mode, low-quota alerts, and local usage history.

## 🖥️ Preview

<p align="center">
  <img src="assets/readme/preview.svg" alt="ag dashboard preview" width="100%">
</p>

## 🚀 Install

**Linux x86_64** — paste this in your terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
```

Then run `ag` to see your accounts. You’ll need the **Antigravity desktop app** (the Hub app, not the IDE) and a running **system keyring** such as GNOME Keyring.

Update anytime with `ag update`.

## ⚡ Quick start

```sh
ag adopt        # save the account Antigravity is already using
ag add          # add another Google account
ag              # see quota for every saved account
ag 2            # switch by number, name, or email
ag list         # refresh quotas
ag -w           # live dashboard, refreshes every minute
ag monitor      # low-quota alerts
```

Need more? See the [usage guide](docs/USAGE.md) for every command and troubleshooting.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/wave-dark.svg">
  <img src="assets/readme/wave-light.svg" alt="" width="100%">
</picture>

<div align="center">
  <sub>Official releases are Linux x86_64 only. Made for the Antigravity desktop app.</sub>
  <br><br>
  <a href="docs/USAGE.md">Usage guide</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="https://github.com/rohityadav-sas/agswitch/releases">Releases</a> ·
  <a href="https://github.com/rohityadav-sas/agswitch/issues">Issues</a> ·
  <a href="LICENSE">MIT License</a>
</div>
