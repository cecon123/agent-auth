# agy-auth

Fast, secure multi-account switcher and detailed model quota viewer for **Antigravity CLI (`agy`)** and **Antigravity Desktop** on **Linux** and **Windows**, written in Rust.

## Features

- **Zero plaintext secrets on disk**: Every saved account credential is stored exclusively in your OS keyring (Linux D-Bus Secret Service / Windows Credential Manager) under `service = "agy-auth"`.
- **Unified CLI + Desktop switching**: Swaps Antigravity's shared credential slot (`gemini`/`antigravity`) and `credential-user-scope` atomically.
- **Official detailed quota cards**: Captures live `plan_tier` and per-bucket model quotas (`gemini-5h`, `gemini-weekly`, `3p-5h`, `3p-weekly`, and any future buckets) through Antigravity's documented `agy --settings` + `statusLine` JSON schema—no private undocumented APIs.
- **Safe by default**: Automatically syncs refreshed tokens back before switching, auto-saves unmanaged active sessions, rolls back if `login` is cancelled, and only restarts Antigravity Desktop when `--restart` is passed.

## Install

```bash
cargo install --path .
```

## Quick Start

```bash
# 1. Save your currently logged-in Antigravity account
agy-auth save --alias personal

# 2. Sign in and save a second account
agy-auth login --alias work

# 3. View all accounts with detailed quota bars & reset times
agy-auth list

# 4. Switch interactively (shows quota % right in the picker)
agy-auth switch

# 5. Switch directly by row number, alias, or email (with optional Desktop restart)
agy-auth switch 02 --restart
agy-auth switch work

# 6. Rotate to the next account in one command when hitting quota
agy-auth next --restart
```

## Commands

| Command | Alias | Description |
|---|---|---|
| `agy-auth list [--active] [--refresh] [--refresh-all] [--cached] [--force] [--json]` | `ls` | Show saved accounts with detailed color-coded quota cards |
| `agy-auth save [--alias <alias>] [--no-refresh] [--json]` | — | Save or update the currently active Antigravity session |
| `agy-auth login [--alias <alias>] [--restart] [--no-refresh]` | — | Sign in to a new account via `agy` and save it safely |
| `agy-auth switch [<query>] [--restart] [--refresh] [--json]` | `sw`, `use` | Switch accounts interactively or by row/alias/email |
| `agy-auth next [--restart] [--refresh] [--json]` | — | Rotate round-robin to the next saved account |
| `agy-auth refresh [<query>] [--all] [--force] [--json]` | — | Refresh cached quota and plan tier via `agy` |
| `agy-auth remove [<query>...] [--all] [--yes]` | `rm` | Remove accounts from `agy-auth` (leaves active session intact) |
| `agy-auth alias set <query> <alias>` / `clear <query>` | — | Assign or clear a friendly alias |
| `agy-auth status [--cached] [--json]` | — | Show active account, token state, and Desktop status |
| `agy-auth completion <bash\|zsh\|fish\|powershell>` | — | Print shell completion script |
