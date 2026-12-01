# agent-auth

A fast, secure, single-binary Rust CLI for switching accounts and viewing detailed model quotas across **Google Antigravity (`agy`)** and **OpenAI Codex (`codex`)** on **Linux** and **Windows**.

Keep all your personal, work, and team accounts logged in inside your OS native keyring, check 5-hour & weekly quotas at a glance, rotate accounts in one command when you hit a limit, and replace `codex-auth` with a single unified tool.

```text
━━ Antigravity (agy) (2 saved) ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  01  ● personal     alice@gmail.com                  Google AI Pro  [active]
      Gemini    5h ████████░░  80%  (resets in 2h 16m)  Weekly ████████░░  85%  (Dec 08 13:43)
      3P/Other  5h ██████████ 100%  (ready)             Weekly ██████████ 100%  (ready)
      Updated  just now

  02    work         alice@company.com                Google AI Ultra
      Gemini    5h ██░░░░░░░░  18%  (resets in 41m)     Weekly ██████░░░░  62%  (Dec 07 09:00)
      3P/Other  5h █████░░░░░  54%  (resets in 1h 12m)  Weekly ████████░░  80%  (Dec 07 09:00)
      Updated  14m ago

━━ Codex (codex) (2 saved) ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  01  ● main         alice@gmail.com                  Plus  [active]
      Codex     5h ███████░░░  72%  (resets in 3h 10m)  Weekly █████████░  90%  (Dec 07 18:00)
      Reset     3 credits available (next expires Jul 17)
      Updated  just now

  02    team         alice@company.com                Team (Acme Corp)
      Codex     5h ██████████ 100%  (ready)             Weekly ████████░░  82%  (Dec 06 10:00)
      Updated  just now
```

---

## Features

- **Unified multi-provider CLI**: Manage both **Antigravity (`agy` CLI + Antigravity Desktop)** and **OpenAI Codex (`codex` CLI + VS Code extension + Codex App)** from one binary.
- **Multi-call symlinks**: Symlink `agy-auth` or `codex-auth` to `agent-auth` to keep your existing muscle memory (`agy-auth next`, `codex-auth switch 02`, `codex-auth reset work`).
- **OS Keyring vault (zero plaintext backup tokens)**: Every saved account credential is stored in your operating system's native keyring (**Linux D-Bus Secret Service** via GNOME Keyring / KWallet, or **Windows Credential Manager** with automatic chunking for large blobs). Only non-sensitive metadata and cached quota snapshots live in `registry.json` (`0600`).
- **Rich, scannable quota cards**:
  - **Antigravity**: Fetches official `plan_tier` and all quota buckets (`gemini-5h`, `gemini-weekly`, `3p-5h`, `3p-weekly`, plus any future buckets) through Antigravity's documented `agy --settings` + `statusLine` JSON interface—no private endpoints, no `settings.json` edits, no leftover conversations.
  - **Codex**: Refreshes all ChatGPT-mode Codex accounts in parallel via in-process Rust HTTPS (never putting tokens on subprocess `argv`), displays `5h`, `Weekly`, `Code Review`, workspace name (`Team (Acme)`), and available reset credits—with `--cached` and `--local` (rollout JSONL) offline fallbacks.
- **Full `codex-auth` replacement**: Includes 1-command migration from `~/.codex/accounts/` (preserving existing aliases), `codex login --device-auth`, `codex reset <query> [--credit <id>]`, and `import` / `export`.
- **Safe by default**:
  - Automatically syncs refreshed access tokens back to the keyring before switching away.
  - Automatically saves unmanaged active sessions before `switch` or `login` so you never lose a login.
  - Validates `--alias` upfront and restores the previous active session if `login` is cancelled or fails to launch.
  - Opt-in graceful Antigravity Desktop restart (`--restart`) that never force-kills (`SIGKILL`) Electron and skips cleanly when Desktop is not running.

---

## Installation

### Quick Install (Prebuilt Binary, SHA-256 Verified)

**Linux (x86_64 & ARM64):**
```sh
# Install agent-auth to ~/.local/bin
curl -fsSL https://raw.githubusercontent.com/cecon123/agent-auth/main/install.sh | sh

# Or install with agy-auth & codex-auth symlinks automatically
curl -fsSL https://raw.githubusercontent.com/cecon123/agent-auth/main/install.sh | sh -s -- --symlinks
```

**Windows (PowerShell x86_64):**
```powershell
# Install agent-auth.exe to %LOCALAPPDATA%\agent-auth\bin and add to User PATH
irm https://raw.githubusercontent.com/cecon123/agent-auth/main/install.ps1 | iex

# Or install with agy-auth.exe & codex-auth.exe aliases too
$env:AGENT_AUTH_SYMLINKS="1"; irm https://raw.githubusercontent.com/cecon123/agent-auth/main/install.ps1 | iex
```

### Self-Update

Update to the latest GitHub Release anytime (SHA-256 verified):

```bash
agent-auth update --check     # Check if a newer release is available
agent-auth update             # Download, verify SHA-256, and replace binary in-place
agent-auth update --version v0.1.0 --force
```

### Install from Source (Cargo)

- Rust toolchain (`rustc` / `cargo`) — [rustup.rs](https://rustup.rs)
- **Linux**: An unlocked Secret Service daemon (GNOME Keyring or KWallet) over D-Bus.
- **Windows**: Built-in Windows Credential Manager and Windows Schannel TLS (no OpenSSL required).
- Antigravity CLI (`agy`) and/or Codex CLI (`codex`) installed in `PATH` for login and quota probing.

```bash
# Install directly from GitHub
cargo install --git https://github.com/cecon123/agent-auth

# Or clone and install locally
git clone https://github.com/cecon123/agent-auth.git
cd agent-auth
cargo install --path .
```

### Optional: Drop-in Symlinks (`agy-auth` & `codex-auth`)

`agent-auth` inspects `argv[0]`. Invoking it as `agy-auth` scopes commands directly to Antigravity; invoking it as `codex-auth` scopes directly to Codex.

**Linux (Bash/Zsh/Fish):**
```bash
ln -sf "$(which agent-auth)" ~/.local/bin/agy-auth
ln -sf "$(which agent-auth)" ~/.local/bin/codex-auth
```

**Windows (PowerShell):**
```powershell
$bin = (Get-Command agent-auth).Source
$dir = Split-Path $bin
New-Item -ItemType SymbolicLink -Path "$dir\agy-auth.exe" -Target $bin -Force
New-Item -ItemType SymbolicLink -Path "$dir\codex-auth.exe" -Target $bin -Force
```

---

## Quick Start

### Antigravity (`agy`)

```bash
# 1. Save your currently logged-in Antigravity account
agent-auth agy save --alias personal

# 2. Sign in to another account (auto-saves current session; rolls back on Ctrl+C)
agent-auth agy login --alias work

# 3. View accounts & detailed quota cards
agent-auth agy list

# 4. Pick interactively (with inline quota % per account)
agent-auth agy switch

# 5. Switch directly by row number, alias, or email (+ restart Desktop if running)
agent-auth agy switch work --restart
agent-auth agy next --restart
```

### OpenAI Codex (`codex`) — Including Migration from `codex-auth`

```bash
# 1. Migrate all existing accounts & aliases from ~/.codex/accounts/ in one command
agent-auth codex import

# Or save your currently active ~/.codex/auth.json
agent-auth codex save --alias main

# 2. Add another account (browser or device-auth flow)
agent-auth codex login --alias team
agent-auth codex login --device-auth --alias alt

# 3. View all Codex accounts with parallel live quota & reset credits
agent-auth codex list

# 4. Switch interactively, directly, or rotate round-robin
agent-auth codex switch
agent-auth codex switch 02
agent-auth codex next

# 5. Redeem the soonest-expiring rate-limit reset credit
agent-auth codex reset work
agent-auth codex reset work --credit <credit-id>
```

### Unified Dashboard (Both Providers Together)

```bash
agent-auth list              # Full quota cards for both Antigravity and Codex
agent-auth list --cached     # Instant offline view (<10ms)
agent-auth status            # Active session & quota for both providers
agent-auth refresh --all     # Refresh quotas across both providers
```

---

## Command Reference

### Top-Level Commands

| Command | Alias | Description |
|---|---|---|
| `agent-auth list [--active] [--refresh] [--refresh-all] [--cached] [--local] [--force] [--json]` | `ls` | Unified view of all Antigravity and Codex accounts with quota cards |
| `agent-auth status [--cached] [--local] [--json]` | — | Show active account, token state, quota, and Desktop status for both providers |
| `agent-auth refresh [--all] [--local] [--force] [--json]` | — | Refresh quotas across both providers |
| `agent-auth agy <subcommand>` | `a` | Antigravity account management |
| `agent-auth codex <subcommand>` | `c` | OpenAI Codex account management |
| `agent-auth update [--check] [--version <tag>] [--force] [--json]` | — | Check for or install the latest release from GitHub Releases (SHA-256 verified) |
| `agent-auth completion <bash\|zsh\|fish\|powershell>` | — | Print shell completion script to stdout |

### Antigravity Subcommands (`agent-auth agy ...` or `agy-auth ...`)

| Command | Alias | Description |
|---|---|---|
| `list [--active] [--refresh] [--refresh-all] [--cached] [--force] [--json]` | `ls` | List saved Antigravity accounts (auto-refreshes active account if stale >60s) |
| `save [--alias <alias>] [--no-refresh] [--json]` | — | Save/update the currently active Antigravity session |
| `login [--alias <alias>] [--restart] [--no-refresh]` | — | Sign in to a new account via `agy` (auto-saves & restores previous session on cancel) |
| `switch [<query>] [--restart] [--refresh] [--json]` | `sw`, `use` | Switch active Antigravity account (interactive picker when `<query>` omitted) |
| `next [--restart] [--refresh] [--json]` | — | Round-robin rotate to the next saved account |
| `refresh [<query>] [--all] [--force] [--json]` | — | Refresh cached quota via official `agy --settings` probe (`--force` allows inactive swap while Desktop is open) |
| `remove [<query>...] [--all] [--yes]` | `rm` | Remove account(s) from `agent-auth` (leaves active session intact) |
| `alias set <query> <alias>` / `clear <query>` | — | Assign or clear a friendly alias |
| `status [--cached] [--json]` | — | Show active Antigravity account, token state, quota, and Desktop status |
| `import <path> [--alias <alias>] [--json]` | — | Import Antigravity bundle or raw credential JSON file(s) into the keyring |
| `export [<dir>] [--json]` | — | Export saved profiles to `<dir>` (default `./agent-auth-export/agy`, mode `0600`) |

### Codex Subcommands (`agent-auth codex ...` or `codex-auth ...`)

| Command | Alias | Description |
|---|---|---|
| `list [--active] [--refresh] [--refresh-all] [--cached] [--local] [--json]` | `ls` | List saved Codex accounts (refreshes stale ChatGPT accounts in parallel; `--local` reads rollout files) |
| `save [--alias <alias>] [--no-refresh] [--json]` | — | Save/update the currently active `~/.codex/auth.json` session |
| `login [--alias <alias>] [--device-auth] [--no-refresh]` | — | Run `codex login` and save the new account (restores previous `auth.json` on cancel) |
| `switch [<query>] [--refresh] [--json]` | `sw`, `use` | Switch active `~/.codex/auth.json` (interactive picker when `<query>` omitted) |
| `next [--refresh] [--json]` | — | Round-robin rotate to the next saved Codex account |
| `refresh [<query>] [--all] [--local] [--json]` | — | Refresh Codex quotas via ChatGPT usage API or `--local` rollout JSONL |
| `remove [<query>...] [--all] [--yes]` | `rm` | Remove account(s) from `agent-auth` (leaves active `auth.json` intact) |
| `alias set <query> <alias>` / `clear <query>` | — | Assign or clear a friendly alias |
| `status [--cached] [--local] [--json]` | — | Show active Codex session, token state, and quota |
| `import [<path>] [--alias <alias>] [--no-refresh] [--json]` | — | Import Codex auth file(s) into keyring (defaults to `~/.codex/accounts/`, migrating `codex-auth` aliases) |
| `export [<dir>] [--json]` | — | Export standard `*.auth.json` files to `<dir>` (default `./agent-auth-export/codex`, mode `0600`) |
| `reset <query> [--credit <id>] [--json]` | — | Redeem soonest-expiring (or named) Codex rate-limit reset credit |

### Selector Rules (`<query>`)

Selectors resolve in deterministic priority order:
1. **1-based row number** (`1`, `01`, `2`, `02`, ...) matching `list` output.
2. **Exact alias** (case-insensitive).
3. **Exact email** (case-insensitive).
4. **Unique substring** on alias or email (case-insensitive). Ambiguous queries print matching candidates and exit non-zero.

Aliases must be 1–32 characters (`[a-zA-Z0-9._-]`), cannot start with `.`, cannot be purely numeric, and must be unique within a provider.

---

## Shell Completion

**Bash:**
```bash
mkdir -p ~/.local/share/bash-completion/completions
agent-auth completion bash > ~/.local/share/bash-completion/completions/agent-auth
```

**Zsh:**
```zsh
mkdir -p ~/.zsh/completions
agent-auth completion zsh > ~/.zsh/completions/_agent-auth
# Ensure ~/.zsh/completions is in $fpath before compinit
```

**Fish:**
```fish
mkdir -p ~/.config/fish/completions
agent-auth completion fish > ~/.config/fish/completions/agent-auth.fish
```

**PowerShell:**
```powershell
agent-auth completion powershell >> $PROFILE
```

---

## How It Works & Security

| Component | Linux | Windows |
|---|---|---|
| Saved profile vault | OS Keyring (`service = "agent-auth"`, D-Bus DH encrypted) | Windows Credential Manager (`agent-auth:<provider>::<id>`, auto-chunked >2048B) |
| Metadata & quota cache | `${XDG_CONFIG_HOME:-~/.config}/agent-auth/registry.json` (`0600`) | `%APPDATA%\agent-auth\registry.json` |
| Antigravity active slot | OS Keyring (`service = "gemini"`, `username = "antigravity"`) + `credential-user-scope` | Windows Credential Manager (`gemini:antigravity`) + `%APPDATA%\antigravity\credential-user-scope` |
| Codex active slot | `${CODEX_HOME:-~/.codex}/auth.json` (`0600`) | `%CODEX_HOME%\auth.json` or `%USERPROFILE%\.codex\auth.json` |

- **No secret leakage**: Access tokens, refresh tokens, ID tokens, and raw credentials are never written to `registry.json`, `--json` output, logs, or `Debug` representations.
- **Lossless credential storage**: Raw Antigravity and Codex JSON payloads are preserved verbatim so unknown or future fields are never dropped.
- **No tokens on CLI args**: Codex API requests use in-process Rust HTTPS (`ureq` with `rustls` on Linux and Windows Schannel on Windows) and honor standard proxy environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`).
- **Codex API disclaimer**: Just like `codex-auth`, live Codex usage refresh and `codex reset` call ChatGPT's backend endpoints (`chatgpt.com/backend-api/wham/*`) using your saved account's access token. Pass `--cached` or `--local` (`--skip-api`) if you prefer zero outbound Codex network requests. Antigravity quota refresh never calls private endpoints directly—it reads only `agy`'s documented `statusLine` JSON output.

---

## Development & Testing

All automated tests run strictly against in-memory keyring fakes, mock HTTP/prober backends, and temporary directories—they never touch your live OS keyring, `~/.codex/auth.json`, or running Desktop apps.

```bash
# Run full unit & integration test suite
cargo test

# Lint with clippy
cargo clippy --all-targets -- -D warnings

# Cross-check Windows target from Linux
cargo check --target x86_64-pc-windows-gnu --all-targets

# Build optimized release binary
cargo build --release
```
