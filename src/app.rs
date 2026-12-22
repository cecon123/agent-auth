use crate::credential::{
    TokenStatus, decode_bundle, encode_bundle, is_unified_credential, parse_credential,
    token_status,
};
use crate::desktop::{DesktopControl, RestartOutcome};
use crate::quota::QuotaProber;
use crate::secret::{
    ACTIVE_LABEL, ACTIVE_LABEL_UNIFIED, ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_USERNAME_UNIFIED,
    MANAGED_SERVICE, Provider, SecretStore, managed_username,
};
use crate::store::{
    AccountRecord, ConfigPaths, QuotaSnapshot, Registry, atomic_write_private, load_registry,
    merge_quota_updates_agy, read_user_scope, resolve_selector, resolve_t3_userdata_dir,
    save_registry_agy, validate_alias, write_user_scope,
};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRefreshMode {
    AutoStale60s,
    Cached,
    RefreshActive,
    RefreshAll,
}

#[derive(Debug, Clone, Serialize)]
pub struct SaveResult {
    pub account: AccountRecord,
    pub row_number: usize,
    pub updated_existing: bool,
    pub quota_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListState {
    pub accounts: Vec<AccountRecord>,
    pub active_id: Option<String>,
    pub unsaved_active_email: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwitchResult {
    pub account: AccountRecord,
    pub row_number: usize,
    pub already_active: bool,
    pub auto_saved_previous: Option<String>,
    pub desktop_running: bool,
    pub desktop_restarted: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RefreshSummary {
    pub refreshed_emails: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoveResult {
    pub removed_emails: Vec<String>,
    pub removed_was_active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub imported: Vec<String>,
    pub updated: Vec<String>,
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportReport {
    pub count: usize,
    pub dir: PathBuf,
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn unique_export_stem(
    acc: &AccountRecord,
    index: usize,
    used_lower: &mut BTreeSet<String>,
) -> String {
    let base = acc.alias.as_deref().unwrap_or(&acc.email);
    let mut stem: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while stem.starts_with('.') {
        stem.remove(0);
    }
    if stem.is_empty() {
        stem = format!("account-{:02}", index + 1);
    }
    if is_windows_reserved_name(&stem) {
        stem = format!("acct-{stem}");
    }
    if used_lower.insert(stem.to_lowercase()) {
        return stem;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{stem}-{n:02}");
        if used_lower.insert(candidate.to_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

pub fn prepare_export_dir(dir: &Path) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to export into symlinked directory: {}",
                dir.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!(
                "Export path exists and is not a directory: {}",
                dir.display()
            ));
        }
        return Ok(());
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Failed to create export directory {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    pub active_email: Option<String>,
    pub active_account: Option<AccountRecord>,
    pub active_row_number: Option<usize>,
    pub active_managed: bool,
    pub token_status: Option<TokenStatus>,
    pub unsaved_quota: Option<QuotaSnapshot>,
    pub unsaved_plan_tier: Option<String>,
    pub total_saved: usize,
    pub desktop_running: bool,
    pub warnings: Vec<String>,
}

pub struct LoginPrep {
    pub previous_active_raw: Option<String>,
    pub previous_was_unified: bool,
    pub previous_user_scope: Option<String>,
    pub previous_account_id: Option<String>,
    pub previous_refresh_hash: Option<String>,
    pub auto_saved_email: Option<String>,
    pub desktop_running: bool,
}

#[derive(Debug, Clone)]
pub enum LoginOutcome {
    Added {
        account: Box<AccountRecord>,
        row_number: usize,
        updated_existing: bool,
        desktop_running: bool,
        desktop_restarted: bool,
        notes: Vec<String>,
    },
    RestoredPrevious {
        email: Option<String>,
    },
    CancelledNoPrevious,
    UnchangedAccount {
        email: String,
    },
}

pub struct App<'a, S: SecretStore, D: DesktopControl, Q: QuotaProber> {
    pub paths: ConfigPaths,
    pub secrets: &'a S,
    pub desktop: &'a D,
    pub prober: &'a Q,
}

fn managed_label(account_id: &str) -> String {
    format!("agent-auth agy profile: {account_id}")
}

fn agy_key(account_id: &str) -> String {
    managed_username(Provider::Agy, account_id)
}

fn read_active_secret_with_slot<S: SecretStore>(
    secrets: &S,
) -> Result<Option<(String, bool)>, String> {
    if let Some(raw) = secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME_UNIFIED)? {
        if !raw.trim().is_empty() {
            return Ok(Some((raw, true)));
        }
    }
    if let Some(raw) = secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME)? {
        if !raw.trim().is_empty() {
            return Ok(Some((raw, false)));
        }
    }
    Ok(None)
}

fn read_active_secret<S: SecretStore>(secrets: &S) -> Result<Option<String>, String> {
    Ok(read_active_secret_with_slot(secrets)?.map(|(raw, _)| raw))
}

fn restore_active_secret<S: SecretStore>(
    secrets: &S,
    raw: &str,
    was_unified: bool,
) -> Result<(), String> {
    if was_unified {
        secrets.set(
            ACTIVE_SERVICE,
            ACTIVE_USERNAME_UNIFIED,
            ACTIVE_LABEL_UNIFIED,
            raw,
        )
    } else {
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, raw)
    }
}

fn write_active_secret<S: SecretStore>(secrets: &S, raw: &str) -> Result<(), String> {
    let has_unified = secrets
        .get(ACTIVE_SERVICE, ACTIVE_USERNAME_UNIFIED)?
        .is_some();
    let has_legacy = secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME)?.is_some();
    if has_unified || is_unified_credential(raw) || !has_legacy {
        secrets.set(
            ACTIVE_SERVICE,
            ACTIVE_USERNAME_UNIFIED,
            ACTIVE_LABEL_UNIFIED,
            raw,
        )?;
        if has_legacy {
            secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, raw)?;
        }
    } else {
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, raw)?;
    }
    Ok(())
}

fn delete_active_secret<S: SecretStore>(secrets: &S) -> Result<(), String> {
    secrets.delete(ACTIVE_SERVICE, ACTIVE_USERNAME_UNIFIED)?;
    secrets.delete(ACTIVE_SERVICE, ACTIVE_USERNAME)?;
    Ok(())
}

struct ActiveSessionGuard<'a, S: SecretStore> {
    secrets: &'a S,
    user_scope_path: &'a std::path::Path,
    original_raw: Option<String>,
    original_was_unified: bool,
    original_scope: Option<String>,
}

impl<'a, S: SecretStore> Drop for ActiveSessionGuard<'a, S> {
    fn drop(&mut self) {
        match &self.original_raw {
            Some(raw) => {
                let _ = restore_active_secret(self.secrets, raw, self.original_was_unified);
            }
            None => {
                let _ = delete_active_secret(self.secrets);
            }
        }
        let _ = write_user_scope(self.user_scope_path, self.original_scope.as_deref());
    }
}

fn sha256_hex_str(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Reads T3 Code `settings.json` and maps `sha256(instanceId)` -> `instanceId` for `driver == driver_name`.
pub fn load_t3_instance_hash_map(
    settings_path: &Path,
    driver_name: &str,
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(raw) = std::fs::read_to_string(settings_path) else {
        return map;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return map;
    };
    let Some(instances) = val.get("providerInstances").and_then(|v| v.as_object()) else {
        return map;
    };
    for (inst_id, cfg) in instances {
        if cfg.get("driver").and_then(|d| d.as_str()) != Some(driver_name) {
            continue;
        }
        if cfg.get("enabled").and_then(|e| e.as_bool()) == Some(false) {
            continue;
        }
        map.insert(sha256_hex_str(inst_id), inst_id.clone());
    }
    map
}

fn find_t3_agy_token_in_profile_dir(profile_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        profile_dir
            .join("antigravity-acp")
            .join("antigravity-oauth-token-unified"),
        profile_dir
            .join("antigravity-acp")
            .join("antigravity-oauth-token"),
        profile_dir
            .join("usage-home")
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token-unified"),
        profile_dir
            .join("usage-home")
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn collect_t3_agy_sources(path: &Path) -> Option<Vec<(PathBuf, Option<String>)>> {
    // Case 1: single T3 profile hash dir containing `antigravity-acp/antigravity-oauth-token`
    if let Some(tok) = find_t3_agy_token_in_profile_dir(path) {
        let dir_hash = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let settings = path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .map(|root| root.join("settings.json"));
        let alias = settings
            .as_deref()
            .and_then(|sp| load_t3_instance_hash_map(sp, "antigravity").remove(dir_hash));
        return Some(vec![(tok, alias)]);
    }

    // Case 2: T3 userdata root (`~/.t3/userdata`) OR `~/.t3/userdata/providers/antigravity`
    let (providers_dir, settings_path) = if path.join("providers").join("antigravity").is_dir() {
        (
            path.join("providers").join("antigravity"),
            path.join("settings.json"),
        )
    } else if path.file_name().and_then(|s| s.to_str()) == Some("antigravity")
        && path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            == Some("providers")
    {
        let root = path
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or_else(|| Path::new(""));
        (path.to_path_buf(), root.join("settings.json"))
    } else {
        // Also detect arbitrary directory whose subdirs contain `antigravity-acp/antigravity-oauth-token`
        let has_nested = std::fs::read_dir(path)
            .ok()?
            .flatten()
            .any(|e| e.path().is_dir() && find_t3_agy_token_in_profile_dir(&e.path()).is_some());
        if !has_nested {
            return None;
        }
        (path.to_path_buf(), path.join("settings.json"))
    };

    let hash_to_id = load_t3_instance_hash_map(&settings_path, "antigravity");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&providers_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    entries.sort();

    let mut sources = Vec::new();
    for dir in entries {
        if let Some(tok) = find_t3_agy_token_in_profile_dir(&dir) {
            let hash = dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let suggested_alias = hash_to_id.get(hash).cloned();
            sources.push((tok, suggested_alias));
        }
    }
    Some(sources)
}

impl<'a, S: SecretStore, D: DesktopControl, Q: QuotaProber> App<'a, S, D, Q> {
    pub fn new(paths: ConfigPaths, secrets: &'a S, desktop: &'a D, prober: &'a Q) -> Self {
        Self {
            paths,
            secrets,
            desktop,
            prober,
        }
    }

    fn read_active(&self) -> Result<Option<(String, Option<String>)>, String> {
        let Some(raw) = read_active_secret(self.secrets)? else {
            return Ok(None);
        };
        let scope = read_user_scope(&self.paths.user_scope_file)?;
        Ok(Some((raw, scope)))
    }

    fn write_active(&self, raw: &str) -> Result<(), String> {
        write_active_secret(self.secrets, raw)
    }

    fn delete_active(&self) -> Result<(), String> {
        delete_active_secret(self.secrets)
    }

    fn upsert_credential_into_store(
        &self,
        reg: &mut Registry,
        raw: &str,
        scope: Option<&str>,
        alias: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(usize, bool), String> {
        let parsed = parse_credential(raw);
        let existing_idx = reg.agy.iter().position(|a| a.id == parsed.account_id);

        if let Some(al) = alias {
            validate_alias(al, &reg.agy, Some(&parsed.account_id))?;
        }

        let bundle = encode_bundle(raw, scope)?;
        self.secrets.set(
            MANAGED_SERVICE,
            &agy_key(&parsed.account_id),
            &managed_label(&parsed.account_id),
            &bundle,
        )?;

        let email = parsed
            .email
            .clone()
            .unwrap_or_else(|| parsed.account_id.clone());

        if let Some(idx) = existing_idx {
            let rec = &mut reg.agy[idx];
            rec.email = email;
            if parsed.auth_method.is_some() {
                rec.auth_method = parsed.auth_method;
            }
            if let Some(al) = alias {
                rec.alias = Some(al.trim().to_owned());
            }
            rec.last_used_at = Some(now);
            Ok((idx, true))
        } else {
            reg.agy.push(AccountRecord {
                id: parsed.account_id,
                email,
                alias: alias.map(|s| s.trim().to_owned()),
                auth_method: parsed.auth_method,
                plan_tier: None,
                account_name: None,
                quota: None,
                saved_at: now,
                last_used_at: Some(now),
            });
            Ok((reg.agy.len() - 1, false))
        }
    }

    fn apply_probe_result_to_record(
        rec: &mut AccountRecord,
        probe: crate::quota::ProbeResult,
    ) -> Option<String> {
        if let Some(tier) = probe.plan_tier {
            rec.plan_tier = Some(tier);
        }
        if let Some(em) = probe.email {
            if rec.email.starts_with("anon-") {
                rec.email = em;
            }
        }
        rec.quota = Some(probe.quota);
        probe.refreshed_credential_raw
    }

    fn apply_probe_to_account(&self, rec: &mut AccountRecord) -> Option<String> {
        if self.prober.supports_isolated_parallel() {
            // Always refresh tier alongside quota (runs concurrently with /usage) so plan
            // upgrades/expirations (e.g. Google AI Pro -> Starter Quota) reflect immediately.
            let need_tier = true;
            let cred_opt = self
                .read_active()
                .ok()
                .flatten()
                .and_then(|(raw, scope)| {
                    (parse_credential(&raw).account_id == rec.id).then_some((raw, scope))
                })
                .or_else(|| {
                    self.secrets
                        .get(MANAGED_SERVICE, &agy_key(&rec.id))
                        .ok()
                        .flatten()
                        .and_then(|b| decode_bundle(&b).ok())
                        .map(|b| (b.credential_raw, b.user_scope))
                });

            if let Some((cred_raw, user_scope)) = cred_opt {
                return match self.prober.probe_credential(&cred_raw, need_tier) {
                    Ok(probe) => {
                        if let Some(updated_raw) = Self::apply_probe_result_to_record(rec, probe) {
                            if parse_credential(&updated_raw).account_id == rec.id {
                                if let Ok(bundle) =
                                    encode_bundle(&updated_raw, user_scope.as_deref())
                                {
                                    let _ = self.secrets.set(
                                        MANAGED_SERVICE,
                                        &agy_key(&rec.id),
                                        &managed_label(&rec.id),
                                        &bundle,
                                    );
                                }
                            }
                        }
                        None
                    }
                    Err(err) => Some(err),
                };
            }
        }

        match self.prober.probe_active() {
            Ok(probe) => {
                Self::apply_probe_result_to_record(rec, probe);
                None
            }
            Err(err) => Some(err),
        }
    }

    fn refresh_indices_isolated_parallel(
        &self,
        reg: &mut Registry,
        indices: &[usize],
        active_pair: Option<&(String, Option<String>)>,
    ) -> (Vec<String>, Vec<String>) {
        struct ProbeJob {
            idx: usize,
            acc_id: String,
            email: String,
            need_tier: bool,
            cred: Option<(String, Option<String>)>,
            pre_err: Option<String>,
        }

        let active_id = active_pair.map(|(raw, _)| parse_credential(raw).account_id);
        let jobs: Vec<ProbeJob> = indices
            .iter()
            .map(|&idx| {
                let acc = &reg.agy[idx];
                // Always probe tier concurrently with usage so expired Pro plans never stay stale
                let need_tier = true;
                if active_id.as_deref() == Some(acc.id.as_str()) {
                    if let Some((raw, scope)) = active_pair {
                        return ProbeJob {
                            idx,
                            acc_id: acc.id.clone(),
                            email: acc.email.clone(),
                            need_tier,
                            cred: Some((raw.clone(), scope.clone())),
                            pre_err: None,
                        };
                    }
                }
                match self.secrets.get(MANAGED_SERVICE, &agy_key(&acc.id)) {
                    Ok(Some(bundle_raw)) => match decode_bundle(&bundle_raw) {
                        Ok(b) => ProbeJob {
                            idx,
                            acc_id: acc.id.clone(),
                            email: acc.email.clone(),
                            need_tier,
                            cred: Some((b.credential_raw, b.user_scope)),
                            pre_err: None,
                        },
                        Err(e) => ProbeJob {
                            idx,
                            acc_id: acc.id.clone(),
                            email: acc.email.clone(),
                            need_tier: false,
                            cred: None,
                            pre_err: Some(e),
                        },
                    },
                    Ok(None) => ProbeJob {
                        idx,
                        acc_id: acc.id.clone(),
                        email: acc.email.clone(),
                        need_tier: false,
                        cred: None,
                        pre_err: Some("missing from OS keyring".into()),
                    },
                    Err(e) => ProbeJob {
                        idx,
                        acc_id: acc.id.clone(),
                        email: acc.email.clone(),
                        need_tier: false,
                        cred: None,
                        pre_err: Some(e),
                    },
                }
            })
            .collect();

        let mut refreshed_emails = Vec::new();
        let mut warnings = Vec::new();

        type ProbeJobResult = (
            usize,
            String,
            String,
            Option<String>,
            Result<crate::quota::ProbeResult, String>,
        );

        // Bounded concurrency (max 5 parallel `agy` processes) to keep CPU/RAM predictable
        for chunk in jobs.chunks(5) {
            let chunk_results: Vec<ProbeJobResult> =
                std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(chunk.len());
                    for job in chunk {
                        if let Some(err) = &job.pre_err {
                            handles.push((
                                job.idx,
                                job.acc_id.clone(),
                                job.email.clone(),
                                None,
                                None,
                                Some(err.clone()),
                            ));
                            continue;
                        }
                        let Some((cred_raw, user_scope)) = &job.cred else {
                            continue;
                        };
                        let prober = self.prober;
                        let raw_clone = cred_raw.clone();
                        let need_tier = job.need_tier;
                        let h = s.spawn(move || prober.probe_credential(&raw_clone, need_tier));
                        handles.push((
                            job.idx,
                            job.acc_id.clone(),
                            job.email.clone(),
                            user_scope.clone(),
                            Some(h),
                            None,
                        ));
                    }

                    let mut out = Vec::with_capacity(handles.len());
                    for (idx, acc_id, email, scope, handle, pre_err) in handles {
                        if let Some(e) = pre_err {
                            out.push((idx, acc_id, email, scope, Err(e)));
                        } else if let Some(h) = handle {
                            let res = match h.join() {
                                Ok(r) => r,
                                Err(_) => Err("Antigravity probe worker panicked".into()),
                            };
                            out.push((idx, acc_id, email, scope, res));
                        }
                    }
                    out
                });

            for (idx, acc_id, email, user_scope, res) in chunk_results {
                match res {
                    Ok(probe) => {
                        if let Some(updated_raw) =
                            Self::apply_probe_result_to_record(&mut reg.agy[idx], probe)
                        {
                            if parse_credential(&updated_raw).account_id == acc_id {
                                if let Ok(bundle) = encode_bundle(&updated_raw, user_scope.as_deref()) {
                                    let _ = self.secrets.set(
                                        MANAGED_SERVICE,
                                        &agy_key(&acc_id),
                                        &managed_label(&acc_id),
                                        &bundle,
                                    );
                                }
                            }
                        }
                        refreshed_emails.push(email);
                    }
                    Err(e) => warnings.push(format!("{email}: {e}")),
                }
            }
        }

        (refreshed_emails, warnings)
    }

    fn handle_desktop_after_change(
        &self,
        restart: bool,
        notes: &mut Vec<String>,
    ) -> Result<(bool, bool), String> {
        let running = self.desktop.detect_pid().is_some();
        if restart {
            match self.desktop.restart_if_running()? {
                RestartOutcome::Restarted(new_pid) => {
                    notes.push(format!(
                        "Restarted Antigravity Desktop cleanly (pid {new_pid})."
                    ));
                    Ok((true, true))
                }
                RestartOutcome::NotRunning => {
                    notes.push("Antigravity Desktop is not running; skipping restart.".into());
                    Ok((false, false))
                }
                RestartOutcome::TimedOut(pid) => {
                    notes.push(format!(
                        "Warning: Antigravity Desktop (pid {pid}) did not exit within 5s; please restart it manually."
                    ));
                    Ok((true, false))
                }
            }
        } else {
            if running {
                notes.push(
                    "Antigravity Desktop is running — restart it (or re-run with --restart) to apply the new account.".into(),
                );
            }
            Ok((running, false))
        }
    }

    pub fn save_current(
        &self,
        alias: Option<&str>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<SaveResult, String> {
        let (raw, scope) = self.read_active()?.ok_or_else(|| {
            "No active Antigravity session found in OS keyring. Sign in via 'agy' or 'agy-auth login' first.".to_string()
        })?;
        let mut reg = load_registry(&self.paths.registry_file)?;
        let (idx, updated_existing) =
            self.upsert_credential_into_store(&mut reg, &raw, scope.as_deref(), alias, now)?;
        // Persist registry immediately before running slow quota probe so keyring & registry stay in sync on Ctrl+C
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;

        let quota_warning = if fetch_quota {
            let warn = self.apply_probe_to_account(&mut reg.agy[idx]);
            if warn.is_none() {
                merge_quota_updates_agy(&self.paths.registry_file, &reg.agy[idx..=idx])?;
            }
            warn
        } else {
            None
        };

        Ok(SaveResult {
            account: reg.agy[idx].clone(),
            row_number: idx + 1,
            updated_existing,
            quota_warning,
        })
    }

    pub fn list_state(
        &self,
        refresh_mode: ListRefreshMode,
        force: bool,
        now: DateTime<Utc>,
    ) -> Result<ListState, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let active = self.read_active()?;
        let active_parsed = active.as_ref().map(|(raw, _)| parse_credential(raw));
        let active_id = active_parsed.as_ref().map(|p| p.account_id.clone());

        let mut warnings = Vec::new();
        let active_idx = active_id
            .as_ref()
            .and_then(|aid| reg.agy.iter().position(|a| &a.id == aid));

        match refresh_mode {
            ListRefreshMode::Cached => {}
            ListRefreshMode::AutoStale60s => {
                if self.prober.supports_isolated_parallel() {
                    let stale_indices: Vec<usize> = reg
                        .agy
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| {
                            a.quota
                                .as_ref()
                                .map(|q| now - q.fetched_at > Duration::seconds(180))
                                .unwrap_or(true)
                        })
                        .map(|(i, _)| i)
                        .collect();
                    if !stale_indices.is_empty() {
                        let (refreshed, warns) = self.refresh_indices_isolated_parallel(
                            &mut reg,
                            &stale_indices,
                            active.as_ref(),
                        );
                        if !refreshed.is_empty() {
                            merge_quota_updates_agy(&self.paths.registry_file, &reg.agy)?;
                        }
                        warnings.extend(warns);
                    }
                } else if let Some(idx) = active_idx {
                    let is_stale = reg.agy[idx]
                        .quota
                        .as_ref()
                        .map(|q| now - q.fetched_at > Duration::seconds(180))
                        .unwrap_or(true);
                    if is_stale {
                        if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                            warnings.push(w);
                        } else {
                            merge_quota_updates_agy(&self.paths.registry_file, &reg.agy[idx..=idx])?;
                        }
                    }
                }
            }
            ListRefreshMode::RefreshActive => {
                if self.prober.supports_isolated_parallel() && !reg.agy.is_empty() {
                    let all_indices: Vec<usize> = (0..reg.agy.len()).collect();
                    let (refreshed, warns) = self.refresh_indices_isolated_parallel(
                        &mut reg,
                        &all_indices,
                        active.as_ref(),
                    );
                    if !refreshed.is_empty() {
                        merge_quota_updates_agy(&self.paths.registry_file, &reg.agy)?;
                    }
                    warnings.extend(warns);
                } else if let Some(idx) = active_idx {
                    if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                        warnings.push(w);
                    } else {
                        merge_quota_updates_agy(&self.paths.registry_file, &reg.agy[idx..=idx])?;
                    }
                }
            }
            ListRefreshMode::RefreshAll => {
                if !reg.agy.is_empty() {
                    let summary = self.refresh(None, true, force, now)?;
                    warnings.extend(summary.warnings);
                    reg = load_registry(&self.paths.registry_file)?;
                }
            }
        }

        let unsaved_active_email = if active_idx.is_none() {
            active_parsed.map(|p| p.email.unwrap_or(p.account_id))
        } else {
            None
        };

        Ok(ListState {
            accounts: reg.agy,
            active_id,
            unsaved_active_email,
            warnings,
        })
    }

    pub fn switch_to(
        &self,
        query: &str,
        restart: bool,
        refresh: bool,
        now: DateTime<Utc>,
    ) -> Result<SwitchResult, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let target_idx = resolve_selector(&reg.agy, query)?;
        let target_id = reg.agy[target_idx].id.clone();
        let target_email = reg.agy[target_idx].email.clone();

        // Read & validate target keyring bundle BEFORE mutating anything!
        let target_bundle_raw = self
            .secrets
            .get(MANAGED_SERVICE, &agy_key(&target_id))?
            .ok_or_else(|| {
                format!(
                    "Account '{target_email}' is missing from the OS keyring. Remove it with 'agent-auth agy remove {query}' or re-save it."
                )
            })?;
        let target_bundle = decode_bundle(&target_bundle_raw)?;

        let mut notes = Vec::new();
        let mut auto_saved_previous = None;

        if let Some((active_raw, active_scope)) = self.read_active()? {
            let active_parsed = parse_credential(&active_raw);
            if active_parsed.account_id == target_id {
                // Still sync latest refreshed token into target's managed keyring entry
                let synced = encode_bundle(&active_raw, active_scope.as_deref())?;
                self.secrets.set(
                    MANAGED_SERVICE,
                    &agy_key(&target_id),
                    &managed_label(&target_id),
                    &synced,
                )?;
                if refresh {
                    if let Some(w) = self.apply_probe_to_account(&mut reg.agy[target_idx]) {
                        notes.push(format!("Quota refresh warning: {w}"));
                    } else {
                        merge_quota_updates_agy(
                            &self.paths.registry_file,
                            &reg.agy[target_idx..=target_idx],
                        )?;
                    }
                }
                let (desktop_running, desktop_restarted) =
                    self.handle_desktop_after_change(restart, &mut notes)?;
                return Ok(SwitchResult {
                    account: reg.agy[target_idx].clone(),
                    row_number: target_idx + 1,
                    already_active: true,
                    auto_saved_previous: None,
                    desktop_running,
                    desktop_restarted,
                    notes,
                });
            }

            // Preserve outgoing active account (sync refreshed token or auto-save if unmanaged)
            if let Some(existing_idx) = reg
                .agy
                .iter()
                .position(|a| a.id == active_parsed.account_id)
            {
                let synced = encode_bundle(&active_raw, active_scope.as_deref())?;
                self.secrets.set(
                    MANAGED_SERVICE,
                    &agy_key(&active_parsed.account_id),
                    &managed_label(&active_parsed.account_id),
                    &synced,
                )?;
                reg.agy[existing_idx].last_used_at = Some(now);
            } else {
                let (saved_idx, _) = self.upsert_credential_into_store(
                    &mut reg,
                    &active_raw,
                    active_scope.as_deref(),
                    None,
                    now,
                )?;
                let saved_email = reg.agy[saved_idx].email.clone();
                notes.push(format!(
                    "Auto-saved previously unmanaged active account ({saved_email}) as row {:02}.",
                    saved_idx + 1
                ));
                auto_saved_previous = Some(saved_email);
            }
        }

        // Write target credential to active slot
        self.write_active(&target_bundle.credential_raw)?;
        write_user_scope(
            &self.paths.user_scope_file,
            target_bundle.user_scope.as_deref(),
        )?;

        reg.agy[target_idx].last_used_at = Some(now);
        // Persist registry immediately after activating target (before slow quota probe)
        // so an auto-saved unmanaged previous account is never orphaned on Ctrl+C.
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;
        if refresh {
            if let Some(w) = self.apply_probe_to_account(&mut reg.agy[target_idx]) {
                notes.push(format!("Quota refresh warning: {w}"));
            } else {
                merge_quota_updates_agy(
                    &self.paths.registry_file,
                    &reg.agy[target_idx..=target_idx],
                )?;
            }
        }

        let (desktop_running, desktop_restarted) =
            self.handle_desktop_after_change(restart, &mut notes)?;

        Ok(SwitchResult {
            account: reg.agy[target_idx].clone(),
            row_number: target_idx + 1,
            already_active: false,
            auto_saved_previous,
            desktop_running,
            desktop_restarted,
            notes,
        })
    }

    pub fn switch_next(
        &self,
        restart: bool,
        refresh: bool,
        now: DateTime<Utc>,
    ) -> Result<SwitchResult, String> {
        let reg = load_registry(&self.paths.registry_file)?;
        if reg.agy.is_empty() {
            return Err("No saved Antigravity accounts. Run 'agent-auth agy save' or 'agent-auth agy login' first.".into());
        }
        let next_idx = match self.read_active()? {
            Some((raw, _)) => {
                let active_id = parse_credential(&raw).account_id;
                match reg.agy.iter().position(|a| a.id == active_id) {
                    Some(idx) => (idx + 1) % reg.agy.len(),
                    None => 0,
                }
            }
            None => 0,
        };
        let row_query = (next_idx + 1).to_string();
        self.switch_to(&row_query, restart, refresh, now)
    }

    pub fn refresh(
        &self,
        query: Option<&str>,
        all: bool,
        force: bool,
        now: DateTime<Utc>,
    ) -> Result<RefreshSummary, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if reg.agy.is_empty() {
            return Err("No saved Antigravity accounts to refresh. Run 'agent-auth agy save' or 'agent-auth agy login' first.".into());
        }

        let active = self.read_active()?;
        let active_id = active
            .as_ref()
            .map(|(raw, _)| parse_credential(raw).account_id);

        let target_indices: Vec<usize> = if all {
            (0..reg.agy.len()).collect()
        } else if let Some(q) = query {
            vec![resolve_selector(&reg.agy, q)?]
        } else {
            let aid = active_id.as_deref().ok_or_else(|| {
                "No active Antigravity session to refresh. Pass a selector or '--all'.".to_string()
            })?;
            let idx = reg
                .agy
                .iter()
                .position(|a| a.id == aid)
                .ok_or_else(|| {
                    "Active session is not saved yet. Run 'agent-auth agy save' first.".to_string()
                })?;
            vec![idx]
        };

        if self.prober.supports_isolated_parallel() {
            let (refreshed_emails, warnings) = self.refresh_indices_isolated_parallel(
                &mut reg,
                &target_indices,
                active.as_ref(),
            );
            let _ = now;
            if !refreshed_emails.is_empty() {
                merge_quota_updates_agy(&self.paths.registry_file, &reg.agy)?;
            }
            return Ok(RefreshSummary {
                refreshed_emails,
                warnings,
            });
        }

        let needs_inactive_swap = target_indices
            .iter()
            .any(|&i| Some(reg.agy[i].id.as_str()) != active_id.as_deref());

        if needs_inactive_swap && self.desktop.detect_pid().is_some() && !force {
            return Err(
                "Antigravity Desktop is currently running; refreshing inactive accounts temporarily swaps the shared OS keyring. Close Desktop first or re-run with --force.".into()
            );
        }

        let mut refreshed_emails = Vec::new();
        let mut warnings = Vec::new();

        // First probe active account directly if included (zero swap)
        for &idx in &target_indices {
            if Some(reg.agy[idx].id.as_str()) == active_id.as_deref() {
                if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                    warnings.push(format!("{}: {w}", reg.agy[idx].email));
                } else {
                    refreshed_emails.push(reg.agy[idx].email.clone());
                }
            }
        }

        // Probe inactive accounts under an RAII rollback guard
        if needs_inactive_swap {
            let original_was_unified = read_active_secret_with_slot(self.secrets)?
                .map(|(_, u)| u)
                .unwrap_or(false);
            let (orig_raw, orig_scope) = match active {
                Some((r, s)) => (Some(r), s),
                None => (None, None),
            };
            let _guard = ActiveSessionGuard {
                secrets: self.secrets,
                user_scope_path: &self.paths.user_scope_file,
                original_raw: orig_raw,
                original_was_unified,
                original_scope: orig_scope,
            };

            for &idx in &target_indices {
                if Some(reg.agy[idx].id.as_str()) == active_id.as_deref() {
                    continue;
                }
                let acc_id = reg.agy[idx].id.clone();
                let acc_email = reg.agy[idx].email.clone();
                let bundle_raw = match self.secrets.get(MANAGED_SERVICE, &agy_key(&acc_id))? {
                    Some(b) => b,
                    None => {
                        warnings.push(format!("{acc_email}: missing from OS keyring"));
                        continue;
                    }
                };
                let bundle = match decode_bundle(&bundle_raw) {
                    Ok(b) => b,
                    Err(e) => {
                        warnings.push(format!("{acc_email}: {e}"));
                        continue;
                    }
                };

                self.write_active(&bundle.credential_raw)?;
                write_user_scope(&self.paths.user_scope_file, bundle.user_scope.as_deref())?;

                if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                    warnings.push(format!("{acc_email}: {w}"));
                } else {
                    refreshed_emails.push(acc_email);
                }

                // Sync back any refreshed token `agy` may have written during the probe
                if let Some((latest_raw, latest_scope)) = self.read_active()? {
                    if parse_credential(&latest_raw).account_id == acc_id {
                        let synced = encode_bundle(&latest_raw, latest_scope.as_deref())?;
                        let _ = self.secrets.set(
                            MANAGED_SERVICE,
                            &agy_key(&acc_id),
                            &managed_label(&acc_id),
                            &synced,
                        );
                    }
                }
            }
            // `_guard` drops here and restores original active credential + user_scope!
        }

        let _ = now;
        merge_quota_updates_agy(&self.paths.registry_file, &reg.agy)?;
        Ok(RefreshSummary {
            refreshed_emails,
            warnings,
        })
    }

    pub fn remove(&self, queries: &[String], all: bool) -> Result<RemoveResult, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if reg.agy.is_empty() {
            return Err("No saved Antigravity accounts to remove.".into());
        }

        let active_id = self
            .read_active()?
            .map(|(raw, _)| parse_credential(&raw).account_id);

        let indices: BTreeSet<usize> = if all {
            (0..reg.agy.len()).collect()
        } else {
            let mut set = BTreeSet::new();
            for q in queries {
                set.insert(resolve_selector(&reg.agy, q)?);
            }
            set
        };

        let mut removed_ids = Vec::new();
        let mut removed_emails = Vec::new();
        let mut removed_was_active = false;

        // Delete in descending index order so Vec::remove doesn't shift remaining indices
        for &idx in indices.iter().rev() {
            let acc = reg.agy.remove(idx);
            if active_id.as_deref() == Some(acc.id.as_str()) {
                removed_was_active = true;
            }
            removed_ids.push(acc.id);
            removed_emails.push(acc.email);
        }
        removed_emails.reverse();

        // Persist registry BEFORE deleting keyring entries so partial keyring failures
        // never leave broken zombie records pointing at deleted secrets.
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;
        for id in removed_ids {
            self.secrets.delete(MANAGED_SERVICE, &agy_key(&id))?;
        }
        Ok(RemoveResult {
            removed_emails,
            removed_was_active,
        })
    }

    pub fn set_alias(&self, query: &str, alias: &str) -> Result<AccountRecord, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let idx = resolve_selector(&reg.agy, query)?;
        let id = reg.agy[idx].id.clone();
        validate_alias(alias, &reg.agy, Some(&id))?;
        reg.agy[idx].alias = Some(alias.trim().to_owned());
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;
        Ok(reg.agy[idx].clone())
    }

    pub fn clear_alias(&self, query: &str) -> Result<AccountRecord, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let idx = resolve_selector(&reg.agy, query)?;
        reg.agy[idx].alias = None;
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;
        Ok(reg.agy[idx].clone())
    }

    pub fn status(&self, cached: bool, now: DateTime<Utc>) -> Result<StatusReport, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let desktop_running = self.desktop.detect_pid().is_some();
        let mut warnings = Vec::new();

        let Some((active_raw, _)) = self.read_active()? else {
            return Ok(StatusReport {
                active_email: None,
                active_account: None,
                active_row_number: None,
                active_managed: false,
                token_status: None,
                unsaved_quota: None,
                unsaved_plan_tier: None,
                total_saved: reg.agy.len(),
                desktop_running,
                warnings,
            });
        };

        let parsed = parse_credential(&active_raw);
        let t_status = token_status(&parsed, now);
        let email = parsed.email.unwrap_or_else(|| parsed.account_id.clone());

        if let Some(idx) = reg.agy.iter().position(|a| a.id == parsed.account_id) {
            if !cached {
                let is_stale = reg.agy[idx]
                    .quota
                    .as_ref()
                    .map(|q| now - q.fetched_at > Duration::seconds(180))
                    .unwrap_or(true);
                if is_stale {
                    if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                        warnings.push(w);
                    } else {
                        merge_quota_updates_agy(&self.paths.registry_file, &reg.agy[idx..=idx])?;
                    }
                }
            }
            return Ok(StatusReport {
                active_email: Some(reg.agy[idx].email.clone()),
                active_account: Some(reg.agy[idx].clone()),
                active_row_number: Some(idx + 1),
                active_managed: true,
                token_status: Some(t_status),
                unsaved_quota: None,
                unsaved_plan_tier: None,
                total_saved: reg.agy.len(),
                desktop_running,
                warnings,
            });
        }

        let (unsaved_plan_tier, unsaved_quota) = if !cached {
            let probe_res = if self.prober.supports_isolated_parallel() {
                self.prober.probe_credential(&active_raw, true)
            } else {
                self.prober.probe_active()
            };
            match probe_res {
                Ok(p) => (p.plan_tier, Some(p.quota)),
                Err(w) => {
                    warnings.push(w);
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        Ok(StatusReport {
            active_email: Some(email),
            active_account: None,
            active_row_number: None,
            active_managed: false,
            token_status: Some(t_status),
            unsaved_quota,
            unsaved_plan_tier,
            total_saved: reg.agy.len(),
            desktop_running,
            warnings,
        })
    }

    pub fn prepare_login(&self, alias: Option<&str>, now: DateTime<Utc>) -> Result<LoginPrep, String> {
        // Validate alias upfront BEFORE mutating keyring or launching browser sign-in
        if let Some(al) = alias {
            let reg = load_registry(&self.paths.registry_file)?;
            validate_alias(al, &reg.agy, None)?;
        }

        let desktop_running = self.desktop.detect_pid().is_some();
        let active_with_slot = read_active_secret_with_slot(self.secrets)?;
        let active_scope = if active_with_slot.is_some() {
            read_user_scope(&self.paths.user_scope_file)?
        } else {
            None
        };

        let mut previous_active_raw = None;
        let mut previous_was_unified = false;
        let mut previous_user_scope = None;
        let mut previous_account_id = None;
        let mut previous_refresh_hash = None;
        let mut auto_saved_email = None;

        if let Some((raw, was_unified)) = active_with_slot {
            let scope = active_scope;
            let parsed = parse_credential(&raw);
            let mut reg = load_registry(&self.paths.registry_file)?;
            let (idx, existed) =
                self.upsert_credential_into_store(&mut reg, &raw, scope.as_deref(), None, now)?;
            save_registry_agy(&self.paths.registry_file, &reg.agy)?;
            if !existed {
                auto_saved_email = Some(reg.agy[idx].email.clone());
            }
            previous_account_id = Some(parsed.account_id);
            previous_refresh_hash = parsed.refresh_token_hash;
            previous_active_raw = Some(raw);
            previous_was_unified = was_unified;
            previous_user_scope = scope;
        }

        self.delete_active()?;
        write_user_scope(&self.paths.user_scope_file, None)?;

        Ok(LoginPrep {
            previous_active_raw,
            previous_was_unified,
            previous_user_scope,
            previous_account_id,
            previous_refresh_hash,
            auto_saved_email,
            desktop_running,
        })
    }

    pub fn restore_login(&self, prep: &LoginPrep) -> Result<(), String> {
        if let Some(prev_raw) = &prep.previous_active_raw {
            restore_active_secret(self.secrets, prev_raw, prep.previous_was_unified)?;
            write_user_scope(
                &self.paths.user_scope_file,
                prep.previous_user_scope.as_deref(),
            )?;
        }
        Ok(())
    }

    pub fn validate_login_alias(&self, alias: Option<&str>) -> Result<(), String> {
        if let Some(al) = alias {
            let reg = load_registry(&self.paths.registry_file)?;
            validate_alias(al, &reg.agy, None)?;
        }
        Ok(())
    }

    pub fn complete_isolated_login(
        &self,
        new_cred_raw: &str,
        plan_tier: Option<String>,
        alias: Option<&str>,
        restart: bool,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<LoginOutcome, String> {
        let new_parsed = parse_credential(new_cred_raw);
        let mut reg = load_registry(&self.paths.registry_file)?;
        let mut notes = Vec::new();

        // Preserve outgoing active account before activating the newly signed-in account
        if let Some((prev_raw, prev_scope)) = self.read_active()? {
            let prev_parsed = parse_credential(&prev_raw);
            if prev_parsed.account_id != new_parsed.account_id {
                let (prev_idx, existed) = self.upsert_credential_into_store(
                    &mut reg,
                    &prev_raw,
                    prev_scope.as_deref(),
                    None,
                    now,
                )?;
                if !existed {
                    notes.push(format!(
                        "Auto-saved previous active Antigravity account ({}) as row {:02}.",
                        reg.agy[prev_idx].email,
                        prev_idx + 1
                    ));
                }
            }
        }

        let (idx, updated_existing) =
            self.upsert_credential_into_store(&mut reg, new_cred_raw, None, alias, now)?;
        if let Some(tier) = plan_tier {
            reg.agy[idx].plan_tier = Some(tier);
        }
        // Persist registry BEFORE probing quota or touching active keyring
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;

        // Activate newly logged-in account in OS keyring
        self.write_active(new_cred_raw)?;
        write_user_scope(&self.paths.user_scope_file, None)?;

        if fetch_quota {
            if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                notes.push(format!("Quota refresh note: {w}"));
            } else {
                merge_quota_updates_agy(&self.paths.registry_file, &reg.agy[idx..=idx])?;
            }
        }

        let (desktop_running, desktop_restarted) =
            self.handle_desktop_after_change(restart, &mut notes)?;

        Ok(LoginOutcome::Added {
            account: Box::new(reg.agy[idx].clone()),
            row_number: idx + 1,
            updated_existing,
            desktop_running,
            desktop_restarted,
            notes,
        })
    }

    pub fn finish_login(
        &self,
        prep: LoginPrep,
        alias: Option<&str>,
        restart: bool,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<LoginOutcome, String> {
        let Some((new_raw, new_scope)) = self.read_active()? else {
            // Cancelled before completing login -> restore previous session
            if let Some(prev_raw) = prep.previous_active_raw {
                let prev_email = parse_credential(&prev_raw).email;
                restore_active_secret(self.secrets, &prev_raw, prep.previous_was_unified)?;
                write_user_scope(
                    &self.paths.user_scope_file,
                    prep.previous_user_scope.as_deref(),
                )?;
                return Ok(LoginOutcome::RestoredPrevious { email: prev_email });
            }
            return Ok(LoginOutcome::CancelledNoPrevious);
        };

        let parsed = parse_credential(&new_raw);
        let same_account_and_refresh = prep.previous_account_id.as_deref()
            == Some(parsed.account_id.as_str())
            && prep.previous_refresh_hash.is_some()
            && prep.previous_refresh_hash == parsed.refresh_token_hash;

        if same_account_and_refresh {
            // Desktop likely refreshed the old account in the background during an aborted login
            let mut reg = load_registry(&self.paths.registry_file)?;
            let (idx, _) = self.upsert_credential_into_store(
                &mut reg,
                &new_raw,
                new_scope.as_deref(),
                None, // Do NOT clobber existing alias!
                now,
            )?;
            save_registry_agy(&self.paths.registry_file, &reg.agy)?;
            return Ok(LoginOutcome::UnchangedAccount {
                email: reg.agy[idx].email.clone(),
            });
        }

        let mut reg = load_registry(&self.paths.registry_file)?;
        let (idx, updated_existing) = self.upsert_credential_into_store(
            &mut reg,
            &new_raw,
            new_scope.as_deref(),
            alias,
            now,
        )?;
        // Persist registry immediately before running slow quota probe so keyring & registry stay in sync
        save_registry_agy(&self.paths.registry_file, &reg.agy)?;

        let mut notes = Vec::new();
        if fetch_quota {
            if let Some(w) = self.apply_probe_to_account(&mut reg.agy[idx]) {
                notes.push(format!("Quota refresh warning: {w}"));
            } else {
                merge_quota_updates_agy(&self.paths.registry_file, &reg.agy[idx..=idx])?;
            }
        }

        let (desktop_running, desktop_restarted) =
            self.handle_desktop_after_change(restart, &mut notes)?;

        Ok(LoginOutcome::Added {
            account: Box::new(reg.agy[idx].clone()),
            row_number: idx + 1,
            updated_existing,
            desktop_running,
            desktop_restarted,
            notes,
        })
    }

    pub fn import_path(
        &self,
        path: Option<&Path>,
        from_t3: bool,
        alias: Option<&str>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<ImportReport, String> {
        let target_path = match path {
            Some(p) => p.to_path_buf(),
            None => resolve_t3_userdata_dir()?,
        };
        if !target_path.exists() {
            if from_t3 || path.is_none() {
                return Err(format!(
                    "T3 Code userdata directory not found at {}. Pass a path or set T3_USERDATA.",
                    target_path.display()
                ));
            }
            return Err(format!(
                "Import path does not exist: {}",
                target_path.display()
            ));
        }

        let mut reg = load_registry(&self.paths.registry_file)?;
        let mut report = ImportReport {
            imported: Vec::new(),
            updated: Vec::new(),
            skipped: Vec::new(),
            warnings: Vec::new(),
        };

        let single_file = target_path.is_file();
        let sources: Vec<(PathBuf, Option<String>)> = if single_file {
            vec![(target_path.clone(), alias.map(ToOwned::to_owned))]
        } else if let Some(t3_sources) = collect_t3_agy_sources(&target_path) {
            if t3_sources.is_empty() {
                return Err(format!(
                    "No signed-in T3 Code Antigravity profiles found under {}.",
                    target_path.display()
                ));
            }
            t3_sources
        } else if from_t3 || path.is_none() {
            return Err(format!(
                "No T3 Code Antigravity profiles found under {}.",
                target_path.display()
            ));
        } else {
            let mut list: Vec<PathBuf> = std::fs::read_dir(&target_path)
                .map_err(|e| format!("Failed to read directory {}: {e}", target_path.display()))?
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .map(|e| e.eq_ignore_ascii_case("json"))
                            .unwrap_or(false)
                        && p.file_name().and_then(|s| s.to_str()) != Some("registry.json")
                })
                .collect();
            list.sort();
            list.into_iter().map(|p| (p, None)).collect()
        };

        let mut touched_indices = BTreeSet::new();
        for (file, suggested_alias) in sources {
            let raw = match std::fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    report.skipped.push(format!("{}: {e}", file.display()));
                    continue;
                }
            };
            let (cred_raw, user_scope) = match decode_bundle(&raw) {
                Ok(bundle) => (bundle.credential_raw, bundle.user_scope),
                Err(_) => {
                    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                        report.skipped.push(format!("{}: invalid JSON", file.display()));
                        continue;
                    };
                    if val.get("token").is_none() && val.get("id_token_email").is_none() {
                        report.skipped.push(format!(
                            "{}: not an Antigravity credential JSON",
                            file.display()
                        ));
                        continue;
                    }
                    (raw, None)
                }
            };

            let parsed = parse_credential(&cred_raw);
            let existing_has_alias = reg
                .agy
                .iter()
                .find(|a| a.id == parsed.account_id)
                .and_then(|a| a.alias.as_ref())
                .is_some();

            let applied_alias: Option<String> = if single_file {
                alias.map(ToOwned::to_owned)
            } else if existing_has_alias {
                // Keep any custom alias the user already configured in agent-auth
                None
            } else if let Some(cand) = suggested_alias {
                if validate_alias(&cand, &reg.agy, Some(&parsed.account_id)).is_ok() {
                    Some(cand)
                } else {
                    None
                }
            } else {
                None
            };

            let (idx, existed) = self.upsert_credential_into_store(
                &mut reg,
                &cred_raw,
                user_scope.as_deref(),
                applied_alias.as_deref(),
                now,
            )?;
            touched_indices.insert(idx);
            if existed {
                report.updated.push(reg.agy[idx].email.clone());
            } else {
                report.imported.push(reg.agy[idx].email.clone());
            }
        }

        save_registry_agy(&self.paths.registry_file, &reg.agy)?;

        if fetch_quota && !touched_indices.is_empty() && self.prober.supports_isolated_parallel() {
            let idx_vec: Vec<usize> = touched_indices.into_iter().collect();
            let active = self.read_active().ok().flatten();
            let (refreshed, warns) =
                self.refresh_indices_isolated_parallel(&mut reg, &idx_vec, active.as_ref());
            if !refreshed.is_empty() {
                merge_quota_updates_agy(&self.paths.registry_file, &reg.agy)?;
            }
            report.warnings.extend(warns);
        }

        Ok(report)
    }

    pub fn export_to_dir(&self, dir: &Path) -> Result<ExportReport, String> {
        let reg = load_registry(&self.paths.registry_file)?;
        if reg.agy.is_empty() {
            return Err("No saved Antigravity accounts to export.".into());
        }
        prepare_export_dir(dir)?;
        let mut used_lower = BTreeSet::new();
        let mut count = 0usize;
        for (i, acc) in reg.agy.iter().enumerate() {
            let Some(bundle_raw) = self.secrets.get(MANAGED_SERVICE, &agy_key(&acc.id))? else {
                return Err(format!(
                    "Account '{}' is missing from the OS keyring; aborting export.",
                    acc.email
                ));
            };
            let stem = unique_export_stem(acc, i, &mut used_lower);
            let out_path = dir.join(format!("{stem}.agy.json"));
            atomic_write_private(&out_path, bundle_raw.as_bytes())?;
            count += 1;
        }
        Ok(ExportReport {
            count,
            dir: dir.to_path_buf(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quota::ProbeResult;
    use crate::secret::{ACTIVE_LABEL, ACTIVE_SERVICE, ACTIVE_USERNAME, MANAGED_SERVICE, MemorySecretStore};
    use crate::store::{QuotaBucket, read_user_scope, write_user_scope};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    struct MockDesktop {
        pid: Option<u32>,
        restarts: AtomicUsize,
    }

    impl MockDesktop {
        fn running() -> Self {
            Self {
                pid: Some(4242),
                restarts: AtomicUsize::new(0),
            }
        }
        fn stopped() -> Self {
            Self {
                pid: None,
                restarts: AtomicUsize::new(0),
            }
        }
    }

    impl DesktopControl for MockDesktop {
        fn detect_pid(&self) -> Option<u32> {
            self.pid
        }
        fn restart_if_running(&self) -> Result<RestartOutcome, String> {
            if self.pid.is_some() {
                self.restarts.fetch_add(1, Ordering::SeqCst);
                Ok(RestartOutcome::Restarted(9999))
            } else {
                Ok(RestartOutcome::NotRunning)
            }
        }
    }

    struct MockProber<'a> {
        secrets: &'a MemorySecretStore,
    }

    impl<'a> QuotaProber for MockProber<'a> {
        fn probe_active(&self) -> Result<ProbeResult, String> {
            let raw = self
                .secrets
                .get(ACTIVE_SERVICE, ACTIVE_USERNAME)?
                .ok_or_else(|| "no active".to_string())?;
            let parsed = parse_credential(&raw);
            let now = Utc::now();
            let mut buckets = BTreeMap::new();
            buckets.insert(
                "gemini-5h".into(),
                QuotaBucket {
                    remaining_fraction: Some(0.85),
                    remaining_amount: None,
                    reset_time: Some(now + chrono::Duration::hours(2)),
                    reset_in_seconds: Some(7200),
                    disabled: false,
                },
            );
            Ok(ProbeResult {
                email: parsed.email,
                plan_tier: Some("Google AI Pro".into()),
                quota: QuotaSnapshot {
                    fetched_at: now,
                    buckets,
                    reset_credits: None,
                    group_models: BTreeMap::new(),
                },
                refreshed_credential_raw: None,
            })
        }
    }

    fn cred_json(email: &str, access: &str, refresh: &str) -> String {
        serde_json::json!({
            "token": {
                "access_token": access,
                "token_type": "Bearer",
                "refresh_token": refresh,
                "expiry": "2026-12-01T23:00:00Z",
                "expires_in": 3599
            },
            "auth_method": "oauth",
            "id_token_email": email,
            "writer_id": "w-1"
        })
        .to_string()
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T21:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn test_save_and_switch_preserves_refreshed_token() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice_v1 = cred_json("alice@gmail.com", "ya29.alice_v1", "1//rt_alice");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice_v1).unwrap();
        write_user_scope(&paths.user_scope_file, Some("scope-alice")).unwrap();
        app.save_current(Some("alice"), true, now()).unwrap();

        let bob_v1 = cred_json("bob@gmail.com", "ya29.bob_v1", "1//rt_bob");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &bob_v1).unwrap();
        write_user_scope(&paths.user_scope_file, Some("scope-bob")).unwrap();
        app.save_current(Some("bob"), true, now()).unwrap();

        // Simulate Antigravity refreshing Bob's access token while Bob is active
        let bob_v2 = cred_json("bob@gmail.com", "ya29.bob_refreshed_v2", "1//rt_bob");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &bob_v2).unwrap();

        // Switch to Alice -> should sync bob_v2 back to Bob's managed keyring entry!
        let sw = app.switch_to("alice", false, false, now()).unwrap();
        assert_eq!(sw.account.email, "alice@gmail.com");
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(alice_v1.as_str())
        );
        assert_eq!(read_user_scope(&paths.user_scope_file).unwrap().as_deref(), Some("scope-alice"));

        // Switch back to Bob -> active keyring must have bob_v2!
        app.switch_to("bob", false, false, now()).unwrap();
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(bob_v2.as_str())
        );
        assert_eq!(read_user_scope(&paths.user_scope_file).unwrap().as_deref(), Some("scope-bob"));
    }

    #[test]
    fn test_switch_auto_saves_unmanaged_active_session() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        // Now user logged into Charlie directly in Desktop without running `save`
        let charlie = cred_json("charlie@gmail.com", "ya29.c", "1//rt_c");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &charlie).unwrap();

        let sw = app.switch_to("alice", false, false, now()).unwrap();
        assert_eq!(sw.auto_saved_previous.as_deref(), Some("charlie@gmail.com"));

        let list = app.list_state(ListRefreshMode::Cached, false, now()).unwrap();
        assert_eq!(list.accounts.len(), 2);
        assert!(list.accounts.iter().any(|a| a.email == "charlie@gmail.com"));
    }

    #[test]
    fn test_switch_fails_cleanly_when_target_keyring_missing() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        write_user_scope(&paths.user_scope_file, Some("scope-a")).unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        let bob = cred_json("bob@gmail.com", "ya29.b", "1//rt_b");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &bob).unwrap();
        app.save_current(Some("bob"), false, now()).unwrap();

        // Switch back to Alice, then externally delete Bob from keyring
        app.switch_to("alice", false, false, now()).unwrap();
        secrets.delete(MANAGED_SERVICE, &agy_key("bob@gmail.com::oauth")).unwrap();

        let err = app.switch_to("bob", false, false, now()).unwrap_err();
        assert!(err.contains("bob@gmail.com") || err.contains("keyring"));
        // Alice must remain untouched!
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(alice.as_str())
        );
        assert_eq!(read_user_scope(&paths.user_scope_file).unwrap().as_deref(), Some("scope-a"));
    }

    #[test]
    fn test_next_wraps_round_robin() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths, &secrets, &desktop, &prober);

        for (em, al) in [("a@x.com", "a"), ("b@x.com", "b"), ("c@x.com", "c")] {
            let c = cred_json(em, "ya29.x", &format!("rt_{al}"));
            secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &c).unwrap();
            app.save_current(Some(al), false, now()).unwrap();
        }
        // Currently active is c (03) -> next wraps to a (01) -> b (02) -> c (03)
        assert_eq!(app.switch_next(false, false, now()).unwrap().account.email, "a@x.com");
        assert_eq!(app.switch_next(false, false, now()).unwrap().account.email, "b@x.com");
        assert_eq!(app.switch_next(false, false, now()).unwrap().account.email, "c@x.com");
    }

    #[test]
    fn test_login_cancel_restores_previous_session() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        write_user_scope(&paths.user_scope_file, Some("scope-a")).unwrap();

        let prep = app.prepare_login(None, now()).unwrap();
        assert_eq!(secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap(), None);
        assert!(!paths.user_scope_file.exists());

        // User aborted without signing in
        let outcome = app.finish_login(prep, Some("newacc"), false, false, now()).unwrap();
        assert!(matches!(outcome, LoginOutcome::RestoredPrevious { .. }));
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(alice.as_str())
        );
        assert_eq!(read_user_scope(&paths.user_scope_file).unwrap().as_deref(), Some("scope-a"));
    }

    #[test]
    fn test_prepare_login_rejects_invalid_alias_before_clearing_active_session() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        app.save_current(Some("personal"), false, now()).unwrap();

        // Purely numeric alias must fail BEFORE clearing active slot
        assert!(app.prepare_login(Some("01"), now()).is_err());
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(alice.as_str())
        );
        // Duplicate alias must also fail BEFORE clearing active slot
        assert!(app.prepare_login(Some("personal"), now()).is_err());
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(alice.as_str())
        );
    }

    #[test]
    fn test_save_persists_registry_before_quota_probe_runs() {
        struct InspectingProber {
            registry_path: std::path::PathBuf,
        }
        impl QuotaProber for InspectingProber {
            fn probe_active(&self) -> Result<ProbeResult, String> {
                // Registry MUST already be written before the slow probe begins!
                let reg = load_registry(&self.registry_path).unwrap();
                assert_eq!(reg.agy.len(), 1);
                assert_eq!(reg.agy[0].email, "alice@gmail.com");
                Err("simulated Ctrl+C or timeout during probe".into())
            }
        }

        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = InspectingProber {
            registry_path: paths.registry_file.clone(),
        };
        let app = App::new(paths, &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        let res = app.save_current(Some("alice"), true, now()).unwrap();
        assert!(res.quota_warning.is_some());
    }

    #[test]
    fn test_login_detects_desktop_background_refresh_race() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::running();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice_v1 = cred_json("alice@gmail.com", "ya29.old", "1//rt_same");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice_v1).unwrap();
        app.save_current(Some("personal"), false, now()).unwrap();

        let prep = app.prepare_login(None, now()).unwrap();
        // Desktop silently writes a refreshed access token for the SAME account + refresh_token
        let alice_v2 = cred_json("alice@gmail.com", "ya29.refreshed", "1//rt_same");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice_v2).unwrap();

        let outcome = app
            .finish_login(prep, Some("wrong-new-alias"), false, false, now())
            .unwrap();
        assert!(matches!(outcome, LoginOutcome::UnchangedAccount { .. }));

        // Original alias must NOT be clobbered!
        let list = app.list_state(ListRefreshMode::Cached, false, now()).unwrap();
        assert_eq!(list.accounts[0].alias.as_deref(), Some("personal"));
    }

    #[test]
    fn test_refresh_all_refuses_inactive_when_desktop_running_without_force() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::running();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths, &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        let bob = cred_json("bob@gmail.com", "ya29.b", "1//rt_b");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &bob).unwrap();
        app.save_current(Some("bob"), false, now()).unwrap();

        // Bob is active; Alice is inactive -> without --force must refuse
        let err = app.refresh(None, true, false, now()).unwrap_err();
        assert!(err.contains("Desktop") && err.contains("--force"));

        // With --force -> refreshes both AND restores Bob as active!
        let summary = app.refresh(None, true, true, now()).unwrap();
        assert_eq!(summary.refreshed_emails.len(), 2);
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(bob.as_str())
        );
    }

    #[test]
    fn test_remove_does_not_clear_active_session() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths, &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        let res = app.remove(&["alice".into()], false).unwrap();
        assert!(res.removed_was_active);
        assert_eq!(res.removed_emails, vec!["alice@gmail.com"]);
        assert_eq!(secrets.get(MANAGED_SERVICE, &agy_key("alice@gmail.com::oauth")).unwrap(), None);
        // Active slot must stay untouched
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME).unwrap().as_deref(),
            Some(alice.as_str())
        );
    }

    #[test]
    fn test_json_outputs_never_leak_tokens() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths, &secrets, &desktop, &prober);

        let secret_at = "ya29.TOP_SECRET_ACCESS_TOKEN_999";
        let secret_rt = "1//TOP_SECRET_REFRESH_TOKEN_888";
        let alice = cred_json("alice@gmail.com", secret_at, secret_rt);
        secrets.set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice).unwrap();

        let save_json = serde_json::to_string(&app.save_current(Some("alice"), true, now()).unwrap()).unwrap();
        let list_json = serde_json::to_string(&app.list_state(ListRefreshMode::Cached, false, now()).unwrap()).unwrap();
        let status_json = serde_json::to_string(&app.status(true, now()).unwrap()).unwrap();
        let sw_json = serde_json::to_string(&app.switch_to("alice", false, false, now()).unwrap()).unwrap();

        for payload in [save_json, list_json, status_json, sw_json] {
            assert!(!payload.contains(secret_at), "JSON leaked access token");
            assert!(!payload.contains(secret_rt), "JSON leaked refresh token");
        }
    }

    #[test]
    fn test_isolated_parallel_refresh_works_while_desktop_running_without_swapping_active() {
        struct IsolatedMockProber;
        impl QuotaProber for IsolatedMockProber {
            fn supports_isolated_parallel(&self) -> bool {
                true
            }
            fn probe_active(&self) -> Result<ProbeResult, String> {
                panic!("isolated parallel prober must not fall back to probe_active");
            }
            fn probe_credential(
                &self,
                credential_raw: &str,
                need_tier: bool,
            ) -> Result<ProbeResult, String> {
                let parsed = parse_credential(credential_raw);
                let mut buckets = BTreeMap::new();
                buckets.insert(
                    "gemini-5h".into(),
                    QuotaBucket {
                        remaining_fraction: Some(0.75),
                        remaining_amount: None,
                        reset_time: None,
                        reset_in_seconds: Some(3600),
                        disabled: false,
                    },
                );
                let mut group_models = BTreeMap::new();
                group_models.insert("gemini".into(), vec!["Gemini 4 Neon".into()]);
                Ok(ProbeResult {
                    email: parsed.email,
                    plan_tier: need_tier.then(|| "Google AI Pro".into()),
                    quota: QuotaSnapshot {
                        fetched_at: Utc::now(),
                        buckets,
                        reset_credits: None,
                        group_models,
                    },
                    refreshed_credential_raw: None,
                })
            }
        }

        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().to_path_buf());
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::running();
        let prober = IsolatedMockProber;
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets
            .set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice)
            .unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        let bob = cred_json("bob@gmail.com", "ya29.b", "1//rt_b");
        secrets
            .set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &bob)
            .unwrap();
        app.save_current(Some("bob"), false, now()).unwrap();

        // Desktop is running and force=false, yet isolated parallel refresh must succeed
        // for BOTH accounts without ever touching ACTIVE_SERVICE!
        let summary = app.refresh(None, true, false, now()).unwrap();
        assert_eq!(summary.refreshed_emails.len(), 2);
        assert!(summary.warnings.is_empty());
        assert_eq!(
            secrets
                .get(ACTIVE_SERVICE, ACTIVE_USERNAME)
                .unwrap()
                .as_deref(),
            Some(bob.as_str())
        );

        let reg = load_registry(&paths.registry_file).unwrap();
        assert_eq!(reg.agy.len(), 2);
        for acc in &reg.agy {
            assert_eq!(acc.plan_tier.as_deref(), Some("Google AI Pro"));
            assert_eq!(
                acc.quota.as_ref().unwrap().group_models["gemini"],
                vec!["Gemini 4 Neon"]
            );
        }
    }

    #[test]
    fn test_import_from_t3_userdata_maps_instance_aliases_and_preserves_existing() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().join("cfg"));
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        // Pre-save alice with custom alias "main" so we verify import does NOT overwrite it
        let alice = cred_json("alice@gmail.com", "ya29.a_old", "1//rt_a");
        secrets
            .set(ACTIVE_SERVICE, ACTIVE_USERNAME, ACTIVE_LABEL, &alice)
            .unwrap();
        app.save_current(Some("main"), false, now()).unwrap();

        // Build mock T3 Code userdata directory with 2 mapped + 1 unmapped Antigravity profile
        let t3_root = tmp.path().join("t3-userdata");
        std::fs::create_dir_all(&t3_root).unwrap();
        let settings = serde_json::json!({
            "providerInstances": {
                "antigravity": { "driver": "antigravity", "displayName": "Alice", "enabled": true },
                "antigravity_2": { "driver": "antigravity", "displayName": "Bob", "enabled": true },
                "codex": { "driver": "codex", "enabled": true }
            }
        });
        std::fs::write(t3_root.join("settings.json"), settings.to_string()).unwrap();

        let p1 = t3_root
            .join("providers")
            .join("antigravity")
            .join(sha256_hex_str("antigravity"))
            .join("antigravity-acp");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::write(
            p1.join("antigravity-oauth-token"),
            cred_json("alice@gmail.com", "ya29.a_fresh", "1//rt_a"),
        )
        .unwrap();

        let p2 = t3_root
            .join("providers")
            .join("antigravity")
            .join(sha256_hex_str("antigravity_2"))
            .join("antigravity-acp");
        std::fs::create_dir_all(&p2).unwrap();
        std::fs::write(
            p2.join("antigravity-oauth-token"),
            cred_json("bob@gmail.com", "ya29.b", "1//rt_b"),
        )
        .unwrap();

        let p3 = t3_root
            .join("providers")
            .join("antigravity")
            .join("deadbeef12345678")
            .join("antigravity-acp");
        std::fs::create_dir_all(&p3).unwrap();
        std::fs::write(
            p3.join("antigravity-oauth-token"),
            cred_json("carol@gmail.com", "ya29.c", "1//rt_c"),
        )
        .unwrap();

        let report = app
            .import_path(Some(&t3_root), true, None, false, now())
            .unwrap();
        assert_eq!(report.updated.len(), 1);
        assert_eq!(report.imported.len(), 2);
        assert!(report.skipped.is_empty());

        let reg = load_registry(&paths.registry_file).unwrap();
        assert_eq!(reg.agy.len(), 3);
        let alice_rec = reg.agy.iter().find(|a| a.email == "alice@gmail.com").unwrap();
        assert_eq!(alice_rec.alias.as_deref(), Some("main"));
        let bob_rec = reg.agy.iter().find(|a| a.email == "bob@gmail.com").unwrap();
        assert_eq!(bob_rec.alias.as_deref(), Some("antigravity_2"));
        let carol_rec = reg.agy.iter().find(|a| a.email == "carol@gmail.com").unwrap();
        assert_eq!(carol_rec.alias, None);
    }

    #[test]
    fn test_list_refresh_all_with_zero_accounts_succeeds() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().join("cfg"));
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths, &secrets, &desktop, &prober);

        let state = app
            .list_state(ListRefreshMode::RefreshAll, false, now())
            .unwrap();
        assert!(state.accounts.is_empty());
        assert!(state.warnings.is_empty());
    }

    struct DowngradingParallelProber {
        tier_to_return: String,
    }

    impl QuotaProber for DowngradingParallelProber {
        fn supports_isolated_parallel(&self) -> bool {
            true
        }

        fn probe_active(&self) -> Result<ProbeResult, String> {
            Err("unused".into())
        }

        fn probe_credential(
            &self,
            credential_raw: &str,
            need_tier: bool,
        ) -> Result<ProbeResult, String> {
            assert!(need_tier, "refresh must re-probe tier so expired Pro plans downgrade");
            let parsed = parse_credential(credential_raw);
            let mut buckets = BTreeMap::new();
            buckets.insert(
                "gemini-weekly".into(),
                QuotaBucket {
                    remaining_fraction: Some(1.0),
                    remaining_amount: None,
                    reset_time: None,
                    reset_in_seconds: Some(3600),
                    disabled: false,
                },
            );
            Ok(ProbeResult {
                email: parsed.email,
                plan_tier: Some(self.tier_to_return.clone()),
                quota: QuotaSnapshot {
                    fetched_at: Utc::now(),
                    buckets,
                    reset_credits: None,
                    group_models: BTreeMap::new(),
                },
                refreshed_credential_raw: None,
            })
        }
    }

    #[test]
    fn test_refresh_updates_downgraded_pro_tier_to_starter_quota() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().join("cfg"));
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let pro_prober = DowngradingParallelProber {
            tier_to_return: "Google AI Pro".into(),
        };
        let app_pro = App::new(paths.clone(), &secrets, &desktop, &pro_prober);

        let alice = cred_json("alice@gmail.com", "ya29.a", "1//rt_a");
        secrets
            .set(
                ACTIVE_SERVICE,
                ACTIVE_USERNAME_UNIFIED,
                ACTIVE_LABEL_UNIFIED,
                &alice,
            )
            .unwrap();
        let saved = app_pro.save_current(None, true, now()).unwrap();
        assert_eq!(saved.account.plan_tier.as_deref(), Some("Google AI Pro"));

        // Subscription expires -> next refresh must re-probe tier and overwrite Pro with Starter
        let starter_prober = DowngradingParallelProber {
            tier_to_return: "Antigravity Starter Quota".into(),
        };
        let app_free = App::new(paths.clone(), &secrets, &desktop, &starter_prober);
        let summary = app_free.refresh(None, true, false, now()).unwrap();
        assert_eq!(summary.refreshed_emails, vec!["alice@gmail.com"]);

        let reg = load_registry(&paths.registry_file).unwrap();
        assert_eq!(
            reg.agy[0].plan_tier.as_deref(),
            Some("Antigravity Starter Quota")
        );
    }

    #[test]
    fn test_unified_active_slot_used_for_login_save_and_switch() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_config_root(tmp.path().join("cfg"));
        let secrets = MemorySecretStore::new();
        let desktop = MockDesktop::stopped();
        let prober = MockProber { secrets: &secrets };
        let app = App::new(paths.clone(), &secrets, &desktop, &prober);

        let alice_unified = serde_json::json!({
            "token": {
                "access_token": "ya29.a",
                "token_type": "Bearer",
                "refresh_token": "1//rt_a",
                "expiry": "2026-12-01T22:00:00Z"
            },
            "auth_method": "consumer",
            "unified": true,
            "id_token_email": "alice@gmail.com"
        })
        .to_string();
        let bob_legacy = cred_json("bob@gmail.com", "ya29.b", "1//rt_b");

        // Fresh keyring -> complete_isolated_login writes to `antigravity-unified`
        app.complete_isolated_login(&alice_unified, Some("Google AI Pro".into()), None, false, false, now())
            .unwrap();
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME_UNIFIED).unwrap().as_deref(),
            Some(alice_unified.as_str())
        );

        // Save second legacy credential and switch to it -> still updates `antigravity-unified`
        app.complete_isolated_login(&bob_legacy, Some("Antigravity Starter Quota".into()), None, false, false, now())
            .unwrap();
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME_UNIFIED).unwrap().as_deref(),
            Some(bob_legacy.as_str())
        );

        app.switch_to("1", false, false, now()).unwrap();
        assert_eq!(
            secrets.get(ACTIVE_SERVICE, ACTIVE_USERNAME_UNIFIED).unwrap().as_deref(),
            Some(alice_unified.as_str())
        );
        let status = app.status(true, now()).unwrap();
        assert!(status.active_managed);
        assert_eq!(status.active_email.as_deref(), Some("alice@gmail.com"));
    }
}
