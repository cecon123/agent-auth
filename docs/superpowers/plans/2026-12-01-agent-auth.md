# `agent-auth` Implementation Plan

> **For agentic workers:** Executing inline (`executing-plans`) with TDD, atomic commits, and a fresh whole-branch review at the end.

**Goal:** Evolve `agy-auth` into `agent-auth`, a unified Linux + Windows Rust CLI managing both **Antigravity (`agy`)** and **OpenAI Codex (`codex`)** accounts inside the OS native keyring (`service = "agent-auth"`), with detailed quota cards, multi-call symlink support (`agy-auth` / `codex-auth`), `import`/`export`, `codex login --device-auth`, and `codex reset` rate-limit credit redemption.

**Spec:** [docs/superpowers/specs/2026-12-01-agent-auth-design.md](../specs/2026-12-01-agent-auth-design.md)

## Tasks

1. **Task 1 — Rename crate to `agent-auth` + unified registry/model (`Cargo.toml`, `src/store.rs`, `src/secret.rs`)**
   - Rename package/binary to `agent-auth`; add `ureq = "3"`, `base64 = "0.22"`, `uuid = { version = "1", features = ["v4"] }`.
   - Update `MANAGED_SERVICE = "agent-auth"`, `Provider` enum (`Agy`, `Codex`), `managed_username(provider, account_id)`.
   - Upgrade `Registry` to `version: 2` with `agy: Vec<AccountRecord>` and `codex: Vec<AccountRecord>`, `AccountRecord.account_name`, `QuotaSnapshot.reset_credits: Option<ResetCreditsSummary>`, `ResetCreditCard`.
   - Extend `ConfigPaths` with `codex_auth_file` (`${CODEX_HOME:-~/.codex}/auth.json`), `codex_accounts_dir`, `codex_sessions_dir`, and `agent-auth/registry.json`.
   - Tests: unified registry roundtrip, `ConfigPaths` with `CODEX_HOME`, `managed_username` isolation between providers.

2. **Task 2 — Codex credential parser & HTTP/Rollout quota client (`src/codex.rs`)**
   - Offline lossless Codex `auth.json` parser (`parse_codex_auth`): base64url JWT payload decoding for `id_token` (`email`, `chatgpt_user_id`, `chatgpt_account_id`, `chatgpt_plan_type`) and `access_token` (`exp`), API-key mode support, `account_id = <user_id>::<account_id>` fallback chain, redacted `Debug`.
   - `CodexApi` trait + `UreqCodexApi` (`GET /wham/usage`, `GET /wham/rate-limit-reset-credits`, `GET /accounts`, `POST /wham/rate-limit-reset-credits/consume` with UUID v4 `redeem_request_id` and `ChatGPT-Account-Id` header).
   - Pure parsers: `parse_wham_usage`, `parse_reset_credits_response`, `parse_accounts_response`, `parse_consume_response`, `select_reset_credit`, and `scan_latest_rollout_quota` for `--local`.
   - Tests: JWT decoding, API-key mode, all 4 HTTP response parsers, credit selection (soonest-expiring dated before undated, explicit `--credit`, unavailable rejection), rollout JSONL parsing, and redacted `Debug`.

3. **Task 3 — Codex & Antigravity workflows (`src/app.rs` + `src/codex_app.rs`)**
   - Update `App` (Antigravity) to operate on `Registry.agy` + `managed_username(Provider::Agy, id)` and add `agy import` (accepting `StoredBundle` or raw credential JSON) & `agy export` (`0600`).
   - Implement `CodexApp` operating on `Registry.codex` + `managed_username(Provider::Codex, id)` + `${CODEX_HOME}/auth.json`:
     - `save_current`, `list_state` (parallel stale-all API refresh by default, `--local`, `--cached`), `switch_to` (validates keyring before mutating, syncs outgoing token or auto-saves unmanaged), `switch_next`, `refresh`, `remove`, `set_alias`, `clear_alias`, `status`, `prepare_login` (upfront alias validation + backup) & `finish_login` (rollback on cancel), `import_path` (defaults to `~/.codex/accounts/`, reads `codex-auth` `registry.json` aliases, handles single file or directory), `export_to_dir` (`*.auth.json`, mode `0600`), and `reset_credit` (strict single match, live credit pre-fetch if stale/empty, consume POST, best-effort post-refresh).
   - Tests: full isolated integration suite using `MemorySecretStore` + `MockCodexApi` + `TempDir` covering switch, auto-save, missing keyring pre-check, login rollback, parallel refresh, `codex-auth` directory import with alias preservation, export->import roundtrip, reset credit selection & consume outcomes, and zero token leakage in JSON.

4. **Task 4 — Unified Renderer & Multi-call CLI (`src/render.rs`, `src/cli.rs`, `src/main.rs`)**
   - Enhance `src/render.rs`: section headers (`━━ Antigravity (agy) ━━`, `━━ Codex (codex) ━━`), `Codex` `5h` + `Weekly` + `codex-review` grouping, `Team (Workspace)` tier display, `Reset credits: N available (next expires ...)` line, compact picker formatting for Codex (`5h` + `W` + reset credits).
   - Update `src/cli.rs`: top-level `list`/`status`/`refresh`/`completion` + provider subcommands `agy` (`a`) & `codex` (`c`) + hidden `_capture` + `argv[0]` multi-call helper (`agy-auth` -> `agy`, `codex-auth` -> `codex`).
   - Update `src/main.rs`: wire unified & provider commands, interactive pickers, `codex login [--device-auth]`, `agy` + `codex` `import`/`export`, `codex reset`, and `NO_COLOR`/TTY handling.
   - Tests: CLI parsing for top-level, `agy`, `codex`, multi-call `argv[0]` rewriting (`agy-auth`, `codex-auth`, `codex-auth.exe`), and Codex card rendering.

5. **Task 5 — Full Verification, Whole-Branch Review, Comprehensive README & GitHub Push**
   - Run `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo check --target x86_64-pc-windows-gnu --all-targets`, `cargo build --release`, and live read-only smoke test (`./target/release/agent-auth status --cached`).
   - Fresh whole-branch code review (`Model: "pro"`), fix any Critical/Important findings via TDD.
   - Write comprehensive `README.md` (Linux + Windows, both providers, multi-call symlinks, migrating from `codex-auth`, commands, examples, completions, security).
   - Create GitHub repo `cecon123/agent-auth` via `gh repo create` and push `main`.
