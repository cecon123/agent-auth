use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static REGISTRY_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub remaining_fraction: Option<f64>,
    pub remaining_amount: Option<f64>,
    pub reset_time: Option<DateTime<Utc>>,
    pub reset_in_seconds: Option<i64>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetCreditCard {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetCreditsSummary {
    pub available_count: Option<i64>,
    #[serde(default)]
    pub cards: Vec<ResetCreditCard>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub fetched_at: DateTime<Utc>,
    pub buckets: BTreeMap<String, QuotaBucket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCreditsSummary>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_models: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub id: String,
    pub email: String,
    pub alias: Option<String>,
    pub auth_method: Option<String>,
    pub plan_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    pub quota: Option<QuotaSnapshot>,
    pub saved_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    pub version: u32,
    #[serde(default)]
    pub agy: Vec<AccountRecord>,
    #[serde(default)]
    pub codex: Vec<AccountRecord>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            version: 2,
            agy: Vec::new(),
            codex: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    pub registry_file: PathBuf,
    pub user_scope_file: PathBuf,
    pub desktop_singleton_lock: PathBuf,
    pub codex_home: PathBuf,
    pub codex_auth_file: PathBuf,
    pub codex_accounts_dir: PathBuf,
    pub codex_sessions_dir: PathBuf,
}

impl ConfigPaths {
    pub fn from_env() -> Result<Self, String> {
        let root = resolve_config_root()?;
        let codex_home = resolve_codex_home()?;
        Ok(Self::from_roots(root, codex_home))
    }

    pub fn from_config_root(root: PathBuf) -> Self {
        let codex_home = root.join("codex-home");
        Self::from_roots(root, codex_home)
    }

    pub fn from_roots(config_root: PathBuf, codex_home: PathBuf) -> Self {
        Self {
            registry_file: config_root.join("agent-auth").join("registry.json"),
            user_scope_file: config_root.join("antigravity").join("credential-user-scope"),
            desktop_singleton_lock: config_root.join("Antigravity").join("SingletonLock"),
            codex_auth_file: codex_home.join("auth.json"),
            codex_accounts_dir: codex_home.join("accounts"),
            codex_sessions_dir: codex_home.join("sessions"),
            codex_home,
        }
    }
}

pub fn resolve_t3_userdata_dir() -> Result<PathBuf, String> {
    if let Ok(dir) = std::env::var("T3_USERDATA") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return Ok(PathBuf::from(profile).join(".t3").join("userdata"));
            }
        }
        Err("Could not determine T3 Code userdata directory (%USERPROFILE% is unset)".into())
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return Ok(PathBuf::from(home).join(".t3").join("userdata"));
            }
        }
        Err("Could not determine T3 Code userdata directory ($HOME is unset)".into())
    }
}

fn resolve_codex_home() -> Result<PathBuf, String> {
    if let Ok(ch) = std::env::var("CODEX_HOME") {
        if !ch.trim().is_empty() {
            return Ok(PathBuf::from(ch));
        }
    }
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return Ok(PathBuf::from(profile).join(".codex"));
            }
        }
        Err("Could not determine Codex directory (%CODEX_HOME% and %USERPROFILE% are unset)".into())
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return Ok(PathBuf::from(home).join(".codex"));
            }
        }
        Err("Could not determine Codex directory ($CODEX_HOME and $HOME are unset)".into())
    }
}

fn resolve_config_root() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return Ok(PathBuf::from(appdata));
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return Ok(PathBuf::from(profile).join("AppData").join("Roaming"));
            }
        }
        Err("Could not determine config directory (%APPDATA% and %USERPROFILE% are unset)".into())
    }

    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return Ok(PathBuf::from(xdg));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return Ok(PathBuf::from(home).join(".config"));
            }
        }
        Err("Could not determine config directory ($XDG_CONFIG_HOME and $HOME are unset)".into())
    }
}

fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let existed = parent.exists();
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
            #[cfg(unix)]
            if !existed {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
            #[cfg(not(unix))]
            let _ = existed;
        }
    }
    Ok(())
}

pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    ensure_parent_dir(path)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{stem}.tmp.{}.{nanos}.{seq}", std::process::id()));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts
        .open(&tmp_path)
        .map_err(|e| format!("Failed to create temp file {}: {e}", tmp_path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write {}: {e}", path.display()));
    }
    drop(file);

    #[cfg(windows)]
    {
        let mut last_err = None;
        for attempt in 0..5 {
            match fs::rename(&tmp_path, path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(format!("Failed to replace {}: {e}", path.display()));
                }
            }
        }
        let _ = fs::remove_file(&tmp_path);
        Err(format!(
            "Failed to replace {}: {}",
            path.display(),
            last_err.unwrap()
        ))
    }

    #[cfg(not(windows))]
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Failed to replace {}: {e}", path.display())
    })
}

pub fn has_cached_quota(accounts: &[AccountRecord]) -> bool {
    if accounts.is_empty() {
        return false;
    }
    let quota_capable: Vec<&AccountRecord> = accounts
        .iter()
        .filter(|a| a.auth_method.as_deref() != Some("apikey"))
        .collect();
    quota_capable.is_empty() || quota_capable.iter().any(|a| a.quota.is_some())
}

pub fn has_stale_accounts(
    accounts: &[AccountRecord],
    ttl_secs: i64,
    now: DateTime<Utc>,
) -> bool {
    accounts.iter().any(|a| {
        a.auth_method.as_deref() != Some("apikey")
            && (a.plan_tier.is_none()
                || a.quota
                    .as_ref()
                    .map(|q| (now - q.fetched_at).num_seconds() > ttl_secs)
                    .unwrap_or(true))
    })
}

pub struct BgRefreshLock {
    path: PathBuf,
    token: String,
}

impl BgRefreshLock {
    /// Atomically acquires a per-target lockfile so concurrent background refreshes deduplicate.
    /// Automatically reclaims locks older than `stale_after_secs` from crashed processes.
    pub fn try_acquire(lock_dir: &Path, target: &str, stale_after_secs: u64) -> Option<Self> {
        let _ = fs::create_dir_all(lock_dir);
        let lock_path = lock_dir.join(format!(".bg-refresh-{target}.lock"));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let token = format!("{}-{nanos}-{seq}", std::process::id());
        for attempt in 0..2 {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&lock_path) {
                Ok(mut f) => {
                    let _ = f.write_all(token.as_bytes());
                    return Some(Self {
                        path: lock_path,
                        token,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt == 0 => {
                    let is_stale = fs::metadata(&lock_path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
                        .map(|age| age.as_secs() >= stale_after_secs)
                        .unwrap_or(false);
                    if is_stale {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                    return None;
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for BgRefreshLock {
    fn drop(&mut self) {
        // Only remove the lockfile if we still own it (protects reclaimed locks)
        if fs::read_to_string(&self.path)
            .map(|s| s.trim() == self.token)
            .unwrap_or(false)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct RegistryFileLock {
    path: PathBuf,
    token: String,
}

impl RegistryFileLock {
    fn acquire(registry_path: &Path) -> Option<Self> {
        let parent = registry_path.parent().unwrap_or_else(|| Path::new("."));
        let _ = fs::create_dir_all(parent);
        let lock_path = parent.join(".registry.lock");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let token = format!("{}-{nanos}-{seq}", std::process::id());

        for _ in 0..80 {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&lock_path) {
                Ok(mut f) => {
                    let _ = f.write_all(token.as_bytes());
                    return Some(Self {
                        path: lock_path,
                        token,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let is_stale = fs::metadata(&lock_path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
                        .map(|age| age.as_secs() >= 10)
                        .unwrap_or(false);
                    if is_stale {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for RegistryFileLock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path)
            .map(|s| s.trim() == self.token)
            .unwrap_or(false)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn load_registry(path: &Path) -> Result<Registry, String> {
    if !path.exists() {
        return Ok(Registry::default());
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read registry {}: {e}", path.display()))?;
    let reg: Registry = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed to parse registry {}: {e}", path.display()))?;
    Ok(reg)
}

pub fn save_registry(path: &Path, reg: &Registry) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = RegistryFileLock::acquire(path);
    let json = serde_json::to_string_pretty(reg)
        .map_err(|e| format!("Failed to serialize registry: {e}"))?;
    atomic_write_private(path, format!("{json}\n").as_bytes())
}

pub fn save_registry_agy(path: &Path, agy: &[AccountRecord]) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = RegistryFileLock::acquire(path);
    let mut reg = load_registry(path)?;
    reg.agy = agy.to_vec();
    let json = serde_json::to_string_pretty(&reg)
        .map_err(|e| format!("Failed to serialize registry: {e}"))?;
    atomic_write_private(path, format!("{json}\n").as_bytes())
}

pub fn save_registry_codex(path: &Path, codex: &[AccountRecord]) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = RegistryFileLock::acquire(path);
    let mut reg = load_registry(path)?;
    reg.codex = codex.to_vec();
    let json = serde_json::to_string_pretty(&reg)
        .map_err(|e| format!("Failed to serialize registry: {e}"))?;
    atomic_write_private(path, format!("{json}\n").as_bytes())
}

fn merge_quota_slice(target: &mut [AccountRecord], updates: &[AccountRecord]) {
    for upd in updates {
        let Some(rec) = target.iter_mut().find(|r| r.id == upd.id) else {
            continue;
        };
        let mut quota_updated = false;
        if let Some(new_q) = &upd.quota {
            let should_take = rec
                .quota
                .as_ref()
                .map(|cur| new_q.fetched_at >= cur.fetched_at)
                .unwrap_or(true);
            if should_take {
                rec.quota = Some(new_q.clone());
                quota_updated = true;
            }
        }
        let take_meta = quota_updated || upd.quota.is_none() || rec.plan_tier.is_none();
        if take_meta {
            if let Some(tier) = &upd.plan_tier {
                rec.plan_tier = Some(tier.clone());
                if matches!(tier.as_str(), "Free" | "Plus" | "Pro") && upd.account_name.is_none() {
                    rec.account_name = None;
                }
            }
            if let Some(name) = &upd.account_name {
                rec.account_name = Some(name.clone());
            }
        }
        if rec.email.starts_with("anon-") && !upd.email.starts_with("anon-") {
            rec.email = upd.email.clone();
        }
    }
}

/// Merges only refreshed quota/tier/workspace metadata by account ID into the latest registry
/// so background/slow refreshes can never clobber concurrent `save`, `remove`, `alias`, or `switch`.
pub fn merge_quota_updates_agy(path: &Path, updates: &[AccountRecord]) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = RegistryFileLock::acquire(path);
    let mut reg = load_registry(path)?;
    merge_quota_slice(&mut reg.agy, updates);
    let json = serde_json::to_string_pretty(&reg)
        .map_err(|e| format!("Failed to serialize registry: {e}"))?;
    atomic_write_private(path, format!("{json}\n").as_bytes())
}

pub fn merge_quota_updates_codex(path: &Path, updates: &[AccountRecord]) -> Result<(), String> {
    let _guard = REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = RegistryFileLock::acquire(path);
    let mut reg = load_registry(path)?;
    merge_quota_slice(&mut reg.codex, updates);
    let json = serde_json::to_string_pretty(&reg)
        .map_err(|e| format!("Failed to serialize registry: {e}"))?;
    atomic_write_private(path, format!("{json}\n").as_bytes())
}

pub fn read_user_scope(path: &Path) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read user scope {}: {e}", path.display()))?;
    Ok(Some(raw))
}

pub fn write_user_scope(path: &Path, scope: Option<&str>) -> Result<(), String> {
    match scope {
        Some(val) => atomic_write_private(path, val.as_bytes()),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Failed to remove {}: {e}", path.display())),
        },
    }
}

pub fn validate_alias(
    alias: &str,
    accounts: &[AccountRecord],
    exclude_id: Option<&str>,
) -> Result<(), String> {
    let trimmed = alias.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err("Alias must be 1 to 32 characters long".into());
    }
    if trimmed.starts_with('.') {
        return Err("Alias cannot start with '.'".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("Alias may only contain letters, digits, '.', '_', or '-'".into());
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Err("Alias cannot be purely numeric (reserved for row numbers)".into());
    }
    let lower = trimmed.to_lowercase();
    for acc in accounts {
        if exclude_id == Some(acc.id.as_str()) {
            continue;
        }
        if acc.alias.as_deref().map(str::to_lowercase).as_deref() == Some(lower.as_str()) {
            return Err(format!(
                "Alias '{trimmed}' is already assigned to {}",
                acc.email
            ));
        }
    }
    Ok(())
}

pub fn resolve_selector(accounts: &[AccountRecord], query: &str) -> Result<usize, String> {
    if accounts.is_empty() {
        return Err("No saved accounts. Run 'agy-auth save' or 'agy-auth login' first.".into());
    }
    let q = query.trim();
    if q.is_empty() {
        return Err("Account selector cannot be empty. Run 'agy-auth list' to view accounts.".into());
    }

    // 1. 1-based row number
    if q.chars().all(|c| c.is_ascii_digit()) {
        let num = q.parse::<usize>().unwrap_or(0);
        if num >= 1 && num <= accounts.len() {
            return Ok(num - 1);
        }
        return Err(format!(
            "Account row '{q}' is out of range (1..={}). Run 'agy-auth list' to view accounts.",
            accounts.len()
        ));
    }

    let q_lower = q.to_lowercase();

    // 2. Exact alias (case-insensitive)
    if let Some(idx) = accounts
        .iter()
        .position(|a| a.alias.as_deref().map(str::to_lowercase).as_deref() == Some(q_lower.as_str()))
    {
        return Ok(idx);
    }

    // 3. Exact email (case-insensitive)
    let email_matches: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter(|(_, a)| a.email.to_lowercase() == q_lower)
        .map(|(i, _)| i)
        .collect();
    if email_matches.len() == 1 {
        return Ok(email_matches[0]);
    } else if email_matches.len() > 1 {
        return Err(format_ambiguous(q, accounts, &email_matches));
    }

    // 4. Unique substring match on alias or email
    let sub_matches: Vec<usize> = accounts
        .iter()
        .enumerate()
        .filter(|(_, a)| {
            a.email.to_lowercase().contains(&q_lower)
                || a.alias
                    .as_deref()
                    .map(|al| al.to_lowercase().contains(&q_lower))
                    .unwrap_or(false)
        })
        .map(|(i, _)| i)
        .collect();

    match sub_matches.len() {
        1 => Ok(sub_matches[0]),
        0 => Err(format!(
            "No account matches '{q}'. Run 'agy-auth list' to view saved accounts."
        )),
        _ => Err(format_ambiguous(q, accounts, &sub_matches)),
    }
}

fn format_ambiguous(query: &str, accounts: &[AccountRecord], indices: &[usize]) -> String {
    let mut msg = format!("Selector '{query}' is ambiguous. Matching accounts:\n");
    for &idx in indices {
        let acc = &accounts[idx];
        let alias = acc.alias.as_deref().unwrap_or("-");
        msg.push_str(&format!("  {:02}  {}  {}\n", idx + 1, alias, acc.email));
    }
    msg.push_str("Use the row number or exact alias to disambiguate.");
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_account(id: &str, email: &str, alias: Option<&str>) -> AccountRecord {
        let now = DateTime::parse_from_rfc3339("2026-12-01T21:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        AccountRecord {
            id: id.into(),
            email: email.into(),
            alias: alias.map(Into::into),
            auth_method: Some("oauth".into()),
            plan_tier: Some("Google AI Pro".into()),
            account_name: None,
            quota: None,
            saved_at: now,
            last_used_at: Some(now),
        }
    }

    #[test]
    fn test_registry_atomic_save_load_and_permissions() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("agent-auth").join("registry.json");

        assert_eq!(load_registry(&path).unwrap(), Registry::default());

        let now = DateTime::parse_from_rfc3339("2026-12-01T21:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut buckets = BTreeMap::new();
        buckets.insert(
            "gemini-5h".to_string(),
            QuotaBucket {
                remaining_fraction: Some(0.91),
                remaining_amount: None,
                reset_time: Some(now),
                reset_in_seconds: Some(3600),
                disabled: false,
            },
        );
        let mut acc = sample_account("alice@gmail.com::oauth", "alice@gmail.com", Some("personal"));
        acc.quota = Some(QuotaSnapshot {
            fetched_at: now,
            buckets,
            reset_credits: None,
            group_models: BTreeMap::new(),
        });
        let codex_acc = sample_account("user-1::acc-1", "alice@gmail.com", Some("main"));
        let reg = Registry {
            version: 2,
            agy: vec![acc],
            codex: vec![codex_acc],
        };

        save_registry(&path, &reg).unwrap();
        let loaded = load_registry(&path).unwrap();
        assert_eq!(loaded, reg);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn test_user_scope_write_and_clear() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("antigravity").join("credential-user-scope");

        assert_eq!(read_user_scope(&path).unwrap(), None);
        write_user_scope(&path, Some("scope-token-1")).unwrap();
        assert_eq!(read_user_scope(&path).unwrap().as_deref(), Some("scope-token-1"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        write_user_scope(&path, None).unwrap();
        assert!(!path.exists());
        write_user_scope(&path, None).unwrap();
    }

    #[test]
    fn test_selector_priority_row_alias_email_substring_and_ambiguous() {
        let accounts = vec![
            sample_account("a1", "alice@gmail.com", Some("personal")),
            sample_account("a2", "alice@company.com", Some("work")),
            sample_account("a3", "bob@dev.io", None),
        ];

        assert_eq!(resolve_selector(&accounts, "1").unwrap(), 0);
        assert_eq!(resolve_selector(&accounts, "02").unwrap(), 1);
        assert_eq!(resolve_selector(&accounts, "WORK").unwrap(), 1);
        assert_eq!(resolve_selector(&accounts, "bob@dev.io").unwrap(), 2);
        assert_eq!(resolve_selector(&accounts, "company").unwrap(), 1);

        let amb = resolve_selector(&accounts, "alice").unwrap_err();
        assert!(amb.contains("01") && amb.contains("02"));
        assert!(resolve_selector(&accounts, "0").is_err());
        assert!(resolve_selector(&accounts, "99").is_err());
        assert!(resolve_selector(&accounts, "nonexistent").is_err());
    }

    #[test]
    fn test_alias_validation() {
        let accounts = vec![
            sample_account("a1", "alice@gmail.com", Some("personal")),
            sample_account("a2", "bob@gmail.com", Some("work")),
        ];

        assert!(validate_alias("work-2_dev.ok", &accounts, None).is_ok());
        assert!(validate_alias("", &accounts, None).is_err());
        assert!(validate_alias(&"a".repeat(33), &accounts, None).is_err());
        assert!(validate_alias("my work", &accounts, None).is_err());
        assert!(validate_alias("01", &accounts, None).is_err());
        assert!(validate_alias("42", &accounts, None).is_err());
        assert!(validate_alias("WORK", &accounts, None).is_err());
        assert!(validate_alias("WORK", &accounts, Some("a2")).is_ok());
    }

    #[test]
    fn test_config_paths_respects_xdg_config_root() {
        let root = PathBuf::from("/tmp/custom-config");
        let codex = PathBuf::from("/tmp/custom-codex");
        let paths = ConfigPaths::from_roots(root.clone(), codex.clone());
        assert_eq!(paths.registry_file, root.join("agent-auth").join("registry.json"));
        assert_eq!(paths.user_scope_file, root.join("antigravity").join("credential-user-scope"));
        assert_eq!(paths.desktop_singleton_lock, root.join("Antigravity").join("SingletonLock"));
        assert_eq!(paths.codex_auth_file, codex.join("auth.json"));
        assert_eq!(paths.codex_accounts_dir, codex.join("accounts"));
        assert_eq!(paths.codex_sessions_dir, codex.join("sessions"));
    }

    #[test]
    fn test_bg_refresh_lock_deduplicates_and_reclaims_stale() {
        let tmp = TempDir::new().unwrap();
        let lock1 = BgRefreshLock::try_acquire(tmp.path(), "agy", 60);
        assert!(lock1.is_some());
        // Second acquire while active must fail cleanly
        assert!(BgRefreshLock::try_acquire(tmp.path(), "agy", 60).is_none());
        // Releasing first lock allows immediate re-acquire
        drop(lock1);
        let lock2 = BgRefreshLock::try_acquire(tmp.path(), "agy", 60);
        assert!(lock2.is_some());
        // With stale_after_secs == 0, an existing lock is reclaimed cleanly
        let lock3 = BgRefreshLock::try_acquire(tmp.path(), "agy", 0);
        assert!(lock3.is_some());
        drop(lock3);
        drop(lock2);
    }

    #[test]
    fn test_swr_cached_and_stale_helpers() {
        let now = Utc::now();
        let mut a = sample_account("a1", "a@example.com", None);
        assert!(!has_cached_quota(std::slice::from_ref(&a)));
        assert!(has_stale_accounts(std::slice::from_ref(&a), 60, now));

        a.quota = Some(QuotaSnapshot {
            fetched_at: now - chrono::Duration::seconds(30),
            buckets: BTreeMap::new(),
            reset_credits: None,
            group_models: BTreeMap::new(),
        });
        assert!(has_cached_quota(std::slice::from_ref(&a)));
        assert!(!has_stale_accounts(std::slice::from_ref(&a), 60, now));

        a.quota.as_mut().unwrap().fetched_at = now - chrono::Duration::seconds(120);
        assert!(has_cached_quota(std::slice::from_ref(&a)));
        assert!(has_stale_accounts(std::slice::from_ref(&a), 60, now));

        // API-key-only account never blocks SWR waiting for quota
        let mut apikey = sample_account("k1", "api-key", None);
        apikey.auth_method = Some("apikey".into());
        assert!(has_cached_quota(std::slice::from_ref(&apikey)));
        assert!(!has_stale_accounts(std::slice::from_ref(&apikey), 60, now));
    }

    #[test]
    fn test_merge_quota_updates_never_resurrects_deleted_or_clobbers_alias_or_new_account() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("registry.json");
        let now = Utc::now();

        let a1 = sample_account("a1", "alice@example.com", Some("old_alias"));
        let a2 = sample_account("a2", "bob@example.com", None);
        save_registry_agy(&path, &[a1.clone(), a2.clone()]).unwrap();

        // Simulate foreground deleting `a2`, renaming `a1` alias -> "new_alias", and adding `a3`
        let mut a1_fg = a1.clone();
        a1_fg.alias = Some("new_alias".into());
        let a3 = sample_account("a3", "carol@example.com", Some("fresh"));
        save_registry_agy(&path, &[a1_fg, a3]).unwrap();

        // Now stale background worker finishes probing old [a1, a2] and merges quotas
        let mut a1_bg = a1;
        a1_bg.plan_tier = Some("Google AI Pro".into());
        a1_bg.quota = Some(QuotaSnapshot {
            fetched_at: now,
            buckets: BTreeMap::new(),
            reset_credits: None,
            group_models: BTreeMap::new(),
        });
        let mut a2_bg = a2;
        a2_bg.quota = Some(QuotaSnapshot {
            fetched_at: now,
            buckets: BTreeMap::new(),
            reset_credits: None,
            group_models: BTreeMap::new(),
        });
        merge_quota_updates_agy(&path, &[a1_bg, a2_bg]).unwrap();

        let loaded = load_registry(&path).unwrap();
        assert_eq!(loaded.agy.len(), 2, "must not resurrect deleted a2 or drop new a3");
        assert!(loaded.agy.iter().all(|a| a.id != "a2"));
        assert!(loaded.agy.iter().any(|a| a.id == "a3"));
        let a1_final = loaded.agy.iter().find(|a| a.id == "a1").unwrap();
        assert_eq!(a1_final.alias.as_deref(), Some("new_alias"));
        assert_eq!(a1_final.plan_tier.as_deref(), Some("Google AI Pro"));
        assert!(a1_final.quota.is_some());
    }
}
