# `agent-auth` Design Specification

Date: 2026-12-01
Status: Draft (awaiting approval)
Supersedes: `2026-12-01-agy-auth-design.md`

## 1. Intent & Why

Developers working heavily with both **Antigravity (`agy`)** and **OpenAI Codex (`codex`)** frequently exhaust 5-hour and weekly quotas across multiple personal/work/team accounts. Managing two separate account switchers (`agy-auth` + `codex-auth`) fragments workflows and leaves Codex backup tokens sitting as plaintext files on disk.

`agent-auth` is a single, fast, secure Rust CLI for **Linux** and **Windows** that manages multiple accounts for both **Antigravity (`agy`)** and **Codex (`codex`)** (and is architected cleanly around a provider abstraction for future agents), storing every saved backup credential inside the OS native keyring, rendering rich color-coded quota cards, and acting as a full drop-in replacement for `codex-auth` (including `import`, `export`, `--device-auth`, and `reset` credit redemption).

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **One binary, two providers (`agy` + `codex`), plus multi-call symlinks**:
  - Top-level unified overview (`agent-auth list`, `agent-auth status`, `agent-auth refresh`, `agent-auth completion`).
  - Concise provider namespaces (`agent-auth agy <cmd>`, `agent-auth codex <cmd>`).
  - Multi-call `argv[0]` detection: invoking a symlink named `agy-auth` (`agy-auth.exe`) scopes directly to `agy`; invoking `codex-auth` (`codex-auth.exe`) scopes directly to `codex`.
- **Zero plaintext backup tokens on disk (by default)**:
  - Both `agy` and `codex` saved profiles live inside the OS native keyring under `service = "agent-auth"` (`username = "agy::<id>"` and `username = "codex::<id>"`).
  - Only `export` writes plaintext credential files on disk, strictly on explicit user command, with mode `0600` on Unix and a clear security notice.
- **Full `codex-auth` replacement**:
  - Seamless 1-command migration from `~/.codex/accounts/` (`agent-auth codex import`), preserving existing aliases.
  - Supports `login --device-auth`, `import` (file or directory), `export` (standard format re-importable by `agent-auth` or `codex-auth`), `reset <query> [--credit <id>]` (redeems soonest-expiring Codex rate-limit reset credit), live parallel Codex quota refresh (`wham/usage` + `wham/rate-limit-reset-credits` + `accounts`), and offline `--cached` / `--local` rollout fallback.
- **Full Antigravity (`agy`) support (Linux + Windows)**:
  - Preserves all verified `agy-auth` behavior: exact Linux D-Bus Secret Service (`gemini`/`antigravity`) and Windows Credential Manager (`gemini:antigravity`) active slots, `credential-user-scope`, official `agy --settings` + `statusLine` PTY quota probe, and opt-in graceful Desktop `--restart`.
- **Rich, unified quota cards & interactive picker**:
  - Color-coded 5h + Weekly progress bars, reset countdowns, `(ready)` / `(reset elapsed)` handling, Codex reset-credit badge, and inline quota percentages inside the interactive `switch` picker.
- **Session safety**:
  - Auto-syncs refreshed tokens before switching away; auto-saves unmanaged active sessions; validates `--alias` upfront before `login`; rolls back previous active session on `login` cancel.

### Non-Goals
- **No `codex-auth app` experimental wrapper / `codext` fork injection** *(our call)*: Codex App and VS Code extension pick up `~/.codex/auth.json` after restart; injecting an unofficial wrapper binary is fragile and marked unstable even in `codex-auth`.
- **No live TUI polling loop (`--live` interactive dashboard)** in v1 *(our call)*: fast one-shot `list` / `refresh` keeps the binary simple and minimal; easy to add later if needed.
- **No macOS support in v1** *(our call)*: v1 targets Linux and Windows (where keyring and process behaviors are implemented and tested).
- **No CLIProxyAPI (`--cpa`) conversion format** in v1 *(our call)*: standard `import`/`export` handles both single files and `~/.codex/accounts/` directories cleanly.

### Anti-Goals
- Printing, logging, or writing `access_token`, `refresh_token`, `id_token`, or raw credential JSON to stdout, stderr, `--json`, `Debug`, or `registry.json`.
- Silently losing an active `agy` or `codex` session on `switch` or cancelled `login`.
- Passing bearer tokens on subprocess command-line arguments (Codex API calls use in-process pure-Rust HTTPS via `ureq` + `rustls`, never exposing tokens in `/proc/<pid>/cmdline`).

## 3. Approaches Considered

1. **Unified Provider Architecture + OS Keyring Vault for Both Providers (Selected)**
   - Stores all saved `agy` and `codex` profiles inside the OS Keyring (`service = "agent-auth"`), with one shared metadata/quota registry (`agent-auth/registry.json`), and a 1-command `codex import` migration from `~/.codex/accounts/`.
   - **Why selected**: Highest security (zero backup tokens left in plaintext on disk), clean provider extensibility, fast native Rust execution with zero external `curl` dependency, and cleanly retires `codex-auth`.
   - **Trade-off**: Cannot run `codex-auth` and `agent-auth` concurrently on the same `~/.codex/accounts/` directory (intended since `agent-auth` replaces `codex-auth`).
2. **Keep Plaintext `~/.codex/accounts/` for Codex + Keyring for Antigravity**
   - Rejected because it leaves backup Codex refresh tokens in plaintext on disk and couples `agent-auth` to `codex-auth`'s internal registry schema.

## 4. Provider Details & Active Storage

### 4.1 Antigravity (`agy`)
- **Active slot**:
  - Linux: D-Bus Secret Service default collection, exact attributes `service = "gemini"`, `username = "antigravity"`, `text/plain`, label `"Password for 'antigravity' on 'gemini'"`.
  - Windows: Credential Manager `CRED_TYPE_GENERIC`, `TargetName = "gemini:antigravity"` (verbatim, never chunked, max 2560 bytes).
  - User scope file: `${XDG_CONFIG_HOME:-$HOME/.config}/antigravity/credential-user-scope` (Windows: `%APPDATA%\antigravity\credential-user-scope`), mode `0600`.
- **Account ID**: `<email_lower>::<auth_method_lower>` (fallback `anon-<sha256[..12]>`).
- **Quota**: Official `agy --settings '{"statusLine": ...}'` + hidden `_capture` subcommand via `portable-pty`.
- **Desktop restart (`--restart`)**: Opt-in graceful close + detached relaunch if Antigravity Desktop is running (Linux `SingletonLock`/`/proc`/`SIGTERM`; Windows `tasklist /V` window-PID filtering + `taskkill /PID`).

### 4.2 OpenAI Codex (`codex`)
- **Active slot**:
  - `${CODEX_HOME:-$HOME/.codex}/auth.json` (Windows: `%CODEX_HOME%\auth.json` or `%USERPROFILE%\.codex\auth.json`), atomic write, Unix mode `0600`.
  - Lossless raw UTF-8 JSON preservation (all fields including `oauth_provenance`, `login_owner_id`, `last_refresh`, `OPENAI_API_KEY`, etc. preserved verbatim).
- **Metadata extraction (100% offline)**:
  - Decodes JWT payload of `tokens.id_token` (base64url, no network/signature needed) to read:
    - `email`
    - `https://api.openai.com/auth.chatgpt_user_id` (or `user_id`)
    - `https://api.openai.com/auth.chatgpt_account_id` (fallback: `tokens.account_id`)
    - `https://api.openai.com/auth.chatgpt_plan_type` (`free`, `plus`, `pro`, `team`, `business`, `enterprise`)
  - Decodes JWT payload of `tokens.access_token` for `exp` (`TokenStatus`: `valid` / `refreshable` / `expired` / `unknown`).
  - Supports API-key mode (`auth_mode == "apikey"` or non-empty `OPENAI_API_KEY` without ChatGPT tokens), marking quota as N/A.
- **Account ID**:
  - `<chatgpt_user_id>::<chatgpt_account_id>` when both present (matches `codex-auth`'s multi-workspace key so the same email with Personal + Team accounts stays distinct).
  - Fallback: `<email_lower>::<account_id>` or `anon-<sha256[..12]>`.
- **Login**:
  - Runs `codex login` (or `codex login --device-auth` when `--device-auth` is passed) after auto-saving current `auth.json` and temporarily clearing it; rolls back `auth.json` if cancelled.
- **Quota Refresh**:
  - **No in-process OpenAI OAuth token refresh** *(our call — matches `codex-auth`)*: `agent-auth` never rotates OpenAI refresh tokens itself. If an idle saved account's `access_token` is expired (or returns HTTP 401), `agent-auth` reports a non-fatal warning (`token expired — switch to it and run codex to refresh`) and retains its last cached quota.
  - **API mode (default when stale > 60s or `--refresh`/`--refresh-all`)**: Pure-Rust HTTPS via `ureq` (`rustls`, honoring `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`, 8s timeout, parallel across all ChatGPT-mode Codex accounts without swapping `auth.json`):
    - Common headers on all requests: `Authorization: Bearer <tokens.access_token>`, `ChatGPT-Account-Id: <chatgpt_account_id>`, `User-Agent: agent-auth/<version>`, `Accept: application/json`.
    - `GET https://chatgpt.com/backend-api/wham/usage`
      - Response fields: `plan_type: Option<String>`, `rate_limit.{ primary_window, secondary_window }` where each window has `{ used_percent: f64 (0..100), limit_window_seconds: i64, reset_after_seconds: i64, reset_at: i64 (Unix seconds) }`, optional `code_review_rate_limit.primary_window`, and `rate_limit_reset_credits.available_count: i64`.
      - Mapped into unified `QuotaBucket`: `remaining_fraction = ((100.0 - used_percent).clamp(0.0, 100.0)) / 100.0`, `reset_time = DateTime::from_timestamp(reset_at, 0)`, `reset_in_seconds = reset_after_seconds`, under keys `"codex-5h"`, `"codex-weekly"`, and optional `"codex-review"`.
    - `GET https://chatgpt.com/backend-api/wham/rate-limit-reset-credits`
      - Response fields: `{ available_count: Option<i64>, credits: [{ id: String, status: String, expires_at: Option<DateTime<Utc>> (RFC3339), title: Option<String> }] }`. Non-fatal if empty/failed.
    - `GET https://chatgpt.com/backend-api/accounts`
      - Response fields: `{ items: [{ id: String, name: Option<String> }] }`. Matches `item.id == chatgpt_account_id` to populate `account_name` (e.g., `Team (Acme)`). Non-fatal if failed.
  - **Default refresh scope on `list`** *(our call)*: Because Codex API refresh runs in parallel without touching `auth.json`, plain `agent-auth list` / `agent-auth codex list` refreshes **all** stale (>60s) ChatGPT-mode Codex accounts automatically (while Antigravity continues refreshing only the active stale account unless `--refresh-all` is passed).
  - **Local fallback (`--local`)**: Scans newest-first across `${CODEX_HOME:-~/.codex}/sessions/**/rollout-*.jsonl` for `type == "event_msg"` with `payload.type == "token_count"` and non-null `payload.rate_limits.primary` (`{ used_percent, resets_at, window_minutes }`, plus `secondary` and `plan_type`), attributing the latest found snapshot to the currently active Codex account (zero network calls; rollout files have no account ID, same caveat as `codex-auth --skip-api`).
  - **Cached mode (`--cached`)**: Reads `registry.json` immediately (<10ms, zero network calls).
- **Reset Credits (`agent-auth codex reset <query> [--credit <id>] [--json]`)**:
  - Resolves `<query>` strictly to a single ChatGPT-authenticated Codex account (never opens interactive picker on ambiguity; API-key accounts fail with clear error).
  - *(Our call)* If stored `reset_credits.cards` is empty or older than 60s, live-fetches `GET /backend-api/wham/rate-limit-reset-credits` first so `reset` works immediately without requiring a prior `list`.
  - Picks the earliest-expiring card with `status == "available"` (undated available cards used only if no dated card exists), or the exact `--credit <id>`.
  - Sends `POST https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume` (`Content-Type: application/json`) with body `{"redeem_request_id": "<uuid-v4>", "credit_id": "<id>"}`.
  - Response `{ "code": "reset" | "already_redeemed" | "nothing_to_reset" | "no_credit" }`: `"reset"` and `"already_redeemed"` exit 0 (best-effort refreshes usage & credit list in `registry.json` and prints remaining count + next expiry); `"nothing_to_reset"` / `"no_credit"` / missing credit / HTTP error exit non-zero.
- **Import & Export Interoperability**:
  - `agent-auth codex import [<path>] [--alias <alias>] [--no-refresh]`:
    - When `<path>` is omitted, defaults to `${CODEX_HOME:-~/.codex}/accounts/`. Reads `registry.json` if present (`accounts[].{ chatgpt_user_id, chatgpt_account_id, email, alias }`) to preserve existing aliases, then scans direct child `*.json` auth files (skipping `registry.json`).
    - When `<path>` is a file, imports that single auth JSON (accepting `--alias`, erroring on alias conflict).
    - When `<path>` is a directory, scans direct child `*.json` files non-recursively (ignores `--alias`; on duplicate `account_id`, updates credential in-place preserving existing alias; on colliding alias from `registry.json`, imports the account without alias and prints a warning).
  - `agent-auth agy import <path> [--alias <alias>] [--no-refresh]`:
    - Accepts both `StoredBundle` JSON (`{ version: 1, credential_raw, user_scope }`) and raw Antigravity credential JSON (single file or directory of `*.json`).
  - `agent-auth <codex|agy> export [<dir>]`:
    - Default `<dir>`: `./agent-auth-export/<provider>`.
    - `codex` writes `<sanitized-alias-or-email>.auth.json` containing the verbatim raw Codex `auth.json` (100% re-importable by both `agent-auth codex import` and `codex-auth import`).
    - `agy` writes `<sanitized-alias-or-email>.agy.json` containing the lossless `StoredBundle` JSON (preserving `credential-user-scope`).
    - Files written with Unix mode `0600` (dir `0700`) and prints an explicit security notice that exported files contain plaintext tokens.
- **`--json` Contract** *(our call)*: All providers share `agent-auth`'s unified, secret-free `snake_case` JSON schema rather than maintaining a separate legacy `codex-auth` JSON format.

## 5. Unified Storage & Registry Schema

- **Keyring service**: `"agent-auth"`
  - Antigravity profiles: `username = "agy::<account_id>"` (chunked safely on Windows if >2048 bytes).
  - Codex profiles: `username = "codex::<account_id>"` (Codex `auth.json` is ~4.5KB, so Windows Credential Manager automatically uses the verified chunked write/read plan!).
- **Registry path**: `${XDG_CONFIG_HOME:-$HOME/.config}/agent-auth/registry.json` (Windows: `%APPDATA%\agent-auth\registry.json`), atomic `0600`:
  ```json
  {
    "version": 2,
    "agy": [ /* ordered Vec<AccountRecord> */ ],
    "codex": [ /* ordered Vec<AccountRecord> */ ]
  }
  ```
- **`AccountRecord`** (shared across both providers; zero secrets):
  - `id`, `email`, `alias`, `auth_method`, `plan_tier`, `account_name` (optional workspace name for Codex Team), `quota: Option<QuotaSnapshot>`, `saved_at`, `last_used_at`.
- **`QuotaSnapshot`** (shared):
  - `fetched_at`, `buckets: BTreeMap<String, QuotaBucket>`, `reset_credits: Option<ResetCreditsSummary>` (for Codex).
- **Backward migration for `agy-auth`**: If `agent-auth/registry.json` does not exist yet on first run, check if legacy `agy-auth/registry.json` exists and offer/perform transparent read or note migration via `agy-auth` -> `agent-auth agy save`. *(Our call: clean fresh `agent-auth` namespace since `agy-auth` hasn't been released/used yet; no legacy migration clutter.)*

## 6. CLI Command Specification

Binary name: `agent-auth`
Multi-call symlinks:
- `agy-auth <args...>` behaves identically to `agent-auth agy <args...>`
- `codex-auth <args...>` behaves identically to `agent-auth codex <args...>`

### 6.1 Top-Level Commands
| Command | Alias | Description |
|---|---|---|
| `agent-auth list [--active] [--refresh] [--refresh-all] [--cached] [--local] [--force] [--json]` | `ls` | Unified dashboard showing **both** Antigravity and Codex accounts with detailed quota cards |
| `agent-auth status [--cached] [--local] [--json]` | — | Unified status of active `agy` + `codex` accounts, quotas, and Desktop state |
| `agent-auth refresh [--all] [--force] [--json]` | — | Refresh quota across both providers |
| `agent-auth agy <subcommand>` | `a` | Antigravity account management |
| `agent-auth codex <subcommand>` | `c` | Codex account management |
| `agent-auth completion <bash\|zsh\|fish\|powershell>` | — | Print shell completion script |

### 6.2 Provider Subcommands (`agent-auth <agy|codex> ...`)
| Command | Alias | `agy` | `codex` | Description |
|---|---|---|---|---|
| `list [--active] [--refresh] [--refresh-all] [--cached] [--local] [--force] [--json]` | `ls` | Yes | Yes | List accounts for that provider with full quota cards |
| `save [--alias <alias>] [--no-refresh] [--json]` | — | Yes | Yes | Save/update currently active account into keyring |
| `login [--alias <alias>] [--restart] [--device-auth] [--no-refresh]` | — | Yes (`--restart`) | Yes (`--device-auth`) | Safely sign in to a new account and save it (rollback on cancel) |
| `switch [<query>] [--restart] [--refresh] [--json]` | `sw`, `use` | Yes (`--restart`) | Yes | Switch active account (interactive picker with quota summary if `<query>` omitted) |
| `next [--restart] [--refresh] [--json]` | — | Yes (`--restart`) | Yes | One-command round-robin switch to next saved account |
| `refresh [<query>] [--all] [--local] [--force] [--json]` | — | Yes | Yes | Refresh quota for active, selected, or all accounts |
| `remove [<query>...] [--all] [--yes]` | `rm` | Yes | Yes | Remove saved account(s) from keyring & registry |
| `alias set <query> <alias>` / `clear <query>` | — | Yes | Yes | Set or clear friendly alias |
| `status [--cached] [--local] [--json]` | — | Yes | Yes | Show active account & quota for that provider |
| `import [<path>] [--alias <alias>] [--no-refresh]` | — | Yes (`<path>` required) | Yes (defaults to `~/.codex/accounts/`) | Import single auth JSON or directory of auth JSONs into OS Keyring (reads `codex-auth` `registry.json` aliases when importing `~/.codex/accounts/`) |
| `export [<dir>]` | — | Yes | Yes | Export stored credentials from OS Keyring to `<dir>` (`0600` on Unix; warns plaintext tokens written) |
| `reset <query> [--credit <id>] [--json]` | — | No | Yes | Redeem soonest-expiring (or named) Codex rate-limit reset credit |

### 6.3 Unified Visual Output (`agent-auth list`)
```text
━━ Antigravity (agy) — 2 saved ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  01  ● personal   alice@gmail.com                  Google AI Pro   [active]
      Gemini    5h ████████░░  80%  (resets in 2h 16m)  Weekly ████████░░  85%  (Dec 08 13:43)
      3P/Other  5h ██████████ 100%  (ready)             Weekly ██████████ 100%  (ready)
      Updated   just now

━━ Codex (codex) — 3 saved ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

  01  ● main       alice@gmail.com                  Plus            [active]
      Codex     5h ███████░░░  72%  (resets in 3h 10m)  Weekly █████████░  90%  (Dec 07 18:00)
      Reset     3 credits available (next expires Jul 17)
      Updated   just now

  02    team       alice@company.com                Team (Acme)
      Codex     5h ██████████ 100%  (ready)             Weekly ████████░░  82%  (Dec 06 10:00)
      Updated   just now
```

## 7. Security & Testing Isolation
- **Zero tokens on process argv**: Codex HTTP requests use in-process `ureq` (`rustls`), never `curl -H "Authorization: ..."`.
- **Export safety**: `export` writes files with Unix `0600` (and directory `0700`), skips overwriting unless clean or overwrites by deterministic sanitized filename `<alias-or-email>.auth.json`, and prints an explicit warning that exported files contain plaintext credentials.
- **Test isolation**: Codex HTTP client is abstracted behind a `CodexApi` trait (`MockCodexApi` in tests); filesystem paths (`CODEX_HOME`, config root) and `SecretStore` are injected so `cargo test` NEVER touches `~/.codex/auth.json`, `~/.codex/accounts/`, live OS keyring, live Antigravity Desktop, or the internet.

## 8. Repository & GitHub Delivery
- Rename package/binary in `Cargo.toml` to `agent-auth` (keeping clean git history in the current repo).
- Write a complete `README.md` covering both Antigravity & Codex, installation on Linux & Windows, multi-call symlinks (`agy-auth` / `codex-auth`), migrating from `codex-auth`, full command reference, shell completions, and security notes.
- Create public GitHub repository `cecon123/agent-auth` via `gh repo create` and push `main`.
