<div align="center">
  <h1>ag</h1>
  <p><strong>Antigravity account switcher and live quota dashboard</strong></p>

  <p>
    <a href="#-installation"><img src="https://img.shields.io/badge/Install%20now-6366F1?style=for-the-badge&logo=gnometerminal&logoColor=white" alt="Install now"></a>
    <a href="docs/USAGE.md"><img src="https://img.shields.io/badge/Read%20the%20guide-0F172A?style=for-the-badge&logo=readthedocs&logoColor=white" alt="Read the guide"></a>
  </p>
</div>

## 🚀 Installation

**Linux x86_64**

```sh
curl -fsSL https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.sh | sh
```

**Windows x64 (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/rohityadav-sas/agswitch/main/install.ps1 | iex
```

Open Antigravity Desktop or Antigravity IDE once. Run `ag add` to sign in, then `ag` to check your quota.

[Manual downloads](https://github.com/rohityadav-sas/agswitch/releases/latest) · [Troubleshooting](docs/USAGE.md#troubleshooting)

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
ag add -m       # open the next sign-in automatically (Ctrl+C to stop)
ag              # see available weekly and 5-hour limits for saved accounts
ag 2            # switch by number, email, or unique email prefix
ag best         # choose the account with the most usable quota
ag repair       # sign in again to accounts with broken credentials
ag next         # switch to the next account in order
ag next --ready # skip exhausted accounts and those needing sign-in
ag --cached     # show the last local snapshot offline
ag --json       # output the account list as JSON
ag -s           # sort by highest available quota (--asc for lowest)
ag -r           # force refresh every account's quota
ag -r 1,4,7     # refresh only these accounts without switching
ag remove 2     # remove a saved account
ag export       # create an encrypted ag-accounts.agx backup
ag import       # merge saved accounts from ag-accounts.agx
ag update       # update ag to the latest release
ag uninstall    # keeps saved accounts and configuration unless you add --purge
```

See the [usage guide](docs/USAGE.md) for every command and troubleshooting.
