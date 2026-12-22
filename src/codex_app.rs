use crate::app::{
    ExportReport, ImportReport, ListState, LoginOutcome, RefreshSummary, RemoveResult, SaveResult,
    StatusReport, SwitchResult, load_t3_instance_hash_map, prepare_export_dir, unique_export_stem,
};
use crate::codex::{
    CodexApi, ConsumeOutcome, codex_token_status, parse_codex_auth, scan_latest_rollout_quota,
    select_reset_credit,
};
use crate::secret::{MANAGED_SERVICE, Provider, SecretStore, managed_username};
use crate::store::{
    AccountRecord, ConfigPaths, Registry, ResetCreditCard, atomic_write_private, load_registry,
    merge_quota_updates_codex, resolve_selector, resolve_t3_userdata_dir, save_registry_codex,
    validate_alias,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexRefreshMode {
    AutoStale60s,
    Cached,
    Local,
    ForceAll,
}

pub struct CodexLoginPrep {
    pub previous_auth_raw: Option<String>,
    pub previous_account_id: Option<String>,
    pub previous_refresh_hash: Option<String>,
    pub auto_saved_email: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexResetResult {
    pub account: AccountRecord,
    pub outcome: ConsumeOutcome,
    pub credit_id: String,
    pub remaining_credits: Option<i64>,
    pub next_expires_at: Option<DateTime<Utc>>,
}

fn codex_key(account_id: &str) -> String {
    managed_username(Provider::Codex, account_id)
}

fn codex_label(account_id: &str) -> String {
    format!("agent-auth codex profile: {account_id}")
}

#[derive(Deserialize)]
struct LegacyCodexRegistry {
    #[serde(default)]
    accounts: Vec<LegacyCodexAccount>,
}

#[derive(Deserialize)]
struct LegacyCodexAccount {
    chatgpt_user_id: Option<String>,
    chatgpt_account_id: Option<String>,
    email: Option<String>,
    alias: Option<String>,
}

fn load_legacy_alias_map(dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let reg_path = dir.join("registry.json");
    let Ok(raw) = fs::read_to_string(&reg_path) else {
        return map;
    };
    let Ok(parsed) = serde_json::from_str::<LegacyCodexRegistry>(&raw) else {
        return map;
    };
    for acc in parsed.accounts {
        let Some(alias) = acc.alias.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let (Some(uid), Some(aid)) = (
            acc.chatgpt_user_id.as_deref().filter(|s| !s.is_empty()),
            acc.chatgpt_account_id.as_deref().filter(|s| !s.is_empty()),
        ) {
            map.insert(format!("{uid}::{aid}"), alias.to_owned());
        }
        if let (Some(em), Some(aid)) = (
            acc.email.as_deref().filter(|s| !s.is_empty()),
            acc.chatgpt_account_id.as_deref().filter(|s| !s.is_empty()),
        ) {
            map.insert(format!("{}::{aid}", em.to_lowercase()), alias.to_owned());
        }
    }
    map
}

pub struct CodexApp<'a, S: SecretStore, A: CodexApi> {
    pub paths: ConfigPaths,
    pub secrets: &'a S,
    pub api: &'a A,
}

impl<'a, S: SecretStore + Sync, A: CodexApi> CodexApp<'a, S, A> {
    pub fn new(paths: ConfigPaths, secrets: &'a S, api: &'a A) -> Self {
        Self {
            paths,
            secrets,
            api,
        }
    }

    fn read_active_raw(&self) -> Result<Option<String>, String> {
        if !self.paths.codex_auth_file.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&self.paths.codex_auth_file).map_err(|e| {
            format!(
                "Failed to read Codex auth file {}: {e}",
                self.paths.codex_auth_file.display()
            )
        })?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(raw))
    }

    fn write_active_raw(&self, raw: Option<&str>) -> Result<(), String> {
        match raw {
            Some(content) => atomic_write_private(&self.paths.codex_auth_file, content.as_bytes()),
            None => match fs::remove_file(&self.paths.codex_auth_file) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!(
                    "Failed to remove {}: {e}",
                    self.paths.codex_auth_file.display()
                )),
            },
        }
    }

    fn upsert_into_store(
        &self,
        reg: &mut Registry,
        raw: &str,
        alias: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(usize, bool), String> {
        let parsed = parse_codex_auth(raw)?;
        let existing_idx = reg.codex.iter().position(|a| a.id == parsed.account_id);

        if let Some(al) = alias {
            validate_alias(al, &reg.codex, Some(&parsed.account_id))?;
        }

        self.secrets.set(
            MANAGED_SERVICE,
            &codex_key(&parsed.account_id),
            &codex_label(&parsed.account_id),
            raw,
        )?;

        let email = parsed
            .email
            .clone()
            .unwrap_or_else(|| parsed.account_id.clone());

        if let Some(idx) = existing_idx {
            let rec = &mut reg.codex[idx];
            rec.email = email;
            rec.auth_method = Some(parsed.auth_mode);
            if parsed.plan_tier.is_some() {
                rec.plan_tier = parsed.plan_tier;
            }
            if let Some(al) = alias {
                rec.alias = Some(al.trim().to_owned());
            }
            rec.last_used_at = Some(now);
            Ok((idx, true))
        } else {
            reg.codex.push(AccountRecord {
                id: parsed.account_id,
                email,
                alias: alias.map(|s| s.trim().to_owned()),
                auth_method: Some(parsed.auth_mode),
                plan_tier: parsed.plan_tier,
                account_name: None,
                quota: None,
                saved_at: now,
                last_used_at: Some(now),
            });
            Ok((reg.codex.len() - 1, false))
        }
    }

    fn refresh_indices_parallel(
        &self,
        reg: &mut Registry,
        indices: &[usize],
        now: DateTime<Utc>,
    ) -> (Vec<String>, Vec<String>) {
        struct RefreshJob {
            idx: usize,
            email: String,
            creds: Option<(String, String)>,
            need_account_name: bool,
            pre_err: Option<String>,
        }
        type RefreshFetchResult = Result<(crate::codex::CodexUsageFetch, Option<String>), String>;

        let jobs: Vec<RefreshJob> = indices
            .iter()
            .map(|&idx| {
                let acc = &reg.codex[idx];
                let need_account_name = acc.account_name.is_none()
                    && (acc.quota.is_none()
                        || !matches!(
                            acc.plan_tier.as_deref(),
                            Some("Free") | Some("Plus") | Some("Pro")
                        ));
                let raw_opt = match self.secrets.get(MANAGED_SERVICE, &codex_key(&acc.id)) {
                    Ok(v) => v,
                    Err(e) => {
                        return RefreshJob {
                            idx,
                            email: acc.email.clone(),
                            creds: None,
                            need_account_name: false,
                            pre_err: Some(e),
                        };
                    }
                };
                let Some(raw) = raw_opt else {
                    return RefreshJob {
                        idx,
                        email: acc.email.clone(),
                        creds: None,
                        need_account_name: false,
                        pre_err: Some("missing from OS keyring".into()),
                    };
                };
                let parsed = match parse_codex_auth(&raw) {
                    Ok(p) => p,
                    Err(e) => {
                        return RefreshJob {
                            idx,
                            email: acc.email.clone(),
                            creds: None,
                            need_account_name: false,
                            pre_err: Some(e),
                        };
                    }
                };
                if parsed.auth_mode == "apikey" {
                    return RefreshJob {
                        idx,
                        email: acc.email.clone(),
                        creds: None,
                        need_account_name: false,
                        pre_err: None,
                    };
                }
                match (parsed.access_token, parsed.chatgpt_account_id) {
                    (Some(at), Some(aid)) => RefreshJob {
                        idx,
                        email: acc.email.clone(),
                        creds: Some((at, aid)),
                        need_account_name,
                        pre_err: None,
                    },
                    _ => RefreshJob {
                        idx,
                        email: acc.email.clone(),
                        creds: None,
                        need_account_name: false,
                        pre_err: Some("missing ChatGPT access_token or account_id".into()),
                    },
                }
            })
            .collect();

        let results: Vec<(usize, String, RefreshFetchResult)> = std::thread::scope(|s| {
            let mut handles = Vec::new();
            for job in jobs {
                if let Some(err) = job.pre_err {
                    handles.push((job.idx, job.email, None, Some(err)));
                    continue;
                }
                let Some((at, aid)) = job.creds else {
                    continue; // API-key account: skip silently
                };
                let api = self.api;
                let need_name = job.need_account_name;
                let h = s.spawn(move || {
                    let (usage_res, account_name) = std::thread::scope(|inner| {
                        let h_usage = inner.spawn(|| api.fetch_usage(&at, &aid, now));
                        let h_name = need_name.then(|| inner.spawn(|| api.fetch_account_name(&at, &aid)));

                        let usage = match h_usage.join() {
                            Ok(r) => r,
                            Err(_) => Err("usage worker panicked".into()),
                        };
                        let name = h_name
                            .and_then(|hn| hn.join().ok())
                            .and_then(|r| r.ok())
                            .flatten();
                        (usage, name)
                    });
                    let mut fetched = usage_res?;
                    // Skip the extra /rate-limit-reset-credits round-trip when /usage already
                    // reports 0 available credits — halves HTTP requests on typical accounts.
                    let has_reset_credits = fetched
                        .quota
                        .reset_credits
                        .as_ref()
                        .and_then(|r| r.available_count)
                        .unwrap_or(0)
                        > 0;
                    if has_reset_credits {
                        if let Ok(credits) = api.fetch_reset_credits(&at, &aid) {
                            let avail = credits.available_count.or_else(|| {
                                fetched
                                    .quota
                                    .reset_credits
                                    .as_ref()
                                    .and_then(|r| r.available_count)
                            });
                            fetched.quota.reset_credits = Some(crate::store::ResetCreditsSummary {
                                available_count: avail,
                                cards: credits.cards,
                            });
                        }
                    }
                    Ok((fetched, account_name))
                });
                handles.push((job.idx, job.email, Some(h), None));
            }

            let mut out = Vec::new();
            for (idx, email, handle, pre_err) in handles {
                if let Some(e) = pre_err {
                    out.push((idx, email, Err(e)));
                } else if let Some(h) = handle {
                    let r = match h.join() {
                        Ok(res) => res,
                        Err(_) => Err("worker panicked during Codex refresh".into()),
                    };
                    out.push((idx, email, r));
                }
            }
            out
        });

        let mut refreshed = Vec::new();
        let mut warnings = Vec::new();
        for (idx, email, res) in results {
            match res {
                Ok((fetched, acc_name)) => {
                    if let Some(tier) = fetched.plan_tier {
                        if matches!(tier.as_str(), "Free" | "Plus" | "Pro") && acc_name.is_none() {
                            reg.codex[idx].account_name = None;
                        }
                        reg.codex[idx].plan_tier = Some(tier);
                    }
                    if let Some(name) = acc_name {
                        reg.codex[idx].account_name = Some(name);
                    }
                    reg.codex[idx].quota = Some(fetched.quota);
                    refreshed.push(email);
                }
                Err(e) => {
                    warnings.push(format!("{email}: {e}"));
                }
            }
        }
        (refreshed, warnings)
    }

    pub fn save_current(
        &self,
        alias: Option<&str>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<SaveResult, String> {
        let raw = self.read_active_raw()?.ok_or_else(|| {
            format!(
                "No active Codex session found at {}. Sign in via 'codex login' or 'agent-auth codex login' first.",
                self.paths.codex_auth_file.display()
            )
        })?;
        let mut reg = load_registry(&self.paths.registry_file)?;
        let (idx, updated_existing) = self.upsert_into_store(&mut reg, &raw, alias, now)?;
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;

        let mut quota_warning = None;
        if fetch_quota {
            let (refreshed, warns) = self.refresh_indices_parallel(&mut reg, &[idx], now);
            if !refreshed.is_empty() {
                merge_quota_updates_codex(&self.paths.registry_file, &reg.codex[idx..=idx])?;
            }
            if let Some(w) = warns.into_iter().next() {
                quota_warning = Some(w);
            }
        }

        Ok(SaveResult {
            account: reg.codex[idx].clone(),
            row_number: idx + 1,
            updated_existing,
            quota_warning,
        })
    }

    fn sync_active_if_managed(&self, reg: &Registry, active_raw: &str) {
        if let Ok(parsed) = parse_codex_auth(active_raw) {
            if reg.codex.iter().any(|a| a.id == parsed.account_id) {
                let key = codex_key(&parsed.account_id);
                let existing = self.secrets.get(MANAGED_SERVICE, &key).ok().flatten();
                if existing.as_deref() != Some(active_raw) {
                    let _ = self.secrets.set(
                        MANAGED_SERVICE,
                        &key,
                        &codex_label(&parsed.account_id),
                        active_raw,
                    );
                }
            }
        }
    }

    pub fn restore_login(&self, prep: &CodexLoginPrep) -> Result<(), String> {
        if let Some(prev_raw) = &prep.previous_auth_raw {
            self.write_active_raw(Some(prev_raw))?;
        }
        Ok(())
    }

    pub fn validate_login_alias(&self, alias: Option<&str>) -> Result<(), String> {
        if let Some(al) = alias {
            let reg = load_registry(&self.paths.registry_file)?;
            validate_alias(al, &reg.codex, None)?;
        }
        Ok(())
    }

    pub fn complete_isolated_login(
        &self,
        new_auth_raw: &str,
        alias: Option<&str>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<LoginOutcome, String> {
        // Validate the new auth JSON BEFORE touching active auth.json or registry
        let new_parsed = parse_codex_auth(new_auth_raw)?;
        let mut reg = load_registry(&self.paths.registry_file)?;
        let mut notes = Vec::new();

        // Preserve outgoing active account (sync refreshed token or auto-save if unmanaged)
        if let Some(prev_raw) = self.read_active_raw()? {
            if let Ok(prev_parsed) = parse_codex_auth(&prev_raw) {
                if prev_parsed.account_id != new_parsed.account_id {
                    let (prev_idx, existed) =
                        self.upsert_into_store(&mut reg, &prev_raw, None, now)?;
                    if !existed {
                        notes.push(format!(
                            "Auto-saved previous active Codex account ({}) as row {:02}.",
                            reg.codex[prev_idx].email,
                            prev_idx + 1
                        ));
                    }
                }
            }
        }

        let (idx, updated_existing) =
            self.upsert_into_store(&mut reg, new_auth_raw, alias, now)?;
        // Persist registry + activate ~/.codex/auth.json atomically before slow network quota fetch
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;
        self.write_active_raw(Some(new_auth_raw))?;

        if fetch_quota {
            let (refreshed, warns) = self.refresh_indices_parallel(&mut reg, &[idx], now);
            if !refreshed.is_empty() {
                merge_quota_updates_codex(&self.paths.registry_file, &reg.codex[idx..=idx])?;
            }
            for w in warns {
                notes.push(format!("Quota refresh note: {w}"));
            }
        }

        Ok(LoginOutcome::Added {
            account: Box::new(reg.codex[idx].clone()),
            row_number: idx + 1,
            updated_existing,
            desktop_running: false,
            desktop_restarted: false,
            notes,
        })
    }

    pub fn list_state(
        &self,
        mode: CodexRefreshMode,
        now: DateTime<Utc>,
    ) -> Result<ListState, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let active_raw = self.read_active_raw()?;
        if let Some(raw) = active_raw.as_deref() {
            self.sync_active_if_managed(&reg, raw);
        }
        let active_parsed = active_raw
            .as_deref()
            .and_then(|raw| parse_codex_auth(raw).ok());
        let active_id = active_parsed.as_ref().map(|p| p.account_id.clone());
        let active_idx = active_id
            .as_ref()
            .and_then(|aid| reg.codex.iter().position(|a| &a.id == aid));

        let mut warnings = Vec::new();

        match mode {
            CodexRefreshMode::Cached => {}
            CodexRefreshMode::Local => {
                if let Some(idx) = active_idx {
                    match scan_latest_rollout_quota(&self.paths.codex_sessions_dir, now) {
                        Ok(Some(fetched)) => {
                            if let Some(t) = fetched.plan_tier {
                                reg.codex[idx].plan_tier = Some(t);
                            }
                            reg.codex[idx].quota = Some(fetched.quota);
                            merge_quota_updates_codex(
                                &self.paths.registry_file,
                                &reg.codex[idx..=idx],
                            )?;
                        }
                        Ok(None) => {}
                        Err(w) => warnings.push(w),
                    }
                }
            }
            CodexRefreshMode::AutoStale60s => {
                let stale_indices: Vec<usize> = reg
                    .codex
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| {
                        a.auth_method.as_deref() != Some("apikey")
                            && a.quota
                                .as_ref()
                                .map(|q| now - q.fetched_at > Duration::seconds(60))
                                .unwrap_or(true)
                    })
                    .map(|(i, _)| i)
                    .collect();
                if !stale_indices.is_empty() {
                    let (refreshed, warns) =
                        self.refresh_indices_parallel(&mut reg, &stale_indices, now);
                    if !refreshed.is_empty() {
                        merge_quota_updates_codex(&self.paths.registry_file, &reg.codex)?;
                    }
                    warnings.extend(warns);
                }
            }
            CodexRefreshMode::ForceAll => {
                let all_indices: Vec<usize> = (0..reg.codex.len()).collect();
                if !all_indices.is_empty() {
                    let (refreshed, warns) =
                        self.refresh_indices_parallel(&mut reg, &all_indices, now);
                    if !refreshed.is_empty() {
                        merge_quota_updates_codex(&self.paths.registry_file, &reg.codex)?;
                    }
                    warnings.extend(warns);
                }
            }
        }

        let unsaved_active_email = if active_idx.is_none() {
            active_parsed.map(|p| p.email.unwrap_or(p.account_id))
        } else {
            None
        };

        Ok(ListState {
            accounts: reg.codex,
            active_id,
            unsaved_active_email,
            warnings,
        })
    }

    pub fn switch_to(
        &self,
        query: &str,
        refresh: bool,
        now: DateTime<Utc>,
    ) -> Result<SwitchResult, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let target_idx = resolve_selector(&reg.codex, query)?;
        let target_id = reg.codex[target_idx].id.clone();
        let target_email = reg.codex[target_idx].email.clone();

        // Validate target keyring entry BEFORE mutating auth.json
        let target_raw = self
            .secrets
            .get(MANAGED_SERVICE, &codex_key(&target_id))?
            .ok_or_else(|| {
                format!(
                    "Codex account '{target_email}' is missing from the OS keyring. Remove it with 'agent-auth codex remove {query}' or re-import it."
                )
            })?;
        // Verify JSON is still parseable
        parse_codex_auth(&target_raw)?;

        let mut notes = Vec::new();
        let mut auto_saved_previous = None;

        if let Some(active_raw) = self.read_active_raw()? {
            if let Ok(active_parsed) = parse_codex_auth(&active_raw) {
                if active_parsed.account_id == target_id {
                    self.secrets.set(
                        MANAGED_SERVICE,
                        &codex_key(&target_id),
                        &codex_label(&target_id),
                        &active_raw,
                    )?;
                    if refresh {
                        let (refreshed, warns) =
                            self.refresh_indices_parallel(&mut reg, &[target_idx], now);
                        for w in warns {
                            notes.push(format!("Quota refresh warning: {w}"));
                        }
                        if !refreshed.is_empty() {
                            merge_quota_updates_codex(
                                &self.paths.registry_file,
                                &reg.codex[target_idx..=target_idx],
                            )?;
                        }
                    }
                    return Ok(SwitchResult {
                        account: reg.codex[target_idx].clone(),
                        row_number: target_idx + 1,
                        already_active: true,
                        auto_saved_previous: None,
                        desktop_running: false,
                        desktop_restarted: false,
                        notes,
                    });
                }

                if let Some(existing_idx) = reg
                    .codex
                    .iter()
                    .position(|a| a.id == active_parsed.account_id)
                {
                    self.secrets.set(
                        MANAGED_SERVICE,
                        &codex_key(&active_parsed.account_id),
                        &codex_label(&active_parsed.account_id),
                        &active_raw,
                    )?;
                    reg.codex[existing_idx].last_used_at = Some(now);
                } else {
                    let (saved_idx, _) =
                        self.upsert_into_store(&mut reg, &active_raw, None, now)?;
                    let saved_email = reg.codex[saved_idx].email.clone();
                    notes.push(format!(
                        "Auto-saved previously unmanaged active Codex account ({saved_email}) as row {:02}.",
                        saved_idx + 1
                    ));
                    auto_saved_previous = Some(saved_email);
                }
            }
        }

        self.write_active_raw(Some(&target_raw))?;
        reg.codex[target_idx].last_used_at = Some(now);
        // Persist registry immediately after activating target (before slow API refresh)
        // so an auto-saved unmanaged previous account is never orphaned on Ctrl+C.
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;
        if refresh {
            let (refreshed, warns) = self.refresh_indices_parallel(&mut reg, &[target_idx], now);
            for w in warns {
                notes.push(format!("Quota refresh warning: {w}"));
            }
            if !refreshed.is_empty() {
                merge_quota_updates_codex(
                    &self.paths.registry_file,
                    &reg.codex[target_idx..=target_idx],
                )?;
            }
        }
        notes.push(
            "Restart running Codex CLI / Codex App / VS Code extension sessions for the new account to take effect.".into(),
        );

        Ok(SwitchResult {
            account: reg.codex[target_idx].clone(),
            row_number: target_idx + 1,
            already_active: false,
            auto_saved_previous,
            desktop_running: false,
            desktop_restarted: false,
            notes,
        })
    }

    pub fn switch_next(&self, refresh: bool, now: DateTime<Utc>) -> Result<SwitchResult, String> {
        let reg = load_registry(&self.paths.registry_file)?;
        if reg.codex.is_empty() {
            return Err("No saved Codex accounts. Run 'agent-auth codex save', 'import', or 'login' first.".into());
        }
        let next_idx = match self
            .read_active_raw()?
            .and_then(|raw| parse_codex_auth(&raw).ok())
        {
            Some(parsed) => match reg.codex.iter().position(|a| a.id == parsed.account_id) {
                Some(idx) => (idx + 1) % reg.codex.len(),
                None => 0,
            },
            None => 0,
        };
        self.switch_to(&(next_idx + 1).to_string(), refresh, now)
    }

    pub fn refresh(
        &self,
        query: Option<&str>,
        all: bool,
        local: bool,
        now: DateTime<Utc>,
    ) -> Result<RefreshSummary, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if reg.codex.is_empty() {
            return Err("No saved Codex accounts to refresh.".into());
        }
        if let Some(raw) = self.read_active_raw()? {
            self.sync_active_if_managed(&reg, &raw);
        }

        if local {
            let active_id = self
                .read_active_raw()?
                .and_then(|r| parse_codex_auth(&r).ok())
                .map(|p| p.account_id);
            let Some(aid) = active_id else {
                return Err("No active Codex session found for --local refresh.".into());
            };
            let Some(idx) = reg.codex.iter().position(|a| a.id == aid) else {
                return Err("Active Codex session is not saved yet. Run 'agent-auth codex save' first.".into());
            };
            match scan_latest_rollout_quota(&self.paths.codex_sessions_dir, now)? {
                Some(fetched) => {
                    if let Some(t) = fetched.plan_tier {
                        reg.codex[idx].plan_tier = Some(t);
                    }
                    reg.codex[idx].quota = Some(fetched.quota);
                    merge_quota_updates_codex(&self.paths.registry_file, &reg.codex[idx..=idx])?;
                    return Ok(RefreshSummary {
                        refreshed_emails: vec![reg.codex[idx].email.clone()],
                        warnings: Vec::new(),
                    });
                }
                None => {
                    return Ok(RefreshSummary {
                        refreshed_emails: Vec::new(),
                        warnings: vec!["No local rollout rate_limits events found in ~/.codex/sessions".into()],
                    });
                }
            }
        }

        let target_indices: Vec<usize> = if let Some(q) = query {
            vec![resolve_selector(&reg.codex, q)?]
        } else if all {
            (0..reg.codex.len()).collect()
        } else {
            // Default for `codex refresh` without args: refresh all saved Codex accounts (fast & parallel, no swap!)
            (0..reg.codex.len()).collect()
        };

        let (refreshed_emails, warnings) =
            self.refresh_indices_parallel(&mut reg, &target_indices, now);
        if !refreshed_emails.is_empty() {
            merge_quota_updates_codex(&self.paths.registry_file, &reg.codex)?;
        }
        Ok(RefreshSummary {
            refreshed_emails,
            warnings,
        })
    }

    pub fn remove(&self, queries: &[String], all: bool) -> Result<RemoveResult, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if reg.codex.is_empty() {
            return Err("No saved Codex accounts to remove.".into());
        }
        let active_id = self
            .read_active_raw()?
            .and_then(|r| parse_codex_auth(&r).ok())
            .map(|p| p.account_id);

        let indices: BTreeSet<usize> = if all {
            (0..reg.codex.len()).collect()
        } else {
            let mut set = BTreeSet::new();
            for q in queries {
                set.insert(resolve_selector(&reg.codex, q)?);
            }
            set
        };

        let mut removed_ids = Vec::new();
        let mut removed_emails = Vec::new();
        let mut removed_was_active = false;
        for &idx in indices.iter().rev() {
            let acc = reg.codex.remove(idx);
            if active_id.as_deref() == Some(acc.id.as_str()) {
                removed_was_active = true;
            }
            removed_ids.push(acc.id);
            removed_emails.push(acc.email);
        }
        removed_emails.reverse();
        // Persist registry BEFORE deleting keyring entries so partial keyring failures
        // never leave broken zombie records pointing at deleted secrets.
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;
        for id in removed_ids {
            self.secrets.delete(MANAGED_SERVICE, &codex_key(&id))?;
        }
        Ok(RemoveResult {
            removed_emails,
            removed_was_active,
        })
    }

    pub fn set_alias(&self, query: &str, alias: &str) -> Result<AccountRecord, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if let Some(active_raw) = self.read_active_raw()? {
            self.sync_active_if_managed(&reg, &active_raw);
        }
        let idx = resolve_selector(&reg.codex, query)?;
        let id = reg.codex[idx].id.clone();
        validate_alias(alias, &reg.codex, Some(&id))?;
        reg.codex[idx].alias = Some(alias.trim().to_owned());
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;
        Ok(reg.codex[idx].clone())
    }

    pub fn clear_alias(&self, query: &str) -> Result<AccountRecord, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if let Some(active_raw) = self.read_active_raw()? {
            self.sync_active_if_managed(&reg, &active_raw);
        }
        let idx = resolve_selector(&reg.codex, query)?;
        reg.codex[idx].alias = None;
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;
        Ok(reg.codex[idx].clone())
    }

    pub fn status(
        &self,
        cached: bool,
        local: bool,
        now: DateTime<Utc>,
    ) -> Result<StatusReport, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        let mut warnings = Vec::new();
        let Some(active_raw) = self.read_active_raw()? else {
            return Ok(StatusReport {
                active_email: None,
                active_account: None,
                active_row_number: None,
                active_managed: false,
                token_status: None,
                unsaved_quota: None,
                unsaved_plan_tier: None,
                total_saved: reg.codex.len(),
                desktop_running: false,
                warnings,
            });
        };

        self.sync_active_if_managed(&reg, &active_raw);
        let parsed = parse_codex_auth(&active_raw)?;
        let t_status = codex_token_status(&parsed, now);
        let email = parsed
            .email
            .clone()
            .unwrap_or_else(|| parsed.account_id.clone());

        if let Some(idx) = reg.codex.iter().position(|a| a.id == parsed.account_id) {
            if !cached {
                if local {
                    if let Ok(Some(fetched)) =
                        scan_latest_rollout_quota(&self.paths.codex_sessions_dir, now)
                    {
                        if let Some(t) = fetched.plan_tier {
                            reg.codex[idx].plan_tier = Some(t);
                        }
                        reg.codex[idx].quota = Some(fetched.quota);
                        merge_quota_updates_codex(
                            &self.paths.registry_file,
                            &reg.codex[idx..=idx],
                        )?;
                    }
                } else {
                    let is_stale = reg.codex[idx]
                        .quota
                        .as_ref()
                        .map(|q| now - q.fetched_at > Duration::seconds(60))
                        .unwrap_or(true);
                    if is_stale {
                        let (refreshed, warns) =
                            self.refresh_indices_parallel(&mut reg, &[idx], now);
                        if !refreshed.is_empty() {
                            merge_quota_updates_codex(
                                &self.paths.registry_file,
                                &reg.codex[idx..=idx],
                            )?;
                        }
                        warnings.extend(warns);
                    }
                }
            }
            return Ok(StatusReport {
                active_email: Some(reg.codex[idx].email.clone()),
                active_account: Some(reg.codex[idx].clone()),
                active_row_number: Some(idx + 1),
                active_managed: true,
                token_status: Some(t_status),
                unsaved_quota: None,
                unsaved_plan_tier: None,
                total_saved: reg.codex.len(),
                desktop_running: false,
                warnings,
            });
        }

        let (mut plan_tier, mut quota) = (parsed.plan_tier.clone(), None);
        if !cached {
            if local {
                if let Ok(Some(fetched)) =
                    scan_latest_rollout_quota(&self.paths.codex_sessions_dir, now)
                {
                    if fetched.plan_tier.is_some() {
                        plan_tier = fetched.plan_tier;
                    }
                    quota = Some(fetched.quota);
                }
            } else if let (Some(at), Some(aid)) = (&parsed.access_token, &parsed.chatgpt_account_id)
            {
                match self.api.fetch_usage(at, aid, now) {
                    Ok(fetched) => {
                        if fetched.plan_tier.is_some() {
                            plan_tier = fetched.plan_tier;
                        }
                        quota = Some(fetched.quota);
                    }
                    Err(w) => warnings.push(w),
                }
            }
        }

        Ok(StatusReport {
            active_email: Some(email),
            active_account: None,
            active_row_number: None,
            active_managed: false,
            token_status: Some(t_status),
            unsaved_quota: quota,
            unsaved_plan_tier: plan_tier,
            total_saved: reg.codex.len(),
            desktop_running: false,
            warnings,
        })
    }

    pub fn prepare_login(
        &self,
        alias: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<CodexLoginPrep, String> {
        if let Some(al) = alias {
            let reg = load_registry(&self.paths.registry_file)?;
            validate_alias(al, &reg.codex, None)?;
        }

        let mut previous_auth_raw = None;
        let mut previous_account_id = None;
        let mut previous_refresh_hash = None;
        let mut auto_saved_email = None;

        if let Some(raw) = self.read_active_raw()? {
            if let Ok(parsed) = parse_codex_auth(&raw) {
                let mut reg = load_registry(&self.paths.registry_file)?;
                let (idx, existed) = self.upsert_into_store(&mut reg, &raw, None, now)?;
                save_registry_codex(&self.paths.registry_file, &reg.codex)?;
                if !existed {
                    auto_saved_email = Some(reg.codex[idx].email.clone());
                }
                previous_account_id = Some(parsed.account_id);
                previous_refresh_hash = parsed.refresh_token_hash;
            }
            previous_auth_raw = Some(raw);
        }

        self.write_active_raw(None)?;
        Ok(CodexLoginPrep {
            previous_auth_raw,
            previous_account_id,
            previous_refresh_hash,
            auto_saved_email,
        })
    }

    pub fn finish_login(
        &self,
        prep: CodexLoginPrep,
        alias: Option<&str>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<LoginOutcome, String> {
        let Some(new_raw) = self.read_active_raw()? else {
            if let Some(prev_raw) = prep.previous_auth_raw {
                let prev_email = parse_codex_auth(&prev_raw).ok().and_then(|p| p.email);
                self.write_active_raw(Some(&prev_raw))?;
                return Ok(LoginOutcome::RestoredPrevious { email: prev_email });
            }
            return Ok(LoginOutcome::CancelledNoPrevious);
        };

        let parsed = parse_codex_auth(&new_raw)?;
        let same_account_and_refresh = prep.previous_account_id.as_deref()
            == Some(parsed.account_id.as_str())
            && prep.previous_refresh_hash.is_some()
            && prep.previous_refresh_hash == parsed.refresh_token_hash;

        if same_account_and_refresh {
            let mut reg = load_registry(&self.paths.registry_file)?;
            let (idx, _) = self.upsert_into_store(&mut reg, &new_raw, None, now)?;
            save_registry_codex(&self.paths.registry_file, &reg.codex)?;
            return Ok(LoginOutcome::UnchangedAccount {
                email: reg.codex[idx].email.clone(),
            });
        }

        let mut reg = load_registry(&self.paths.registry_file)?;
        let (idx, updated_existing) = self.upsert_into_store(&mut reg, &new_raw, alias, now)?;
        save_registry_codex(&self.paths.registry_file, &reg.codex)?;

        let mut notes = Vec::new();
        if fetch_quota {
            let (refreshed, warns) = self.refresh_indices_parallel(&mut reg, &[idx], now);
            if !refreshed.is_empty() {
                merge_quota_updates_codex(&self.paths.registry_file, &reg.codex[idx..=idx])?;
            }
            for w in warns {
                notes.push(format!("Quota refresh warning: {w}"));
            }
        }

        Ok(LoginOutcome::Added {
            account: Box::new(reg.codex[idx].clone()),
            row_number: idx + 1,
            updated_existing,
            desktop_running: false,
            desktop_restarted: false,
            notes,
        })
    }

    pub fn import_from_t3(
        &self,
        t3_root: Option<&Path>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<ImportReport, String> {
        let root = match t3_root {
            Some(p) => p.to_path_buf(),
            None => resolve_t3_userdata_dir()?,
        };
        if !root.exists() {
            return Err(format!(
                "T3 Code userdata directory not found at {}. Pass a path or set T3_USERDATA.",
                root.display()
            ));
        }

        let providers_dir = if root.join("providers").join("codex").is_dir() {
            Some(root.join("providers").join("codex"))
        } else if root.file_name().and_then(|s| s.to_str()) == Some("codex")
            && root
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                == Some("providers")
        {
            Some(root.clone())
        } else {
            None
        };

        let settings_path = if root.join("settings.json").is_file() {
            root.join("settings.json")
        } else {
            root.parent()
                .and_then(|p| p.parent())
                .map(|p| p.join("settings.json"))
                .unwrap_or_else(|| root.join("settings.json"))
        };
        let hash_to_id = load_t3_instance_hash_map(&settings_path, "codex");

        let mut sources: Vec<(PathBuf, Option<String>)> = Vec::new();
        if let Some(pdir) = providers_dir {
            let mut entries: Vec<PathBuf> = fs::read_dir(&pdir)
                .map_err(|e| format!("Failed to read {}: {e}", pdir.display()))?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            entries.sort();
            for dir in entries {
                let hash = dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let alias = hash_to_id.get(hash).cloned();
                for candidate in [
                    dir.join("auth.json"),
                    dir.join(".codex").join("auth.json"),
                    dir.join("codex").join("auth.json"),
                ] {
                    if candidate.is_file() {
                        sources.push((candidate, alias));
                        break;
                    }
                }
            }
        }

        // T3 Code's default single Codex provider uses the active ~/.codex/auth.json directly.
        if sources.is_empty() && self.paths.codex_auth_file.is_file() {
            sources.push((self.paths.codex_auth_file.clone(), None));
        }

        let mut reg = load_registry(&self.paths.registry_file)?;
        let mut report = ImportReport {
            imported: Vec::new(),
            updated: Vec::new(),
            skipped: Vec::new(),
            warnings: Vec::new(),
        };
        let mut touched_indices = BTreeSet::new();

        for (file, suggested_alias) in sources {
            let raw = match fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    report.skipped.push(format!("{}: {e}", file.display()));
                    continue;
                }
            };
            let parsed = match parse_codex_auth(&raw) {
                Ok(p) => p,
                Err(e) => {
                    report.skipped.push(format!("{}: {e}", file.display()));
                    continue;
                }
            };
            let existing_has_alias = reg
                .codex
                .iter()
                .find(|a| a.id == parsed.account_id)
                .and_then(|a| a.alias.as_ref())
                .is_some();
            let applied_alias = if existing_has_alias {
                None
            } else {
                suggested_alias
                    .filter(|cand| validate_alias(cand, &reg.codex, Some(&parsed.account_id)).is_ok())
            };

            let (idx, existed) =
                self.upsert_into_store(&mut reg, &raw, applied_alias.as_deref(), now)?;
            touched_indices.insert(idx);
            if existed {
                report.updated.push(reg.codex[idx].email.clone());
            } else {
                report.imported.push(reg.codex[idx].email.clone());
            }
        }

        save_registry_codex(&self.paths.registry_file, &reg.codex)?;
        if fetch_quota && !touched_indices.is_empty() {
            let idx_vec: Vec<usize> = touched_indices.into_iter().collect();
            let (refreshed, warns) = self.refresh_indices_parallel(&mut reg, &idx_vec, now);
            if !refreshed.is_empty() {
                merge_quota_updates_codex(&self.paths.registry_file, &reg.codex)?;
            }
            report.warnings.extend(warns);
        }

        Ok(report)
    }

    pub fn import_path(
        &self,
        path: Option<&Path>,
        alias: Option<&str>,
        fetch_quota: bool,
        now: DateTime<Utc>,
    ) -> Result<ImportReport, String> {
        let target_path = path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.paths.codex_accounts_dir.clone());

        let mut reg = load_registry(&self.paths.registry_file)?;
        let mut report = ImportReport {
            imported: Vec::new(),
            updated: Vec::new(),
            skipped: Vec::new(),
            warnings: Vec::new(),
        };

        let single_file = target_path.is_file();
        let legacy_aliases = if target_path.is_dir() {
            load_legacy_alias_map(&target_path)
        } else {
            HashMap::new()
        };

        let files: Vec<PathBuf> = if single_file {
            vec![target_path.clone()]
        } else if target_path.is_dir() {
            let mut list: Vec<PathBuf> = fs::read_dir(&target_path)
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
            list
        } else {
            return Err(format!(
                "Import path does not exist: {}",
                target_path.display()
            ));
        };

        let mut touched_indices = BTreeSet::new();

        for file in files {
            let raw = match fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    report.skipped.push(format!("{}: {e}", file.display()));
                    continue;
                }
            };
            let parsed = match parse_codex_auth(&raw) {
                Ok(p) => p,
                Err(e) => {
                    report.skipped.push(format!("{}: {e}", file.display()));
                    continue;
                }
            };

            let candidate_alias: Option<String> = if single_file {
                alias.map(ToOwned::to_owned)
            } else {
                legacy_aliases.get(&parsed.account_id).cloned().or_else(|| {
                    parsed
                        .email
                        .as_deref()
                        .zip(parsed.chatgpt_account_id.as_deref())
                        .and_then(|(em, aid)| {
                            legacy_aliases.get(&format!("{}::{aid}", em.to_lowercase())).cloned()
                        })
                })
            };

            let applied_alias = match candidate_alias {
                Some(al) => {
                    if let Err(err) = validate_alias(&al, &reg.codex, Some(&parsed.account_id)) {
                        if single_file {
                            return Err(err);
                        }
                        report.warnings.push(format!(
                            "Skipped alias '{al}' for {}: {err}",
                            parsed.email.as_deref().unwrap_or(&parsed.account_id)
                        ));
                        None
                    } else {
                        Some(al)
                    }
                }
                None => None,
            };

            let (idx, existed) =
                self.upsert_into_store(&mut reg, &raw, applied_alias.as_deref(), now)?;
            touched_indices.insert(idx);
            if existed {
                report.updated.push(reg.codex[idx].email.clone());
            } else {
                report.imported.push(reg.codex[idx].email.clone());
            }
        }

        save_registry_codex(&self.paths.registry_file, &reg.codex)?;

        if fetch_quota && !touched_indices.is_empty() {
            let idxs: Vec<usize> = touched_indices.into_iter().collect();
            let (refreshed, warns) = self.refresh_indices_parallel(&mut reg, &idxs, now);
            if !refreshed.is_empty() {
                merge_quota_updates_codex(&self.paths.registry_file, &reg.codex)?;
            }
            report.warnings.extend(warns);
        }

        Ok(report)
    }

    pub fn export_to_dir(&self, dir: &Path) -> Result<ExportReport, String> {
        let reg = load_registry(&self.paths.registry_file)?;
        if reg.codex.is_empty() {
            return Err("No saved Codex accounts to export.".into());
        }
        prepare_export_dir(dir)?;

        let mut used_lower = BTreeSet::new();
        let mut count = 0usize;
        for (i, acc) in reg.codex.iter().enumerate() {
            let Some(raw) = self.secrets.get(MANAGED_SERVICE, &codex_key(&acc.id))? else {
                return Err(format!(
                    "Codex account '{}' is missing from the OS keyring; aborting export.",
                    acc.email
                ));
            };
            let stem = unique_export_stem(acc, i, &mut used_lower);
            let out_path = dir.join(format!("{stem}.auth.json"));
            atomic_write_private(&out_path, raw.as_bytes())?;
            count += 1;
        }

        Ok(ExportReport {
            count,
            dir: dir.to_path_buf(),
        })
    }

    pub fn reset_credit(
        &self,
        query: &str,
        explicit_credit_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<CodexResetResult, String> {
        let mut reg = load_registry(&self.paths.registry_file)?;
        if let Some(active_raw) = self.read_active_raw()? {
            self.sync_active_if_managed(&reg, &active_raw);
        }
        let idx = resolve_selector(&reg.codex, query)?;
        let acc_id = reg.codex[idx].id.clone();
        let acc_email = reg.codex[idx].email.clone();

        let raw = self
            .secrets
            .get(MANAGED_SERVICE, &codex_key(&acc_id))?
            .ok_or_else(|| {
                format!("Codex account '{acc_email}' is missing from the OS keyring.")
            })?;
        let parsed = parse_codex_auth(&raw)?;
        if parsed.auth_mode != "chatgpt" {
            return Err(format!(
                "Account '{acc_email}' does not use ChatGPT authentication (cannot redeem reset credits)."
            ));
        }
        let (Some(access_token), Some(chatgpt_account_id)) =
            (parsed.access_token.as_deref(), parsed.chatgpt_account_id.as_deref())
        else {
            return Err(format!(
                "Account '{acc_email}' is missing ChatGPT access_token or account_id."
            ));
        };

        // Live-fetch reset credits if missing or stale (>60s)
        let needs_credit_fetch = reg.codex[idx]
            .quota
            .as_ref()
            .map(|q| {
                now - q.fetched_at > Duration::seconds(60)
                    || q.reset_credits
                        .as_ref()
                        .map(|rc| rc.cards.is_empty())
                        .unwrap_or(true)
            })
            .unwrap_or(true);

        let mut fetched_summary = None;
        let cards: Vec<ResetCreditCard> = if needs_credit_fetch {
            let summary = self
                .api
                .fetch_reset_credits(access_token, chatgpt_account_id)?;
            fetched_summary = Some(summary.clone());
            summary.cards
        } else {
            reg.codex[idx]
                .quota
                .as_ref()
                .and_then(|q| q.reset_credits.as_ref())
                .map(|rc| rc.cards.clone())
                .unwrap_or_default()
        };

        let chosen = select_reset_credit(&cards, explicit_credit_id)?;
        let credit_id = chosen.id.clone();
        let redeem_request_id = uuid::Uuid::new_v4().to_string();

        let outcome = self.api.consume_reset_credit(
            access_token,
            chatgpt_account_id,
            &credit_id,
            &redeem_request_id,
        )?;

        match outcome {
            ConsumeOutcome::Reset | ConsumeOutcome::AlreadyRedeemed => {
                // Best-effort refresh so stored quota & remaining credit cards stay up to date
                let (refreshed, _) = self.refresh_indices_parallel(&mut reg, &[idx], now);
                if refreshed.is_empty() {
                    // Refresh failed: update local cache in place so a retry within 60s
                    // never picks the already-redeemed card again.
                    let mut updated_cards = cards.clone();
                    for c in &mut updated_cards {
                        if c.id == credit_id {
                            c.status = "redeemed".into();
                        }
                    }
                    let remaining_local = updated_cards
                        .iter()
                        .filter(|c| c.status.eq_ignore_ascii_case("available"))
                        .count() as i64;
                    let avail_count = fetched_summary
                        .as_ref()
                        .and_then(|s| s.available_count)
                        .or_else(|| {
                            reg.codex[idx]
                                .quota
                                .as_ref()
                                .and_then(|q| q.reset_credits.as_ref())
                                .and_then(|rc| rc.available_count)
                        })
                        .map(|n| {
                            if outcome == ConsumeOutcome::Reset {
                                n.saturating_sub(1)
                            } else {
                                n
                            }
                        })
                        .unwrap_or(remaining_local);
                    let summary = crate::store::ResetCreditsSummary {
                        available_count: Some(avail_count),
                        cards: updated_cards,
                    };
                    match reg.codex[idx].quota.as_mut() {
                        Some(q) => q.reset_credits = Some(summary),
                        None => {
                            reg.codex[idx].quota = Some(crate::store::QuotaSnapshot {
                                fetched_at: now,
                                buckets: std::collections::BTreeMap::new(),
                                reset_credits: Some(summary),
                                group_models: std::collections::BTreeMap::new(),
                            });
                        }
                    }
                }
                merge_quota_updates_codex(&self.paths.registry_file, &reg.codex[idx..=idx])?;

                let rc = reg.codex[idx]
                    .quota
                    .as_ref()
                    .and_then(|q| q.reset_credits.as_ref());
                let avail_cards: Vec<&ResetCreditCard> = rc
                    .map(|r| {
                        r.cards
                            .iter()
                            .filter(|c| {
                                c.status.eq_ignore_ascii_case("available") && c.id != credit_id
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let remaining_credits = if !avail_cards.is_empty() {
                    Some(avail_cards.len() as i64)
                } else {
                    rc.and_then(|r| r.available_count).or(Some(0))
                };
                let next_expires_at = avail_cards.iter().filter_map(|c| c.expires_at).min();
                Ok(CodexResetResult {
                    account: reg.codex[idx].clone(),
                    outcome,
                    credit_id,
                    remaining_credits,
                    next_expires_at,
                })
            }
            ConsumeOutcome::NothingToReset => {
                Err("Nothing to reset — this account is not currently rate-limited.".into())
            }
            ConsumeOutcome::NoCredit => {
                Err("Backend reported no available reset credits for this account.".into())
            }
            ConsumeOutcome::HttpError(code) => {
                Err(format!("Reset credit consume API returned HTTP {code}"))
            }
            ConsumeOutcome::UnexpectedResponse => {
                Err("Unexpected response from reset credit consume endpoint.".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::CodexUsageFetch;
    use crate::secret::MemorySecretStore;
    use crate::store::{QuotaBucket, QuotaSnapshot, ResetCreditsSummary};
    use base64::Engine;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct MockCodexApi {
        consume_outcome: ConsumeOutcome,
        consumed_ids: Mutex<Vec<String>>,
    }

    impl MockCodexApi {
        fn ok() -> Self {
            Self {
                consume_outcome: ConsumeOutcome::Reset,
                consumed_ids: Mutex::new(Vec::new()),
            }
        }
    }

    impl CodexApi for MockCodexApi {
        fn fetch_usage(
            &self,
            _at: &str,
            _aid: &str,
            now: DateTime<Utc>,
        ) -> Result<CodexUsageFetch, String> {
            let mut buckets = BTreeMap::new();
            buckets.insert(
                "codex-5h".into(),
                QuotaBucket {
                    remaining_fraction: Some(0.75),
                    remaining_amount: None,
                    reset_time: Some(now + Duration::hours(2)),
                    reset_in_seconds: Some(7200),
                    disabled: false,
                },
            );
            Ok(CodexUsageFetch {
                plan_tier: Some("Team".into()),
                quota: QuotaSnapshot {
                    fetched_at: now,
                    buckets,
                    reset_credits: Some(ResetCreditsSummary {
                        available_count: Some(2),
                        cards: Vec::new(),
                    }),
                    group_models: BTreeMap::new(),
                },
            })
        }

        fn fetch_reset_credits(
            &self,
            _at: &str,
            _aid: &str,
        ) -> Result<ResetCreditsSummary, String> {
            let c1 = DateTime::parse_from_rfc3339("2026-07-01T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc);
            let c2 = DateTime::parse_from_rfc3339("2026-08-01T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc);
            Ok(ResetCreditsSummary {
                available_count: Some(2),
                cards: vec![
                    ResetCreditCard {
                        id: "cred-later".into(),
                        status: "available".into(),
                        expires_at: Some(c2),
                        title: Some("Full reset".into()),
                    },
                    ResetCreditCard {
                        id: "cred-soon".into(),
                        status: "available".into(),
                        expires_at: Some(c1),
                        title: Some("Full reset".into()),
                    },
                ],
            })
        }

        fn fetch_account_name(&self, _at: &str, aid: &str) -> Result<Option<String>, String> {
            if aid == "acc-team" {
                Ok(Some("Acme Corp".into()))
            } else {
                Ok(None)
            }
        }

        fn consume_reset_credit(
            &self,
            _at: &str,
            _aid: &str,
            credit_id: &str,
            redeem_request_id: &str,
        ) -> Result<ConsumeOutcome, String> {
            assert_eq!(redeem_request_id.len(), 36);
            self.consumed_ids.lock().unwrap().push(credit_id.to_owned());
            Ok(self.consume_outcome.clone())
        }
    }

    fn jwt(payload: serde_json::Value) -> String {
        let h = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("{h}.{b}.sig")
    }

    fn auth_json(email: &str, uid: &str, aid: &str, refresh: &str) -> String {
        serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": jwt(serde_json::json!({
                    "email": email,
                    "https://api.openai.com/auth": {
                        "chatgpt_user_id": uid,
                        "chatgpt_account_id": aid,
                        "chatgpt_plan_type": "plus"
                    }
                })),
                "access_token": jwt(serde_json::json!({"exp": 1890000000})),
                "refresh_token": refresh,
                "account_id": aid
            }
        })
        .to_string()
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T21:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn test_codex_import_legacy_dir_preserves_aliases_and_exports_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_roots(tmp.path().join("cfg"), tmp.path().join("codex"));
        let secrets = MemorySecretStore::new();
        let api = MockCodexApi::ok();
        let app = CodexApp::new(paths.clone(), &secrets, &api);

        // Seed legacy ~/.codex/accounts/ with registry.json + 2 auth files
        fs::create_dir_all(&paths.codex_accounts_dir).unwrap();
        let a1 = auth_json("alice@example.com", "u1", "acc-team", "rt_1");
        let a2 = auth_json("bob@example.com", "u2", "acc-pers", "rt_2");
        fs::write(paths.codex_accounts_dir.join("u1.json"), &a1).unwrap();
        fs::write(paths.codex_accounts_dir.join("u2.json"), &a2).unwrap();
        fs::write(
            paths.codex_accounts_dir.join("registry.json"),
            serde_json::json!({
                "accounts": [
                    {"chatgpt_user_id": "u1", "chatgpt_account_id": "acc-team", "email": "alice@example.com", "alias": "work"},
                    {"chatgpt_user_id": "u2", "chatgpt_account_id": "acc-pers", "email": "bob@example.com", "alias": "personal"}
                ]
            })
            .to_string(),
        )
        .unwrap();

        let report = app.import_path(None, None, true, now()).unwrap();
        assert_eq!(report.imported.len(), 2);

        let list = app.list_state(CodexRefreshMode::Cached, now()).unwrap();
        assert_eq!(list.accounts.len(), 2);
        let work = list.accounts.iter().find(|a| a.email == "alice@example.com").unwrap();
        assert_eq!(work.alias.as_deref(), Some("work"));
        assert_eq!(work.account_name.as_deref(), Some("Acme Corp"));

        // Export and verify verbatim auth.json files
        let export_dir = tmp.path().join("export");
        let exp = app.export_to_dir(&export_dir).unwrap();
        assert_eq!(exp.count, 2);
        assert!(export_dir.join("work.auth.json").is_file());
        assert!(export_dir.join("personal.auth.json").is_file());
        assert_eq!(fs::read_to_string(export_dir.join("work.auth.json")).unwrap(), a1);
    }

    #[test]
    fn test_codex_switch_auto_saves_unmanaged_and_login_rollback() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_roots(tmp.path().join("cfg"), tmp.path().join("codex"));
        let secrets = MemorySecretStore::new();
        let api = MockCodexApi::ok();
        let app = CodexApp::new(paths.clone(), &secrets, &api);

        let a1 = auth_json("alice@example.com", "u1", "acc-1", "rt_1");
        atomic_write_private(&paths.codex_auth_file, a1.as_bytes()).unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        // Unmanaged active account in auth.json
        let a2 = auth_json("bob@example.com", "u2", "acc-2", "rt_2");
        atomic_write_private(&paths.codex_auth_file, a2.as_bytes()).unwrap();

        let sw = app.switch_to("alice", false, now()).unwrap();
        assert_eq!(sw.auto_saved_previous.as_deref(), Some("bob@example.com"));
        assert_eq!(fs::read_to_string(&paths.codex_auth_file).unwrap(), a1);

        // Login cancel restores alice
        let prep = app.prepare_login(Some("new-acc"), now()).unwrap();
        assert!(!paths.codex_auth_file.exists());
        let outcome = app.finish_login(prep, Some("new-acc"), false, now()).unwrap();
        assert!(matches!(outcome, LoginOutcome::RestoredPrevious { .. }));
        assert_eq!(fs::read_to_string(&paths.codex_auth_file).unwrap(), a1);
    }

    #[test]
    fn test_codex_reset_credit_picks_soonest_expiring_and_redeems() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_roots(tmp.path().join("cfg"), tmp.path().join("codex"));
        let secrets = MemorySecretStore::new();
        let api = MockCodexApi::ok();
        let app = CodexApp::new(paths.clone(), &secrets, &api);

        let a1 = auth_json("alice@example.com", "u1", "acc-team", "rt_1");
        atomic_write_private(&paths.codex_auth_file, a1.as_bytes()).unwrap();
        app.save_current(Some("work"), false, now()).unwrap();

        let res = app.reset_credit("work", None, now()).unwrap();
        assert_eq!(res.outcome, ConsumeOutcome::Reset);
        assert_eq!(res.credit_id, "cred-soon");
        assert_eq!(res.remaining_credits, Some(1));
        assert_eq!(*api.consumed_ids.lock().unwrap(), vec!["cred-soon".to_string()]);
    }

    #[test]
    fn test_codex_status_syncs_refreshed_disk_auth_before_api_call() {
        struct TokenCheckingApi {
            expected_token: String,
        }
        impl CodexApi for TokenCheckingApi {
            fn fetch_usage(
                &self,
                at: &str,
                _aid: &str,
                now: DateTime<Utc>,
            ) -> Result<CodexUsageFetch, String> {
                if at != self.expected_token {
                    return Err("HTTP 401 stale keyring token used instead of fresh auth.json".into());
                }
                Ok(CodexUsageFetch {
                    plan_tier: Some("Plus".into()),
                    quota: QuotaSnapshot {
                        fetched_at: now,
                        buckets: BTreeMap::new(),
                        reset_credits: None,
                        group_models: BTreeMap::new(),
                    },
                })
            }
            fn fetch_reset_credits(&self, _at: &str, _aid: &str) -> Result<ResetCreditsSummary, String> {
                Err("unused".into())
            }
            fn fetch_account_name(&self, _at: &str, _aid: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn consume_reset_credit(&self, _: &str, _: &str, _: &str, _: &str) -> Result<ConsumeOutcome, String> {
                unreachable!()
            }
        }

        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_roots(tmp.path().join("cfg"), tmp.path().join("codex"));
        let secrets = MemorySecretStore::new();

        let fresh_at = jwt(serde_json::json!({"exp": 1990000000, "v": 2}));
        let api = TokenCheckingApi {
            expected_token: fresh_at.clone(),
        };
        let app = CodexApp::new(paths.clone(), &secrets, &api);

        let stale_raw = auth_json("alice@example.com", "u1", "acc-1", "rt_1");
        atomic_write_private(&paths.codex_auth_file, stale_raw.as_bytes()).unwrap();
        app.save_current(Some("alice"), false, now()).unwrap();

        // Simulate Codex CLI refreshing access_token in ~/.codex/auth.json
        let fresh_raw = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": jwt(serde_json::json!({
                    "email": "alice@example.com",
                    "https://api.openai.com/auth": {
                        "chatgpt_user_id": "u1",
                        "chatgpt_account_id": "acc-1",
                        "chatgpt_plan_type": "plus"
                    }
                })),
                "access_token": fresh_at,
                "refresh_token": "rt_1",
                "account_id": "acc-1"
            }
        })
        .to_string();
        atomic_write_private(&paths.codex_auth_file, fresh_raw.as_bytes()).unwrap();

        let report = app.status(false, false, now()).unwrap();
        assert!(report.warnings.is_empty(), "warnings: {:?}", report.warnings);
        assert!(report.active_account.unwrap().quota.is_some());
    }

    #[test]
    fn test_codex_reset_credit_fallback_count_and_marks_redeemed_on_refresh_failure() {
        struct FlakyPostRefreshApi {
            credits_calls: Mutex<usize>,
        }
        impl CodexApi for FlakyPostRefreshApi {
            fn fetch_usage(&self, _: &str, _: &str, _: DateTime<Utc>) -> Result<CodexUsageFetch, String> {
                Err("transient network error".into())
            }
            fn fetch_reset_credits(&self, _: &str, _: &str) -> Result<ResetCreditsSummary, String> {
                let mut n = self.credits_calls.lock().unwrap();
                *n += 1;
                Ok(ResetCreditsSummary {
                    available_count: Some(2),
                    cards: vec![
                        ResetCreditCard {
                            id: "c1".into(),
                            status: "available".into(),
                            expires_at: Some(DateTime::parse_from_rfc3339("2026-07-01T00:00:00Z").unwrap().with_timezone(&Utc)),
                            title: None,
                        },
                        ResetCreditCard {
                            id: "c2".into(),
                            status: "available".into(),
                            expires_at: Some(DateTime::parse_from_rfc3339("2026-08-01T00:00:00Z").unwrap().with_timezone(&Utc)),
                            title: None,
                        },
                    ],
                })
            }
            fn fetch_account_name(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn consume_reset_credit(&self, _: &str, _: &str, _: &str, _: &str) -> Result<ConsumeOutcome, String> {
                Ok(ConsumeOutcome::Reset)
            }
        }

        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_roots(tmp.path().join("cfg"), tmp.path().join("codex"));
        let secrets = MemorySecretStore::new();
        let api = FlakyPostRefreshApi {
            credits_calls: Mutex::new(0),
        };
        let app = CodexApp::new(paths.clone(), &secrets, &api);

        let a1 = auth_json("alice@example.com", "u1", "acc-1", "rt_1");
        atomic_write_private(&paths.codex_auth_file, a1.as_bytes()).unwrap();
        app.save_current(Some("work"), false, now()).unwrap();

        let r1 = app.reset_credit("work", None, now()).unwrap();
        assert_eq!(r1.credit_id, "c1");
        assert_eq!(r1.remaining_credits, Some(1));

        // Registry must have recorded c1 as redeemed so an immediate second reset picks c2, NOT c1!
        let reg = load_registry(&paths.registry_file).unwrap();
        let cards = &reg.codex[0].quota.as_ref().unwrap().reset_credits.as_ref().unwrap().cards;
        assert_eq!(cards.iter().find(|c| c.id == "c1").unwrap().status, "redeemed");
    }

    #[test]
    fn test_export_avoids_case_insensitive_and_reserved_name_collisions() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_roots(tmp.path().join("cfg"), tmp.path().join("codex"));
        let secrets = MemorySecretStore::new();
        let api = MockCodexApi::ok();
        let app = CodexApp::new(paths.clone(), &secrets, &api);

        let a1 = auth_json("Alice@example.com", "u1", "acc-1", "rt_1");
        let a2 = auth_json("alice@example.com", "u2", "acc-2", "rt_2");
        let a3 = auth_json("con", "u3", "acc-3", "rt_3");
        for raw in [&a1, &a2, &a3] {
            atomic_write_private(&paths.codex_auth_file, raw.as_bytes()).unwrap();
            app.save_current(None, false, now()).unwrap();
        }
        let export_dir = tmp.path().join("exp");
        let exp = app.export_to_dir(&export_dir).unwrap();
        assert_eq!(exp.count, 3);
        let names: Vec<String> = fs::read_dir(&export_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect();
        let unique_lower: BTreeSet<&String> = names.iter().collect();
        assert_eq!(unique_lower.len(), 3, "case-insensitive collision: {names:?}");
        assert!(!names.iter().any(|n| n == "con.auth.json"), "Windows reserved name used: {names:?}");
    }
}
