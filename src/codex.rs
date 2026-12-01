use crate::credential::TokenStatus;
use crate::store::{QuotaBucket, QuotaSnapshot, ResetCreditCard, ResetCreditsSummary};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const WHAM_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const WHAM_RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
pub const WHAM_RESET_CONSUME_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";
pub const CHATGPT_ACCOUNTS_URL: &str = "https://chatgpt.com/backend-api/accounts";

#[derive(Clone)]
pub struct ParsedCodexAuth {
    pub account_id: String,
    pub email: Option<String>,
    pub auth_mode: String,
    pub plan_tier: Option<String>,
    pub chatgpt_account_id: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token_hash: Option<String>,
    pub has_refresh_token: bool,
    pub expiry: Option<DateTime<Utc>>,
}

impl fmt::Debug for ParsedCodexAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedCodexAuth")
            .field("account_id", &self.account_id)
            .field("email", &self.email)
            .field("auth_mode", &self.auth_mode)
            .field("plan_tier", &self.plan_tier)
            .field("has_access_token", &self.access_token.is_some())
            .field("has_refresh_token", &self.has_refresh_token)
            .field("expiry", &self.expiry)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsumeOutcome {
    Reset,
    AlreadyRedeemed,
    NothingToReset,
    NoCredit,
    UnexpectedResponse,
    HttpError(u16),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodexUsageFetch {
    pub plan_tier: Option<String>,
    pub quota: QuotaSnapshot,
}

pub trait CodexApi: Sync {
    fn fetch_usage(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
        now: DateTime<Utc>,
    ) -> Result<CodexUsageFetch, String>;

    fn fetch_reset_credits(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
    ) -> Result<ResetCreditsSummary, String>;

    fn fetch_account_name(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
    ) -> Result<Option<String>, String>;

    fn consume_reset_credit(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
        credit_id: &str,
        redeem_request_id: &str,
    ) -> Result<ConsumeOutcome, String>;
}

pub struct UreqCodexApi {
    agent: ureq::Agent,
}

impl Default for UreqCodexApi {
    fn default() -> Self {
        let builder = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(8)))
            .http_status_as_error(false)
            .user_agent(format!("agent-auth/{}", env!("CARGO_PKG_VERSION")));
        #[cfg(windows)]
        let builder = builder.tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        );
        Self {
            agent: ureq::Agent::new_with_config(builder.build()),
        }
    }
}

impl CodexApi for UreqCodexApi {
    fn fetch_usage(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
        now: DateTime<Utc>,
    ) -> Result<CodexUsageFetch, String> {
        let mut resp = self
            .agent
            .get(WHAM_USAGE_URL)
            .header("Authorization", &format!("Bearer {access_token}"))
            .header("ChatGPT-Account-Id", chatgpt_account_id)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| format!("Codex usage request failed: {e}"))?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed to read Codex usage response: {e}"))?;
        if status == 401 || status == 403 {
            return Err(format!(
                "token expired or unauthorized (HTTP {status}) — switch to this account and run 'codex' to refresh"
            ));
        }
        if !(200..300).contains(&status) {
            return Err(format!("Codex usage API returned HTTP {status}"));
        }
        parse_wham_usage(&body, now)
    }

    fn fetch_reset_credits(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
    ) -> Result<ResetCreditsSummary, String> {
        let mut resp = self
            .agent
            .get(WHAM_RESET_CREDITS_URL)
            .header("Authorization", &format!("Bearer {access_token}"))
            .header("ChatGPT-Account-Id", chatgpt_account_id)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| format!("Codex reset-credits request failed: {e}"))?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed to read reset-credits response: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!("Codex reset-credits API returned HTTP {status}"));
        }
        parse_reset_credits_response(&body)
    }

    fn fetch_account_name(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
    ) -> Result<Option<String>, String> {
        let mut resp = self
            .agent
            .get(CHATGPT_ACCOUNTS_URL)
            .header("Authorization", &format!("Bearer {access_token}"))
            .header("ChatGPT-Account-Id", chatgpt_account_id)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| format!("Codex accounts request failed: {e}"))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Ok(None);
        }
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed to read accounts response: {e}"))?;
        Ok(parse_accounts_response(&body, chatgpt_account_id))
    }

    fn consume_reset_credit(
        &self,
        access_token: &str,
        chatgpt_account_id: &str,
        credit_id: &str,
        redeem_request_id: &str,
    ) -> Result<ConsumeOutcome, String> {
        let payload = serde_json::json!({
            "redeem_request_id": redeem_request_id,
            "credit_id": credit_id,
        })
        .to_string();
        let mut resp = self
            .agent
            .post(WHAM_RESET_CONSUME_URL)
            .header("Authorization", &format!("Bearer {access_token}"))
            .header("ChatGPT-Account-Id", chatgpt_account_id)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .send(&payload)
            .map_err(|e| format!("Codex reset-credit consume request failed: {e}"))?;
        let status = resp.status().as_u16();
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed to read reset-credit consume response: {e}"))?;
        if !(200..300).contains(&status) {
            let parsed = parse_consume_response(&body);
            if !matches!(parsed, ConsumeOutcome::UnexpectedResponse) {
                return Ok(parsed);
            }
            return Ok(ConsumeOutcome::HttpError(status));
        }
        Ok(parse_consume_response(&body))
    }
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_jwt_payload(jwt: &str) -> Option<serde_json::Value> {
    let mut parts = jwt.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

pub fn normalize_plan_name(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "free" => "Free".into(),
        "plus" => "Plus".into(),
        "pro" => "Pro".into(),
        "team" => "Team".into(),
        "business" => "Business".into(),
        "enterprise" => "Enterprise".into(),
        "edu" => "Edu".into(),
        other if !other.is_empty() => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        }
        _ => String::new(),
    }
}

#[derive(Deserialize)]
struct RawCodexTokens {
    id_token: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    account_id: Option<String>,
}

#[derive(Deserialize)]
struct RawCodexAuthFile {
    auth_mode: Option<String>,
    #[serde(rename = "OPENAI_API_KEY")]
    openai_api_key: Option<String>,
    tokens: Option<RawCodexTokens>,
}

pub fn parse_codex_auth(raw: &str) -> Result<ParsedCodexAuth, String> {
    let parsed: RawCodexAuthFile =
        serde_json::from_str(raw).map_err(|_| "Invalid Codex auth JSON".to_string())?;

    let tokens = parsed.tokens.as_ref();
    let id_claims = tokens
        .and_then(|t| t.id_token.as_deref())
        .and_then(decode_jwt_payload);
    let access_claims = tokens
        .and_then(|t| t.access_token.as_deref())
        .and_then(decode_jwt_payload);

    let openai_auth = id_claims
        .as_ref()
        .and_then(|c| c.get("https://api.openai.com/auth"))
        .and_then(|v| v.as_object());

    let email = id_claims
        .as_ref()
        .and_then(|c| c.get("email"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let chatgpt_user_id = openai_auth
        .and_then(|o| o.get("chatgpt_user_id").or_else(|| o.get("user_id")))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let chatgpt_account_id = openai_auth
        .and_then(|o| o.get("chatgpt_account_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            tokens
                .and_then(|t| t.account_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

    let plan_tier = openai_auth
        .and_then(|o| o.get("chatgpt_plan_type"))
        .and_then(|v| v.as_str())
        .map(normalize_plan_name)
        .filter(|s| !s.is_empty());

    let access_token = tokens
        .and_then(|t| t.access_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let refresh_token = tokens
        .and_then(|t| t.refresh_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let has_refresh_token = refresh_token.is_some();
    let refresh_token_hash = refresh_token.map(sha256_hex);

    let expiry = access_claims
        .as_ref()
        .and_then(|c| c.get("exp"))
        .and_then(|v| v.as_i64())
        .and_then(|ts| DateTime::from_timestamp(ts, 0));

    let api_key_clean = parsed
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_api_key = api_key_clean.is_some();

    let auth_mode = parsed
        .auth_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_else(|| {
            if access_token.is_some() || has_refresh_token {
                "chatgpt".into()
            } else if has_api_key {
                "apikey".into()
            } else {
                "unknown".into()
            }
        });

    if auth_mode == "apikey" {
        if !has_api_key {
            return Err("Codex API-key auth file is missing a non-empty OPENAI_API_KEY".into());
        }
    } else if access_token.is_none() && !has_refresh_token {
        return Err("JSON file does not contain Codex ChatGPT tokens or OPENAI_API_KEY".into());
    }

    let account_id = match (&chatgpt_user_id, &chatgpt_account_id, &email) {
        (Some(uid), Some(aid), _) => format!("{uid}::{aid}"),
        (None, Some(aid), Some(em)) => format!("{}::{aid}", em.to_lowercase()),
        (_, None, Some(em)) => format!("{}::{auth_mode}", em.to_lowercase()),
        _ => {
            let seed = api_key_clean.or(refresh_token).unwrap_or(raw);
            let hex = sha256_hex(seed);
            format!("anon-{}", &hex[..12])
        }
    };

    Ok(ParsedCodexAuth {
        account_id,
        email,
        auth_mode,
        plan_tier,
        chatgpt_account_id,
        access_token,
        refresh_token_hash,
        has_refresh_token,
        expiry,
    })
}

pub fn codex_token_status(parsed: &ParsedCodexAuth, now: DateTime<Utc>) -> TokenStatus {
    if parsed.auth_mode == "apikey" {
        return TokenStatus::Valid;
    }
    match parsed.expiry {
        Some(exp) if exp > now => TokenStatus::Valid,
        Some(_) if parsed.has_refresh_token => TokenStatus::Refreshable,
        Some(_) => TokenStatus::Expired,
        None => TokenStatus::Unknown,
    }
}

#[derive(Deserialize)]
struct RawWhamWindow {
    used_percent: Option<f64>,
    #[allow(dead_code)]
    limit_window_seconds: Option<i64>,
    reset_after_seconds: Option<i64>,
    reset_at: Option<i64>,
}

#[derive(Deserialize)]
struct RawWhamRateLimit {
    primary_window: Option<RawWhamWindow>,
    secondary_window: Option<RawWhamWindow>,
}

#[derive(Deserialize)]
struct RawWhamResetCredits {
    available_count: Option<i64>,
}

#[derive(Deserialize)]
struct RawWhamUsage {
    plan_type: Option<String>,
    rate_limit: Option<RawWhamRateLimit>,
    code_review_rate_limit: Option<RawWhamRateLimit>,
    rate_limit_reset_credits: Option<RawWhamResetCredits>,
}

fn wham_window_to_bucket(w: &RawWhamWindow) -> QuotaBucket {
    let remaining_fraction = w
        .used_percent
        .map(|used| ((100.0 - used).clamp(0.0, 100.0)) / 100.0);
    let reset_time = w.reset_at.and_then(|ts| DateTime::from_timestamp(ts, 0));
    QuotaBucket {
        remaining_fraction,
        remaining_amount: None,
        reset_time,
        reset_in_seconds: w.reset_after_seconds,
        disabled: false,
    }
}

pub fn parse_wham_usage(raw: &str, now: DateTime<Utc>) -> Result<CodexUsageFetch, String> {
    let parsed: RawWhamUsage = serde_json::from_str(raw)
        .map_err(|e| format!("Failed to parse Codex usage response: {e}"))?;
    let mut buckets = BTreeMap::new();
    if let Some(rl) = &parsed.rate_limit {
        if let Some(p) = &rl.primary_window {
            buckets.insert("codex-5h".into(), wham_window_to_bucket(p));
        }
        if let Some(s) = &rl.secondary_window {
            buckets.insert("codex-weekly".into(), wham_window_to_bucket(s));
        }
    }
    if let Some(cr) = &parsed.code_review_rate_limit {
        if let Some(p) = &cr.primary_window {
            buckets.insert("codex-review".into(), wham_window_to_bucket(p));
        }
    }
    let reset_credits = parsed
        .rate_limit_reset_credits
        .and_then(|rc| rc.available_count)
        .map(|cnt| ResetCreditsSummary {
            available_count: Some(cnt),
            cards: Vec::new(),
        });

    let plan_tier = parsed
        .plan_type
        .as_deref()
        .map(normalize_plan_name)
        .filter(|s| !s.is_empty());

    Ok(CodexUsageFetch {
        plan_tier,
        quota: QuotaSnapshot {
            fetched_at: now,
            buckets,
            reset_credits,
            group_models: BTreeMap::new(),
        },
    })
}

#[derive(Deserialize)]
struct RawResetCreditCard {
    id: String,
    status: String,
    expires_at: Option<String>,
    title: Option<String>,
}

#[derive(Deserialize)]
struct RawResetCreditsResp {
    available_count: Option<i64>,
    #[serde(default)]
    credits: Vec<RawResetCreditCard>,
}

pub fn parse_reset_credits_response(raw: &str) -> Result<ResetCreditsSummary, String> {
    let parsed: RawResetCreditsResp = serde_json::from_str(raw)
        .map_err(|e| format!("Failed to parse reset-credits response: {e}"))?;
    let cards = parsed
        .credits
        .into_iter()
        .map(|c| ResetCreditCard {
            id: c.id,
            status: c.status,
            expires_at: c
                .expires_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc)),
            title: c.title.filter(|s| !s.trim().is_empty()),
        })
        .collect();
    Ok(ResetCreditsSummary {
        available_count: parsed.available_count,
        cards,
    })
}

#[derive(Deserialize)]
struct RawAccountsResp {
    #[serde(default)]
    items: Vec<RawAccountItem>,
}

#[derive(Deserialize)]
struct RawAccountItem {
    id: Option<String>,
    name: Option<String>,
}

pub fn parse_accounts_response(raw: &str, target_account_id: &str) -> Option<String> {
    let parsed: RawAccountsResp = serde_json::from_str(raw).ok()?;
    for item in parsed.items {
        if item.id.as_deref() == Some(target_account_id) {
            return item
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
    }
    None
}

pub fn parse_consume_response(raw: &str) -> ConsumeOutcome {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return ConsumeOutcome::UnexpectedResponse;
    };
    match val.get("code").and_then(|v| v.as_str()) {
        Some("reset") => ConsumeOutcome::Reset,
        Some("already_redeemed") => ConsumeOutcome::AlreadyRedeemed,
        Some("nothing_to_reset") => ConsumeOutcome::NothingToReset,
        Some("no_credit") => ConsumeOutcome::NoCredit,
        _ => ConsumeOutcome::UnexpectedResponse,
    }
}

pub fn select_reset_credit<'a>(
    cards: &'a [ResetCreditCard],
    explicit_id: Option<&str>,
) -> Result<&'a ResetCreditCard, String> {
    let available: Vec<&ResetCreditCard> = cards
        .iter()
        .filter(|c| c.status.eq_ignore_ascii_case("available"))
        .collect();

    if let Some(wanted) = explicit_id {
        return available
            .into_iter()
            .find(|c| c.id == wanted)
            .ok_or_else(|| {
                format!("No available reset credit with id '{wanted}'. Run 'agent-auth codex refresh' to update credits.")
            });
    }

    if available.is_empty() {
        return Err("No available reset credits for this account.".into());
    }

    // Prefer earliest-expiring dated credit; fall back to undated available credit only if none dated
    if let Some(dated) = available
        .iter()
        .filter(|c| c.expires_at.is_some())
        .min_by_key(|c| c.expires_at.unwrap())
    {
        return Ok(*dated);
    }

    Ok(available[0])
}

#[derive(Deserialize)]
struct RolloutWindow {
    used_percent: Option<f64>,
    resets_at: Option<i64>,
}

#[derive(Deserialize)]
struct RolloutRateLimits {
    plan_type: Option<String>,
    primary: Option<RolloutWindow>,
    secondary: Option<RolloutWindow>,
}

#[derive(Deserialize)]
struct RolloutPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    rate_limits: Option<RolloutRateLimits>,
}

#[derive(Deserialize)]
struct RolloutLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<RolloutPayload>,
}

fn collect_rollout_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rollout_files(&p, out);
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                out.push(p);
            }
        }
    }
}

pub fn scan_latest_rollout_quota(
    sessions_dir: &Path,
    now: DateTime<Utc>,
) -> Result<Option<CodexUsageFetch>, String> {
    if !sessions_dir.is_dir() {
        return Ok(None);
    }
    let mut files = Vec::new();
    collect_rollout_files(sessions_dir, &mut files);
    files.sort();

    for path in files.into_iter().rev().take(25) {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines().rev() {
            if !line.contains("rate_limits") {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<RolloutLine>(line) else {
                continue;
            };
            if ev.kind.as_deref() != Some("event_msg") {
                continue;
            }
            let Some(payload) = ev.payload else {
                continue;
            };
            if payload.kind.as_deref() != Some("token_count") {
                continue;
            }
            let Some(rl) = payload.rate_limits else {
                continue;
            };
            if rl.primary.is_none() && rl.secondary.is_none() {
                continue;
            }
            let mut buckets = BTreeMap::new();
            if let Some(p) = rl.primary {
                buckets.insert(
                    "codex-5h".into(),
                    QuotaBucket {
                        remaining_fraction: p
                            .used_percent
                            .map(|u| ((100.0 - u).clamp(0.0, 100.0)) / 100.0),
                        remaining_amount: None,
                        reset_time: p.resets_at.and_then(|ts| DateTime::from_timestamp(ts, 0)),
                        reset_in_seconds: None,
                        disabled: false,
                    },
                );
            }
            if let Some(s) = rl.secondary {
                buckets.insert(
                    "codex-weekly".into(),
                    QuotaBucket {
                        remaining_fraction: s
                            .used_percent
                            .map(|u| ((100.0 - u).clamp(0.0, 100.0)) / 100.0),
                        remaining_amount: None,
                        reset_time: s.resets_at.and_then(|ts| DateTime::from_timestamp(ts, 0)),
                        reset_in_seconds: None,
                        disabled: false,
                    },
                );
            }
            let plan_tier = rl
                .plan_type
                .as_deref()
                .map(normalize_plan_name)
                .filter(|s| !s.is_empty());
            return Ok(Some(CodexUsageFetch {
                plan_tier,
                quota: QuotaSnapshot {
                    fetched_at: now,
                    buckets,
                    reset_credits: None,
                    group_models: BTreeMap::new(),
                },
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use tempfile::TempDir;

    fn make_jwt(payload: serde_json::Value) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"RS256","typ":"JWT"}"#);
        let body =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("{header}.{body}.fake_sig")
    }

    fn sample_codex_auth_json(email: &str, user_id: &str, acc_id: &str, plan: &str, exp: i64) -> String {
        let id_tok = make_jwt(serde_json::json!({
            "email": email,
            "https://api.openai.com/auth": {
                "chatgpt_user_id": user_id,
                "chatgpt_account_id": acc_id,
                "chatgpt_plan_type": plan,
            }
        }));
        let access_tok = make_jwt(serde_json::json!({
            "exp": exp,
            "sub": "secret-access-marker-xyz"
        }));
        serde_json::json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": id_tok,
                "access_token": access_tok,
                "refresh_token": "rt_super_secret_codex_123",
                "account_id": acc_id
            },
            "last_refresh": "2026-12-01T12:00:00Z"
        })
        .to_string()
    }

    #[test]
    fn test_parse_codex_auth_jwt_and_debug_redaction() {
        let raw = sample_codex_auth_json(
            "alice@example.com",
            "user-abc",
            "acc-123",
            "team",
            1_800_000_000,
        );
        let parsed = parse_codex_auth(&raw).unwrap();
        assert_eq!(parsed.account_id, "user-abc::acc-123");
        assert_eq!(parsed.email.as_deref(), Some("alice@example.com"));
        assert_eq!(parsed.auth_mode, "chatgpt");
        assert_eq!(parsed.plan_tier.as_deref(), Some("Team"));
        assert_eq!(parsed.chatgpt_account_id.as_deref(), Some("acc-123"));
        assert!(parsed.has_refresh_token);
        assert!(parsed.expiry.is_some());

        let dbg = format!("{parsed:?}");
        assert!(!dbg.contains("rt_super_secret_codex_123"));
        assert!(!dbg.contains("fake_sig"));
    }

    #[test]
    fn test_parse_codex_auth_api_key_mode() {
        let raw = serde_json::json!({
            "auth_mode": "apikey",
            "OPENAI_API_KEY": "sk-test-secret-key"
        })
        .to_string();
        let parsed = parse_codex_auth(&raw).unwrap();
        assert_eq!(parsed.auth_mode, "apikey");
        assert!(parsed.account_id.starts_with("anon-"));
        assert!(parsed.access_token.is_none());
        assert!(!format!("{parsed:?}").contains("sk-test-secret-key"));
    }

    #[test]
    fn test_parse_codex_auth_rejects_empty_credentials_and_empty_api_key() {
        // Logged-out / credential-less JSON must be rejected
        assert!(parse_codex_auth(r#"{"auth_mode":"apikey","OPENAI_API_KEY":null}"#).is_err());
        assert!(parse_codex_auth(r#"{"auth_mode":"apikey","OPENAI_API_KEY":"   "}"#).is_err());
        assert!(parse_codex_auth(r#"{"auth_mode":"chatgpt","tokens":null}"#).is_err());

        // Empty OPENAI_API_KEY alongside distinct refresh tokens must NOT collide on sha256("")
        let a = parse_codex_auth(
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"","tokens":{"refresh_token":"rt_one"}}"#,
        )
        .unwrap();
        let b = parse_codex_auth(
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"","tokens":{"refresh_token":"rt_two"}}"#,
        )
        .unwrap();
        assert_ne!(a.account_id, b.account_id);
    }

    #[test]
    fn test_parse_wham_usage_and_accounts_and_credits() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T21:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let usage_body = r#"{
            "plan_type": "team",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 28,
                    "limit_window_seconds": 18000,
                    "reset_after_seconds": 11400,
                    "reset_at": 1796165400
                },
                "secondary_window": {
                    "used_percent": 10,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 400000,
                    "reset_at": 1796554000
                }
            },
            "code_review_rate_limit": {
                "primary_window": {
                    "used_percent": 5,
                    "limit_window_seconds": 604800,
                    "reset_after_seconds": 600000,
                    "reset_at": 1796754000
                }
            },
            "rate_limit_reset_credits": {
                "available_count": 3
            }
        }"#;
        let fetched = parse_wham_usage(usage_body, now).unwrap();
        assert_eq!(fetched.plan_tier.as_deref(), Some("Team"));
        assert!((fetched.quota.buckets["codex-5h"].remaining_fraction.unwrap() - 0.72).abs() < 1e-6);
        assert!((fetched.quota.buckets["codex-weekly"].remaining_fraction.unwrap() - 0.90).abs() < 1e-6);
        assert!((fetched.quota.buckets["codex-review"].remaining_fraction.unwrap() - 0.95).abs() < 1e-6);
        assert_eq!(
            fetched.quota.reset_credits.as_ref().unwrap().available_count,
            Some(3)
        );

        let credits_body = r#"{
            "available_count": 2,
            "credits": [
                {"id": "c-later", "status": "available", "expires_at": "2026-08-01T00:00:00Z", "title": "Full reset"},
                {"id": "c-used", "status": "redeemed", "expires_at": "2026-06-01T00:00:00Z"},
                {"id": "c-soon", "status": "available", "expires_at": "2026-07-01T00:00:00Z", "title": "Full reset"},
                {"id": "c-nodate", "status": "available", "expires_at": null}
            ]
        }"#;
        let credits = parse_reset_credits_response(credits_body).unwrap();
        assert_eq!(credits.available_count, Some(2));
        assert_eq!(credits.cards.len(), 4);
        // Earliest dated available card wins over undated and redeemed
        assert_eq!(select_reset_credit(&credits.cards, None).unwrap().id, "c-soon");
        assert_eq!(
            select_reset_credit(&credits.cards, Some("c-later")).unwrap().id,
            "c-later"
        );
        assert!(select_reset_credit(&credits.cards, Some("c-used")).is_err());

        let accounts_body = r#"{"items": [{"id": "acc-123", "name": "Acme Corp"}, {"id": "acc-2", "name": ""}]}"#;
        assert_eq!(
            parse_accounts_response(accounts_body, "acc-123").as_deref(),
            Some("Acme Corp")
        );
        assert_eq!(parse_accounts_response(accounts_body, "acc-2"), None);

        assert_eq!(parse_consume_response(r#"{"code":"reset"}"#), ConsumeOutcome::Reset);
        assert_eq!(
            parse_consume_response(r#"{"code":"already_redeemed"}"#),
            ConsumeOutcome::AlreadyRedeemed
        );
        assert_eq!(
            parse_consume_response(r#"{"code":"no_credit"}"#),
            ConsumeOutcome::NoCredit
        );
        assert_eq!(
            parse_consume_response(r#"{"code":"nothing_to_reset"}"#),
            ConsumeOutcome::NothingToReset
        );
    }

    #[test]
    fn test_scan_latest_rollout_quota() {
        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("2026").join("12").join("01");
        std::fs::create_dir_all(&sub).unwrap();
        let rollout = sub.join("rollout-2026-12-01T12-00-00.jsonl");
        let line = serde_json::json!({
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "rate_limits": {
                    "plan_type": "plus",
                    "primary": {"used_percent": 40.0, "resets_at": 1796165400, "window_minutes": 300},
                    "secondary": {"used_percent": 15.0, "resets_at": 1796554000, "window_minutes": 10080}
                }
            }
        });
        std::fs::write(&rollout, format!("{{\"type\":\"other\"}}\n{line}\n")).unwrap();

        let now = Utc::now();
        let res = scan_latest_rollout_quota(tmp.path(), now).unwrap().unwrap();
        assert_eq!(res.plan_tier.as_deref(), Some("Plus"));
        assert!((res.quota.buckets["codex-5h"].remaining_fraction.unwrap() - 0.60).abs() < 1e-6);
        assert!((res.quota.buckets["codex-weekly"].remaining_fraction.unwrap() - 0.85).abs() < 1e-6);
    }
}
