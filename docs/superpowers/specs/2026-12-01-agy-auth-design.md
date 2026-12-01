# `agy-auth` Design Specification

Date: 2026-12-01
Status: Draft (awaiting approval)

## 1. Intent & Why

Heavy Antigravity users frequently exhaust token/quota limits on a single account and need to switch between multiple Google/Antigravity accounts across both `agy` CLI and Antigravity Desktop. Today, switching requires running `/logout` and going through the browser OAuth flow every time.

`agy-auth` is a fast, secure, single-binary Rust CLI that stores multiple already-authenticated Antigravity accounts in the operating system's native keyring and switches between them in milliseconds for both `agy` CLI and Antigravity Desktop. Its subcommand ergonomics are modeled after [`loongphy/codex-auth`](https://github.com/loongphy/codex-auth).

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **Zero plaintext secrets on disk**: Every saved account credential is stored in the OS native keyring (`service = "agy-auth"`), never in plaintext files.
- **Unified CLI + Desktop switching**: Swaps the shared Antigravity keyring entry and user-scope file so both `agy` CLI and Antigravity Desktop use the selected account.
- **Zero manual email typing**: Automatically parses `id_token_email` and `auth_method` from Antigravity's keyring JSON payload.
- **Rich, scannable quota display in `list` & `switch`**: Uses Antigravity's official `agy --settings` + `statusLine` JSON schema (zero undocumented APIs, zero network code in `agy-auth`) to capture and display `plan_tier` and full per-bucket quota details (Gemini 5h / Weekly, 3P/Claude/GPT 5h / Weekly, remaining %, color-coded progress bars, and reset times) in a clean card layout.
- **`codex-auth`-style UX**: Clean, intuitive commands (`list`, `login`, `save`, `switch`, `next`, `refresh`, `remove`, `alias`, `status`, `completion`), interactive picker with inline quota summary when `<query>` is omitted, direct selection by row number (`1`/`01`), alias, or email, plus `--json` output for scripting.
- **Token freshness & session safety**:
  - Automatically syncs refreshed tokens back from the active keyring slot into the stored profile before switching away.
  - Never loses an unsaved active session (auto-saves before overwriting; rolls back if `login` is cancelled).
- **Opt-in Desktop restart**: Detects if Antigravity Desktop is running; restarts it cleanly only when `--restart` is passed, otherwise prints a 1-line reminder.

### Non-Goals
- **No undocumented private quota API calls**: `agy-auth` never sends OAuth tokens directly to private Google endpoints. All quota data comes exclusively from `agy`'s documented `statusLine` JSON output via ephemeral `agy --settings`.
- **No plaintext token import/export files in v1**: Keeping credentials strictly inside the OS keyring avoids leaking refresh tokens to disk.
- **No macOS / Windows support in v1** *(our call)*: v1 targets Linux (where Antigravity's Secret Service schema, `credential-user-scope` path, and Electron process layout are verified). Storage/process traits keep the codebase cleanly extensible if macOS/Windows support is added later.
- **No concurrent multi-account sandboxing**: Only one account is active system-wide at a time (shared `~/.gemini/` skills, rules, MCP configs, and conversations stay intact).
- **No custom OAuth client implementation**: Account login always delegates to the official `agy` binary.

### Anti-Goals (Failure Conditions)
- Printing, logging, or writing raw tokens (`access_token`, `refresh_token`, or raw keyring payload) to stdout, stderr, `--json` output, or `registry.json`.
- Losing the user's current active session if they abort `agy-auth login` with `Ctrl+C` or switch while an unsaved account is active.
- Force-killing Antigravity Desktop without explicit `--restart` intent.
- Modifying or stripping unknown fields from Antigravity's credential JSON payload when saving/restoring.

## 3. Approaches Considered

1. **Keyring-native Profile Switcher (Selected)**
   - Stores each saved account's credential bundle directly in the OS keyring (`service = "agy-auth"`, `username = "<account-id>"`) and stores only non-sensitive metadata in `~/.config/agy-auth/registry.json`.
   - **Why selected**: Instant switching (<50ms), zero extra master password prompts (reuses the unlocked desktop keyring), zero plaintext tokens on disk, minimal Rust footprint, works seamlessly for both `agy` CLI and Antigravity Desktop.
   - **Trade-off**: One active account system-wide at a time; an already-open Antigravity Desktop instance must restart to pick up the switched account.
2. **Master-password Encrypted Local Vault File**
   - Stores profiles in an Argon2 + AES-GCM encrypted file on disk.
   - **Why not selected**: Requires entering a passphrase on every switch (hurts speed and convenience) and adds cryptographic maintenance surface.
3. **Isolated Per-Account Environments (`HOME` / XDG / nested D-Bus)**
   - Runs each account in separate config and keyring namespaces to allow simultaneous sessions.
   - **Why not selected**: Fragments shared `~/.gemini/` skills, rules, MCP servers, plugins, and conversation history; fragile D-Bus lifecycle management.

## 4. Antigravity Credential Format (Verified on Host — Linux)

Both `agy` CLI and Antigravity Desktop share a unified local authentication layer on Linux:

1. **D-Bus Secret Service Entry (Exact Schema)**
   - Collection: default login collection (`/org/freedesktop/secrets/collection/login`, i.e., default collection via `org.freedesktop.secrets`).
   - Exact attributes:
     - `service` = `"gemini"`
     - `username` = `"antigravity"`
     - `xdg:content-type` = `"text/plain"` (MIME content type of the secret)
     - **Important**: No extra attributes such as `target` or custom `xdg:schema` are set by Antigravity (matches Go's `zalando/go-keyring` / `secret-tool lookup service gemini username antigravity`). When writing back to the active slot, `agy-auth` MUST use these exact attributes (`service = "gemini"`, `username = "antigravity"`, `text/plain`, label `"Password for 'antigravity' on 'gemini'"`) via a direct Secret Service client (e.g. `secret-service` / `oo7`) rather than a high-level wrapper that injects mismatched attributes.
   - Payload: UTF-8 JSON object with observed schema:
     ```json
     {
       "token": {
         "access_token": "<string>",
         "token_type": "<string>",
         "refresh_token": "<string>",
         "expiry": "<RFC3339 timestamp>",
         "expires_in": 3599
       },
       "auth_method": "<string>",
       "id_token_email": "<email>",
       "writer_id": "<string>"
     }
     ```
   - **Lossless rule**: `agy-auth` MUST store and restore the exact raw UTF-8 string verbatim. JSON parsing is read-only for metadata extraction (`id_token_email`, `auth_method`, `token.expiry`, presence of `token.refresh_token`) so any future or unknown fields remain untouched.
2. **User Scope File**
   - Path: `${XDG_CONFIG_HOME:-$HOME/.config}/antigravity/credential-user-scope` (Unix mode `0600`; matches Go's `os.UserConfigDir()` on Linux).
   - Treated as an opaque optional UTF-8/byte payload snapshotted and restored alongside the keyring entry. If absent in a saved profile, remove the file on switch if present; if present, write atomically with mode `0600`.

## 5. Storage & Data Model

### 5.1 OS Keyring Storage (`service = "agy-auth"`)
Each saved account has one keyring entry with `username = "<account_id>"`, storing a JSON envelope:
```json
{
  "version": 1,
  "credential_raw": "<verbatim string from gemini/antigravity>",
  "user_scope": "<optional verbatim string from credential-user-scope>"
}
```
*(Builder note: if `credential-user-scope` ever contains non-UTF-8 bytes, base64-encode or store losslessly; on host it is plain ASCII alphanumeric/dash.)*

### 5.2 Account Identity (`account_id`)
- Derived deterministically so re-saving or auto-syncing the same account updates it in place rather than creating duplicates:
  - Normal case (`id_token_email` present): `<email_lower>` if `auth_method` is absent or standard, or `<email_lower>::<auth_method_lower>` when differentiating auth methods for the same email. *(Proposal/Our call: always key by `<email_lower>::<auth_method_lower>` internally, or `<email_lower>` if `auth_method` is empty — simple, collision-free if a user has both personal OAuth and enterprise/GCP auth on the same email!)*
  - Fallback (if `id_token_email` is missing/empty in an unexpected future format): `anon-<first 12 hex chars of SHA-256(refresh_token or credential_raw)>`.

### 5.3 Non-Sensitive Metadata Registry
- Path: `${XDG_CONFIG_HOME:-~/.config}/agy-auth/registry.json` (mode `0600`, atomic write via temp file in same directory + rename).
- Schema:
  ```json
  {
    "version": 1,
    "accounts": [
      {
        "id": "alice@gmail.com::oauth",
        "email": "alice@gmail.com",
        "alias": "personal",
        "auth_method": "oauth",
        "plan_tier": "Google AI Pro",
        "quota": {
          "fetched_at": "2026-12-01T21:05:00Z",
          "buckets": {
            "gemini-5h": {
              "remaining_fraction": 0.9059,
              "remaining_amount": null,
              "reset_time": "2026-12-01T16:43:37Z",
              "reset_in_seconds": 9495,
              "disabled": false
            },
            "gemini-weekly": {
              "remaining_fraction": 0.8787,
              "remaining_amount": null,
              "reset_time": "2026-12-08T06:43:37Z",
              "reset_in_seconds": 578295,
              "disabled": false
            },
            "3p-5h": {
              "remaining_fraction": 1.0,
              "remaining_amount": null,
              "reset_time": "1970-01-01T00:00:00Z",
              "reset_in_seconds": 0,
              "disabled": false
            },
            "3p-weekly": {
              "remaining_fraction": 1.0,
              "remaining_amount": null,
              "reset_time": "1970-01-01T00:00:00Z",
              "reset_in_seconds": 0,
              "disabled": false
            }
          }
        },
        "saved_at": "2026-12-01T20:55:00Z",
        "last_used_at": "2026-12-01T21:00:00Z"
      }
    ]
  }
  ```
- Order in `accounts` determines the 1-based row numbers (`01`, `02`, ...) shown in `list` and accepted by `<query>`.
- `plan_tier` and `quota` are optional (null until fetched) and contain zero secrets.

### 5.4 Official Quota Probe (`agy --settings` + `statusLine`)
Verified on host: running `agy` inside an ephemeral PTY with inline session-only `--settings` (never touching `~/.gemini/antigravity-cli/settings.json` and creating zero conversations):
```json
{
  "statusLine": {
    "type": "command",
    "enabled": true,
    "command": "cat > '<tmp>.part' && mv '<tmp>.part' '<tmp>'"
  }
}
```
- `agy` emits its documented `statusLine` JSON containing `email`, `plan_tier`, and `quota` within ~2–3 seconds.
- `agy-auth` polls `<tmp>` until `quota` is populated (timeout 10s), immediately terminates the ephemeral `agy` child (`SIGTERM`), cleans up `<tmp>`, and stores `plan_tier` + `quota` + `fetched_at` in `registry.json`.
- **Probing inactive accounts (`--refresh-all` / `refresh <query>` / `refresh --all`)**:
  - Probing the currently active account requires zero keyring writes and is always safe even while Desktop is running.
  - Probing an inactive account requires temporarily swapping that account into the active keyring slot (`gemini`/`antigravity`) for ~2–3s and restoring the original active account via a guaranteed rollback guard (even on error or `Ctrl+C`), while also syncing back any refreshed token.
  - **Desktop safety guard**: If Antigravity Desktop is running, probing *inactive* accounts is skipped/refused with a clear warning unless `--force` is explicitly passed (prevents racing Desktop's in-memory session or background token refresh).

## 6. CLI Specification (Modeled on `codex-auth`)

Binary name: `agy-auth`

### 6.1 Selector Resolution (`<query>`)
Used by `switch`, `remove`, and `alias`:
1. **Row number**: Positive integer (`1`, `01`, `2`, `02`) matching 1-based index in `registry.json`.
2. **Exact alias** (case-insensitive).
3. **Exact email** (case-insensitive).
4. **Unique substring** match on alias or email (case-insensitive).
- If 0 matches: exit non-zero with a clear message suggesting `agy-auth list`.
- If >1 matches (ambiguous): list the matching candidates with their row numbers and exit non-zero.

### 6.2 Alias Validation Rules
- Non-empty, 1–32 chars, allowed characters `[a-zA-Z0-9._-]`.
- Must NOT be purely digits (prevents ambiguity with row numbers like `01` or `2`).
- Must be unique across accounts (case-insensitive).

### 6.3 Subcommands

| Command | Aliases | Description |
|---|---|---|
| `agy-auth list [--active] [--refresh] [--refresh-all] [--cached] [--force] [--json]` | `ls` | List all saved accounts with rich detailed quota cards (plan tier, Gemini 5h/Weekly, 3P 5h/Weekly, progress bars, reset countdowns, freshness). Refreshes active account automatically if missing or stale (>60s) unless `--cached` is passed. |
| `agy-auth save [--alias <alias>] [--no-refresh] [--json]` | — | Capture/update the currently active Antigravity session into `agy-auth` without logging out, and fetch its initial quota snapshot (unless `--no-refresh`). |
| `agy-auth login [--alias <alias>] [--restart] [--no-refresh]` | — | Safely add a new account via `agy`'s native login flow (auto-saves current session, clears active slot, runs `agy`, saves new session + fetches quota; restores previous session on cancel). |
| `agy-auth switch [<query>] [--restart] [--refresh] [--json]` | `sw`, `use` | Switch active account instantaneously (<50ms). Interactive selector (showing inline quota summary per account) if `<query>` omitted in a TTY; direct switch if `<query>` provided. |
| `agy-auth next [--restart] [--refresh] [--json]` | — | One-command round-robin switch to the next saved account (wraps from last to `01`). |
| `agy-auth refresh [<query>] [--all] [--force] [--json]` | — | Refresh cached quota & plan tier via official `agy` probe (defaults to active account; `<query>` or `--all` probes inactive accounts too). |
| `agy-auth remove [<query>...] [--all] [--yes]` | `rm` | Remove one or more accounts from `agy-auth` (interactive selector if omitted in TTY; confirmation prompt for `--all` unless `--yes`). |
| `agy-auth alias set <query> <alias>` | — | Assign or replace an alias for an account. |
| `agy-auth alias clear <query>` | — | Remove an account's alias. |
| `agy-auth status [--cached] [--json]` | — | Show currently active Antigravity session (managed or unsaved) with its full quota card, saved account count, and Desktop running status. |
| `agy-auth completion <bash\|zsh\|fish\|powershell>` | — | Print shell completion script to stdout. |

### 6.4 Visual Presentation (`list` & Interactive `switch`)

#### `agy-auth list` Layout (Detailed Quota Cards)
Each account renders as a clean, scannable multi-line card with ANSI color coding (green `>=50%`, yellow `20%–49%`, red `<20%`, dimmed secondary labels; automatically degraded to plain text when `NO_COLOR` is set or stdout is not a TTY):

```text
Antigravity Accounts (3 saved)

  01  ● personal   alice@gmail.com                       Google AI Pro   [active]
      Gemini   5h █████████░  91%  (resets in 2h 38m)    Weekly █████████░  88%  (Dec 08 13:43)
      3P/Other 5h ██████████ 100%  (ready)               Weekly ██████████ 100%  (ready)
      Updated  just now

  02    work       alice@company.com                     Google AI Ultra
      Gemini   5h ██░░░░░░░░  18%  (resets in 41m)       Weekly ██████░░░░  62%  (Dec 07 09:00)
      3P/Other 5h █████░░░░░  54%  (resets in 1h 12m)    Weekly ████████░░  80%  (Dec 07 09:00)
      Updated  14m ago

  03    backup     bob.dev@gmail.com                     Free
      Gemini   5h ██████████ 100%  (ready)               Weekly ██████████ 100%  (ready)
      3P/Other 5h ░░░░░░░░░░   0%  (resets in 3h 05m)    Weekly ██░░░░░░░░  22%  (Dec 06 20:15)
      Updated  2h ago · 3P 5h reset elapsed (run --refresh)
```

Bucket grouping & formatting rules:
- **Known groups rendered first in stable order**:
  - `Gemini`: pairs `gemini-5h` and `gemini-weekly` on one aligned row.
  - `3P/Other`: pairs `3p-5h` and `3p-weekly` on one aligned row.
  - **Extra/unknown buckets**: any other bucket key returned by Antigravity is rendered cleanly on subsequent lines (`<bucket-id> <bar> <pct/amount> (<reset>)`) so future Antigravity buckets are never hidden.
- **Reset time display**:
  - If `reset_time` is Unix epoch (`1970-01-01T00:00:00Z`) or `reset_in_seconds == 0` with `remaining_fraction >= 1.0`: display `(ready)`.
  - If `reset_time` is in the future relative to `now`:
    - For `< 24h`: display relative countdown `(resets in 2h 38m)` or `(resets in 41m)`.
    - For `>= 24h`: display local date/time `(Dec 08 13:43)` (and optionally countdown in wide terminals).
  - If `reset_time` has already passed since `fetched_at` (for a cached inactive account): display `(reset elapsed)` so the user immediately sees that window has likely refilled!
- **Disabled bucket**: if `disabled == true`, display `disabled` in muted/red style.
- **No quota cached yet**: display `Quota not fetched yet — run 'agy-auth refresh <query>'`.
- **Unsaved active session banner**: if the active keyring session is not in `registry.json`, display a prominent notice with its email and `Run 'agy-auth save' to add it.`

#### Interactive `agy-auth switch` Picker
Shows a compact 1-line-per-account summary including cached quota percentages so you can pick the account with the most remaining quota immediately:
```text
? Select Antigravity account:
> 01 ● personal  alice@gmail.com    Pro    │ Gem 5h: 91%  W: 88% │ 3P 5h:100%  W:100%
  02   work      alice@company.com  Ultra  │ Gem 5h: 18%  W: 62% │ 3P 5h: 54%  W: 80%
  03   backup    bob.dev@gmail.com  Free   │ Gem 5h:100%  W:100% │ 3P 5h:  0%  W: 22%
```

### 6.5 Key Behavioral Flows

#### `save`
1. Read active credential from keyring (`gemini`/`antigravity`) and optional `${XDG_CONFIG_HOME:-$HOME/.config}/antigravity/credential-user-scope`. If no active credential exists, fail with guidance to log in via `agy` or `agy-auth login`.
2. Parse metadata (`id_token_email`, `auth_method`), derive `account_id`.
3. Validate `--alias` if provided.
4. Store bundle in keyring (`agy-auth` / `<account_id>`) and upsert entry in `registry.json`.
5. Unless `--no-refresh` is passed, run the official quota probe for the active account (~2s) and persist `plan_tier` + `quota` into `registry.json` (degrading gracefully with a warning if the probe times out).

#### `login`
1. Snapshot current active session (`gemini`/`antigravity` + `user_scope`) if present:
   - Auto-save/sync it into `agy-auth` so it is preserved.
   - Keep rollback bundle (including previous `account_id` and `refresh_token`) in memory.
2. Delete active `gemini`/`antigravity` keyring entry and `credential-user-scope`.
3. Print a concise 1-line instruction: `"Opening agy for sign-in. Complete login in browser, then exit agy (/exit or Ctrl+D) to save."` If Antigravity Desktop is running, also warn that Desktop may refresh the previous account in the background unless closed (or restarted with `--restart`).
4. Spawn `agy` inheriting stdin/stdout/stderr. Ignore `SIGINT` in parent while child runs (or handle cleanly) so `Ctrl+C` lets us run cleanup/rollback.
5. After `agy` exits:
   - Read active `gemini`/`antigravity`.
   - **Absent / empty** (user aborted before signing in): restore rollback bundle to `gemini`/`antigravity` + `credential-user-scope` and report that the previous session was restored.
   - **Same `account_id` and same `refresh_token` as rollback** (user cancelled while Desktop refreshed the old token in the background, or re-entered without switching accounts): sync the updated token back to the existing account without overwriting its alias, and print a clear warning that no new account was added.
   - **New account or newly issued `refresh_token`**: save/update in `agy-auth` (applying `--alias` if provided), fetch initial `plan_tier` + `quota` (unless `--no-refresh`), print confirmation with email and row `#`, and apply the same Desktop `--restart` / reminder behavior as `switch`.

#### `switch` / `next`
1. Resolve target account (from `<query>`, round-robin for `next`, or interactive picker).
2. Read target account's bundle from keyring (`agy-auth` / `<target_id>`). Fail cleanly *before* mutating anything if the keyring item is missing/corrupt.
3. Inspect current active `gemini`/`antigravity` session:
   - If it exists and matches a managed account: write its latest `credential_raw` + `user_scope` back to that account's `agy-auth` keyring entry (preserves any refreshed tokens).
   - If it exists and is NOT in `registry.json`: automatically save it as a new account in `agy-auth` and print a note so no session is ever lost.
   - If current active account is already the target account: print `"Already active: <email>"` (still honor `--refresh` and `--restart` if explicitly passed) and exit 0.
4. Write target `credential_raw` to `gemini`/`antigravity` and atomically restore (or remove) `credential-user-scope`.
5. Update `last_used_at` in `registry.json`.
6. If `--refresh` is passed, run the official quota probe for the newly active account and update `registry.json`.
7. Desktop handling:
   - If `--restart`: restart Antigravity Desktop cleanly (see Section 7).
   - Else if Desktop is detected running: print a 1-line reminder to restart Desktop (or pass `--restart`).

#### `refresh`
- Without `<query>` and without `--all`: probes the currently active account (no keyring swap needed; always safe even while Desktop is running) and updates `registry.json`.
- With `<query>` or `--all`:
  - Probes the active account directly first (if included).
  - For any inactive account(s): checks whether Antigravity Desktop is running; if running and `--force` is not set, refuses inactive probing with a clear explanation. Otherwise, saves a rollback copy of the active session, temporarily swaps each target account into the active keyring slot, probes via `agy --settings`, syncs any refreshed token back, and guarantees restoring the original active session via a rollback guard.

#### `remove`
- Removes the keyring entry (`agy-auth` / `<id>`) and removes the entry from `registry.json`.
- Does **not** clear the active `gemini`/`antigravity` slot (removing from `agy-auth` stops managing it without unexpectedly logging out active tools; prints a note if the removed account is currently active).

#### Token State Display (`list` / `status`)
Computed locally from the saved/active keyring JSON (zero network calls):
- `valid`: `token.expiry` is in the future.
- `refreshable`: `token.expiry` is in the past, but `token.refresh_token` is non-empty (Antigravity refreshes automatically on next use).
- `expired`: `token.expiry` is in the past and `token.refresh_token` is absent/empty.
- `unknown`: payload could not be parsed for expiry.

## 7. Antigravity Desktop Detection & Restart (Linux)

- **Detection** *(our call: opt-in restart via `--restart`, never kill by default)*:
  1. Check `${XDG_CONFIG_HOME:-$HOME/.config}/Antigravity/SingletonLock` symlink target (`<hostname>-<pid>`). If readable, verify `/proc/<pid>/cmdline` (or `/proc/<pid>/exe`) matches `antigravity` (and not `agy-auth`).
  2. Fallback: scan `/proc/[0-9]*/cmdline` for the main Electron process (`/antigravity` binary without `--type=` and without `--import=`).
- **Restart** *(our call: only restarts if Desktop is already running — no-op if Desktop is not running, so shell aliases like `agy-auth next --restart` work safely in CLI-only/SSH sessions)*:
  1. If no running Desktop PID is detected: print `"Antigravity Desktop is not running; skipping restart."` and exit 0.
  2. If main PID is found: send `SIGTERM` and wait up to 5 seconds (polling every 100ms) for process exit. If still alive after 5s, print a warning and do not `SIGKILL` (avoid corrupting Electron SQLite/conversation state).
  3. Locate executable (`antigravity` in `PATH`, fallback `/usr/local/bin/antigravity`, `/opt/antigravity/antigravity`).
  4. Spawn detached (`setsid`, stdin/stdout/stderr redirected to `/dev/null`) so Desktop survives after `agy-auth` exits.

## 8. Error Handling & Safety

- **Keyring locked / unavailable**: Surface actionable error mentioning the OS keyring (e.g., GNOME Keyring / KWallet / D-Bus session) without leaking secrets.
- **Missing keyring entry for a registry record**: Report clearly which account is missing from keyring and suggest `agy-auth remove <query>` or re-saving it; never leave active credentials partially overwritten.
- **Signal safety**: During `login`, ensure rollback runs even on `Ctrl+C`.
- **Testing isolation**: Abstract keyring and filesystem/process operations behind small traits so `cargo test` runs exclusively against in-memory/temp fakes and **never** touches the host OS keyring or running Antigravity Desktop.

## 9. Left to the Builder

- Exact Rust crate versions and feature flags (e.g., `clap` + `clap_complete`, a direct Linux Secret Service client such as `secret-service` with pure-Rust crypto or `oo7` so exact D-Bus attributes are guaranteed without OpenSSL build issues, `serde`/`serde_json`, `dialoguer` or lightweight TTY selector, `sha2`, `time` or `chrono`).
- Internal module layout under `src/` (keep it flat and minimal, e.g., `main.rs`, `cli.rs`, `credential.rs`, `store.rs`, `keyring.rs`, `desktop.rs`).
- Exact table formatting and color styling (respect `NO_COLOR` / non-TTY output).
- Exact `--json` field names (keep stable, snake_case, and strictly free of secrets).
