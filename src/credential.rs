use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

#[derive(Clone, PartialEq, Eq)]
pub struct ParsedCredential {
    pub account_id: String,
    pub email: Option<String>,
    pub auth_method: Option<String>,
    pub refresh_token_hash: Option<String>,
    pub expiry: Option<DateTime<Utc>>,
    pub has_refresh_token: bool,
}

impl fmt::Debug for ParsedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsedCredential")
            .field("account_id", &self.account_id)
            .field("email", &self.email)
            .field("auth_method", &self.auth_method)
            .field("has_refresh_token", &self.has_refresh_token)
            .field("expiry", &self.expiry)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenStatus {
    Valid,
    Refreshable,
    Expired,
    Unknown,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBundle {
    pub version: u32,
    pub credential_raw: String,
    pub user_scope: Option<String>,
}

impl fmt::Debug for StoredBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredBundle")
            .field("version", &self.version)
            .field("credential_raw", &"<redacted>")
            .field("has_user_scope", &self.user_scope.is_some())
            .finish()
    }
}

#[derive(Deserialize)]
struct RawToken {
    refresh_token: Option<String>,
    expiry: Option<String>,
}

#[derive(Deserialize)]
struct RawCredentialMeta {
    id_token_email: Option<String>,
    auth_method: Option<String>,
    unified: Option<bool>,
    token: Option<RawToken>,
}

pub fn is_unified_credential(raw: &str) -> bool {
    serde_json::from_str::<RawCredentialMeta>(raw)
        .ok()
        .and_then(|m| m.unified)
        .unwrap_or(false)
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

pub fn parse_credential(raw: &str) -> ParsedCredential {
    let meta = serde_json::from_str::<RawCredentialMeta>(raw).ok();

    let email = meta
        .as_ref()
        .and_then(|m| m.id_token_email.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let auth_method = meta
        .as_ref()
        .and_then(|m| m.auth_method.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let refresh_token = meta
        .as_ref()
        .and_then(|m| m.token.as_ref())
        .and_then(|t| t.refresh_token.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let has_refresh_token = refresh_token.is_some();
    let refresh_token_hash = refresh_token.map(sha256_hex);

    let expiry = meta
        .as_ref()
        .and_then(|m| m.token.as_ref())
        .and_then(|t| t.expiry.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));

    let account_id = match (&email, &auth_method) {
        (Some(em), Some(method)) => format!("{}::{}", em.to_lowercase(), method.to_lowercase()),
        (Some(em), None) => em.to_lowercase(),
        (None, _) => {
            let seed = refresh_token.unwrap_or(raw);
            let hex = sha256_hex(seed);
            format!("anon-{}", &hex[..12])
        }
    };

    ParsedCredential {
        account_id,
        email,
        auth_method,
        refresh_token_hash,
        expiry,
        has_refresh_token,
    }
}

pub fn token_status(parsed: &ParsedCredential, now: DateTime<Utc>) -> TokenStatus {
    match parsed.expiry {
        Some(exp) if exp > now => TokenStatus::Valid,
        Some(_) if parsed.has_refresh_token => TokenStatus::Refreshable,
        Some(_) => TokenStatus::Expired,
        None => TokenStatus::Unknown,
    }
}

pub fn encode_bundle(credential_raw: &str, user_scope: Option<&str>) -> Result<String, String> {
    let bundle = StoredBundle {
        version: 1,
        credential_raw: credential_raw.to_owned(),
        user_scope: user_scope.map(ToOwned::to_owned),
    };
    serde_json::to_string(&bundle).map_err(|e| format!("Failed to serialize credential bundle: {e}"))
}

pub fn decode_bundle(raw: &str) -> Result<StoredBundle, String> {
    let bundle: StoredBundle = serde_json::from_str(raw)
        .map_err(|_| "Stored credential bundle in keyring is corrupted or unreadable".to_string())?;
    if bundle.version != 1 {
        return Err(format!("Unsupported credential bundle version: {}", bundle.version));
    }
    Ok(bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_raw(email: Option<&str>, auth_method: Option<&str>, expiry: Option<&str>, refresh: Option<&str>) -> String {
        let mut token = serde_json::Map::new();
        token.insert("access_token".into(), serde_json::json!("ya29.super_secret_access_token_xyz"));
        token.insert("token_type".into(), serde_json::json!("Bearer"));
        if let Some(r) = refresh {
            token.insert("refresh_token".into(), serde_json::json!(r));
        }
        if let Some(e) = expiry {
            token.insert("expiry".into(), serde_json::json!(e));
        }
        token.insert("expires_in".into(), serde_json::json!(3599));

        let mut root = serde_json::Map::new();
        root.insert("token".into(), serde_json::Value::Object(token));
        if let Some(m) = auth_method {
            root.insert("auth_method".into(), serde_json::json!(m));
        }
        if let Some(em) = email {
            root.insert("id_token_email".into(), serde_json::json!(em));
        }
        root.insert("writer_id".into(), serde_json::json!("writer-123"));
        root.insert("unknown_future_field".into(), serde_json::json!({"nested": [1, 2, 3]}));
        serde_json::Value::Object(root).to_string()
    }

    #[test]
    fn test_parse_standard_credential() {
        let raw = sample_raw(
            Some("Alice@Gmail.com"),
            Some("oauth"),
            Some("2026-12-01T22:00:00Z"),
            Some("1//super_secret_refresh_token_abc"),
        );
        let parsed = parse_credential(&raw);
        assert_eq!(parsed.account_id, "alice@gmail.com::oauth");
        assert_eq!(parsed.email.as_deref(), Some("Alice@Gmail.com"));
        assert_eq!(parsed.auth_method.as_deref(), Some("oauth"));
        assert!(parsed.has_refresh_token);
        assert!(parsed.refresh_token_hash.is_some());
        assert!(parsed.expiry.is_some());
    }

    #[test]
    fn test_parse_fallback_anon_id_when_email_missing() {
        let raw = sample_raw(None, Some("oauth"), None, Some("1//secret_rt_1"));
        let p1 = parse_credential(&raw);
        let p2 = parse_credential(&raw);
        assert!(p1.account_id.starts_with("anon-"));
        assert_eq!(p1.account_id.len(), 17);
        assert_eq!(p1.account_id, p2.account_id);
    }

    #[test]
    fn test_token_status_variants() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T21:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let valid = parse_credential(&sample_raw(
            Some("a@b.com"),
            None,
            Some("2026-12-01T22:00:00Z"),
            Some("rt"),
        ));
        assert_eq!(token_status(&valid, now), TokenStatus::Valid);

        let refreshable = parse_credential(&sample_raw(
            Some("a@b.com"),
            None,
            Some("2026-12-01T20:00:00Z"),
            Some("rt"),
        ));
        assert_eq!(token_status(&refreshable, now), TokenStatus::Refreshable);

        let expired = parse_credential(&sample_raw(
            Some("a@b.com"),
            None,
            Some("2026-12-01T20:00:00Z"),
            None,
        ));
        assert_eq!(token_status(&expired, now), TokenStatus::Expired);

        let unknown = parse_credential(&sample_raw(Some("a@b.com"), None, None, None));
        assert_eq!(token_status(&unknown, now), TokenStatus::Unknown);
    }

    #[test]
    fn test_bundle_roundtrip_preserves_unknown_fields_verbatim() {
        let raw = sample_raw(
            Some("a@b.com"),
            Some("oauth"),
            Some("2026-12-01T22:00:00Z"),
            Some("1//rt"),
        );
        let encoded = encode_bundle(&raw, Some("scope-xyz-123")).unwrap();
        let decoded = decode_bundle(&encoded).unwrap();
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.credential_raw, raw);
        assert_eq!(decoded.user_scope.as_deref(), Some("scope-xyz-123"));
    }

    #[test]
    fn test_debug_redacts_secrets() {
        let raw = sample_raw(
            Some("a@b.com"),
            Some("oauth"),
            Some("2026-12-01T22:00:00Z"),
            Some("1//super_secret_refresh_token_abc"),
        );
        let parsed = parse_credential(&raw);
        let bundle = StoredBundle {
            version: 1,
            credential_raw: raw,
            user_scope: Some("scope-xyz".into()),
        };
        let p_dbg = format!("{parsed:?}");
        let b_dbg = format!("{bundle:?}");
        for secret in ["ya29.super_secret_access_token_xyz", "1//super_secret_refresh_token_abc", "scope-xyz"] {
            assert!(!p_dbg.contains(secret), "ParsedCredential debug leaked secret");
            assert!(!b_dbg.contains(secret), "StoredBundle debug leaked secret");
        }
    }
}
