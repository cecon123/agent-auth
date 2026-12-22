use std::collections::HashMap;
use std::sync::Mutex;

pub const ACTIVE_SERVICE: &str = "gemini";
pub const ACTIVE_USERNAME: &str = "antigravity";
pub const ACTIVE_LABEL: &str = "Password for 'antigravity' on 'gemini'";
pub const ACTIVE_USERNAME_UNIFIED: &str = "antigravity-unified";
pub const ACTIVE_LABEL_UNIFIED: &str = "Password for 'antigravity-unified' on 'gemini'";
pub const MANAGED_SERVICE: &str = "agent-auth";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Agy,
    Codex,
}

impl Provider {
    pub fn prefix(self) -> &'static str {
        match self {
            Provider::Agy => "agy",
            Provider::Codex => "codex",
        }
    }
}

pub fn managed_username(provider: Provider, account_id: &str) -> String {
    format!("{}::{account_id}", provider.prefix())
}

/// Windows CRED_MAX_CREDENTIAL_BLOB_SIZE is 2560 bytes; keep managed chunks safely below it.
pub const WIN_MAX_BLOB_SIZE: usize = 2560;
pub const WIN_CHUNK_SIZE: usize = 2048;
pub const WIN_CHUNK_PREFIX: &str = "__agy_auth_chunked__:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsWritePlan {
    /// Chunk payloads to write at `{target}#{i}` BEFORE updating `target`.
    pub chunks: Vec<String>,
    /// Final value to write to `target` (either raw payload or chunk header).
    pub primary_value: String,
    /// Stale chunk indices to delete AFTER `target` has been atomically updated.
    pub stale_chunk_indices: Vec<usize>,
}

pub fn plan_windows_write(
    service: &str,
    value: &str,
    old_chunk_count: Option<usize>,
) -> Result<WindowsWritePlan, String> {
    let old_n = old_chunk_count.unwrap_or(0);
    if service == ACTIVE_SERVICE {
        if value.len() > WIN_MAX_BLOB_SIZE {
            return Err(format!(
                "Active Antigravity credential ({} bytes) exceeds Windows Credential Manager's {WIN_MAX_BLOB_SIZE}-byte limit",
                value.len()
            ));
        }
        return Ok(WindowsWritePlan {
            chunks: Vec::new(),
            primary_value: value.to_owned(),
            stale_chunk_indices: (0..old_n).collect(),
        });
    }

    let chunks = split_for_windows_blob(value);
    if chunks.len() == 1 {
        Ok(WindowsWritePlan {
            chunks: Vec::new(),
            primary_value: chunks.into_iter().next().unwrap(),
            stale_chunk_indices: (0..old_n).collect(),
        })
    } else {
        let new_n = chunks.len();
        let stale = if old_n > new_n {
            (new_n..old_n).collect()
        } else {
            Vec::new()
        };
        Ok(WindowsWritePlan {
            chunks,
            primary_value: format!("{WIN_CHUNK_PREFIX}{new_n}"),
            stale_chunk_indices: stale,
        })
    }
}

pub trait SecretStore {
    fn get(&self, service: &str, username: &str) -> Result<Option<String>, String>;
    fn set(&self, service: &str, username: &str, label: &str, value: &str) -> Result<(), String>;
    fn delete(&self, service: &str, username: &str) -> Result<(), String>;
}

pub fn split_for_windows_blob(value: &str) -> Vec<String> {
    if value.len() <= WIN_CHUNK_SIZE {
        return vec![value.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        if rest.len() <= WIN_CHUNK_SIZE {
            chunks.push(rest.to_owned());
            break;
        }
        let mut split_at = WIN_CHUNK_SIZE;
        while split_at > 0 && !rest.is_char_boundary(split_at) {
            split_at -= 1;
        }
        chunks.push(rest[..split_at].to_owned());
        rest = &rest[split_at..];
    }
    chunks
}

pub fn parse_chunk_header(header: &str) -> Option<usize> {
    let rest = header.strip_prefix(WIN_CHUNK_PREFIX)?;
    rest.parse::<usize>().ok().filter(|&n| n > 0)
}

pub fn windows_target_name(service: &str, username: &str) -> String {
    format!("{service}:{username}")
}

#[derive(Default)]
pub struct MemorySecretStore {
    items: Mutex<HashMap<(String, String), (String, String)>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn label_of(&self, service: &str, username: &str) -> Option<String> {
        let map = self.items.lock().unwrap();
        map.get(&(service.to_owned(), username.to_owned()))
            .map(|(l, _)| l.clone())
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, service: &str, username: &str) -> Result<Option<String>, String> {
        let map = self.items.lock().unwrap();
        Ok(map
            .get(&(service.to_owned(), username.to_owned()))
            .map(|(_, v)| v.clone()))
    }

    fn set(&self, service: &str, username: &str, label: &str, value: &str) -> Result<(), String> {
        let mut map = self.items.lock().unwrap();
        map.insert(
            (service.to_owned(), username.to_owned()),
            (label.to_owned(), value.to_owned()),
        );
        Ok(())
    }

    fn delete(&self, service: &str, username: &str) -> Result<(), String> {
        let mut map = self.items.lock().unwrap();
        map.remove(&(service.to_owned(), username.to_owned()));
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub struct LinuxSecretService;

#[cfg(target_os = "linux")]
impl LinuxSecretService {
    fn connect() -> Result<secret_service::blocking::SecretService<'static>, String> {
        secret_service::blocking::SecretService::connect(secret_service::EncryptionType::Dh)
            .map_err(|e| {
                format!(
                    "Failed to connect to Linux Secret Service keyring (is GNOME Keyring/KWallet unlocked and D-Bus active?): {e}"
                )
            })
    }

    fn default_collection<'a>(
        ss: &'a secret_service::blocking::SecretService<'a>,
    ) -> Result<secret_service::blocking::Collection<'a>, String> {
        let collection = ss.get_default_collection().map_err(|e| {
            format!("Failed to open default OS keyring collection (GNOME Keyring/KWallet): {e}")
        })?;
        if collection
            .is_locked()
            .map_err(|e| format!("Failed to check keyring lock state: {e}"))?
        {
            collection.unlock().map_err(|e| {
                format!("OS keyring is locked and could not be unlocked: {e}")
            })?;
        }
        Ok(collection)
    }
}

#[cfg(target_os = "linux")]
impl SecretStore for LinuxSecretService {
    fn get(&self, service: &str, username: &str) -> Result<Option<String>, String> {
        let ss = Self::connect()?;
        let collection = Self::default_collection(&ss)?;
        let attrs = HashMap::from([("service", service), ("username", username)]);
        let items = collection
            .search_items(attrs)
            .map_err(|e| format!("Failed to search OS keyring: {e}"))?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        if item
            .is_locked()
            .map_err(|e| format!("Failed to check keyring item lock state: {e}"))?
        {
            item.unlock()
                .map_err(|e| format!("Failed to unlock keyring item: {e}"))?;
        }
        let bytes = item
            .get_secret()
            .map_err(|e| format!("Failed to read secret from OS keyring: {e}"))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| "Secret in OS keyring is not valid UTF-8".to_string())?;
        Ok(Some(text))
    }

    fn set(&self, service: &str, username: &str, label: &str, value: &str) -> Result<(), String> {
        let ss = Self::connect()?;
        let collection = Self::default_collection(&ss)?;
        let attrs = HashMap::from([("service", service), ("username", username)]);
        collection
            .create_item(label, attrs, value.as_bytes(), true, "text/plain")
            .map_err(|e| format!("Failed to store secret in OS keyring: {e}"))?;
        Ok(())
    }

    fn delete(&self, service: &str, username: &str) -> Result<(), String> {
        let ss = Self::connect()?;
        let collection = Self::default_collection(&ss)?;
        let attrs = HashMap::from([("service", service), ("username", username)]);
        let items = collection
            .search_items(attrs)
            .map_err(|e| format!("Failed to search OS keyring for deletion: {e}"))?;
        for item in items {
            item.delete()
                .map_err(|e| format!("Failed to delete item from OS keyring: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(windows)]
pub struct WindowsCredentialStore;

#[cfg(windows)]
impl WindowsCredentialStore {
    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_raw(target: &str) -> Result<Option<String>, String> {
        use std::ptr;
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{
            CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
        };

        let wide_target = Self::to_wide(target);
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(format!("Windows Credential Manager read failed (code {err})"));
        }
        let result = unsafe {
            let cred = &*cred_ptr;
            if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                Ok(Some(String::new()))
            } else {
                let slice = std::slice::from_raw_parts(
                    cred.CredentialBlob,
                    cred.CredentialBlobSize as usize,
                );
                String::from_utf8(slice.to_vec())
                    .map(Some)
                    .map_err(|_| "Credential in Windows Credential Manager is not valid UTF-8".into())
            }
        };
        unsafe {
            CredFree(cred_ptr as *const _);
        }
        result
    }

    fn write_raw(target: &str, username: &str, comment: &str, value: &str) -> Result<(), String> {
        use std::ptr;
        use windows_sys::Win32::Foundation::{FILETIME, GetLastError};
        use windows_sys::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };

        let mut wide_target = Self::to_wide(target);
        let mut wide_user = Self::to_wide(username);
        let mut wide_comment = Self::to_wide(comment);
        let mut blob = value.as_bytes().to_vec();

        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: wide_target.as_mut_ptr(),
            Comment: wide_comment.as_mut_ptr(),
            LastWritten: FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: if blob.is_empty() {
                ptr::null_mut()
            } else {
                blob.as_mut_ptr()
            },
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: ptr::null_mut(),
            TargetAlias: ptr::null_mut(),
            UserName: wide_user.as_mut_ptr(),
        };

        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("Windows Credential Manager write failed (code {err})"));
        }
        Ok(())
    }

    fn delete_raw(target: &str) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};

        let wide_target = Self::to_wide(target);
        let ok = unsafe { CredDeleteW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_NOT_FOUND {
                return Err(format!("Windows Credential Manager delete failed (code {err})"));
            }
        }
        Ok(())
    }

    fn delete_chunks(base_target: &str) -> Result<(), String> {
        if let Some(existing) = Self::read_raw(base_target)? {
            if let Some(count) = parse_chunk_header(&existing) {
                for i in 0..count {
                    Self::delete_raw(&format!("{base_target}#{i}"))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl SecretStore for WindowsCredentialStore {
    fn get(&self, service: &str, username: &str) -> Result<Option<String>, String> {
        let target = windows_target_name(service, username);
        let Some(raw) = Self::read_raw(&target)? else {
            return Ok(None);
        };
        if let Some(count) = parse_chunk_header(&raw) {
            let mut combined = String::new();
            for i in 0..count {
                let part = Self::read_raw(&format!("{target}#{i}"))?.ok_or_else(|| {
                    format!("Missing chunk #{i} for '{target}' in Windows Credential Manager")
                })?;
                combined.push_str(&part);
            }
            return Ok(Some(combined));
        }
        Ok(Some(raw))
    }

    fn set(&self, service: &str, username: &str, label: &str, value: &str) -> Result<(), String> {
        let target = windows_target_name(service, username);
        let old_chunk_count = Self::read_raw(&target)?
            .and_then(|existing| parse_chunk_header(&existing));
        let plan = plan_windows_write(service, value, old_chunk_count)?;

        // Write new chunks first, then update primary target, then delete stale surplus chunks
        // so a partial failure never destroys previously readable data.
        for (i, chunk) in plan.chunks.iter().enumerate() {
            Self::write_raw(&format!("{target}#{i}"), username, label, chunk)?;
        }
        Self::write_raw(&target, username, label, &plan.primary_value)?;
        for stale_idx in plan.stale_chunk_indices {
            let _ = Self::delete_raw(&format!("{target}#{stale_idx}"));
        }
        Ok(())
    }

    fn delete(&self, service: &str, username: &str) -> Result<(), String> {
        let target = windows_target_name(service, username);
        Self::delete_chunks(&target)?;
        Self::delete_raw(&target)
    }
}

#[cfg(target_os = "linux")]
pub type PlatformSecretStore = LinuxSecretService;

#[cfg(windows)]
pub type PlatformSecretStore = WindowsCredentialStore;

#[cfg(target_os = "linux")]
pub fn platform_secret_store() -> PlatformSecretStore {
    LinuxSecretService
}

#[cfg(windows)]
pub fn platform_secret_store() -> PlatformSecretStore {
    WindowsCredentialStore
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_memory_secret_store_crud() {
        let store = MemorySecretStore::new();
        assert_eq!(store.get("gemini", "antigravity").unwrap(), None);

        store
            .set("gemini", "antigravity", ACTIVE_LABEL, "secret-v1")
            .unwrap();
        assert_eq!(
            store.get("gemini", "antigravity").unwrap().as_deref(),
            Some("secret-v1")
        );
        assert_eq!(
            store.label_of("gemini", "antigravity").as_deref(),
            Some(ACTIVE_LABEL)
        );

        store
            .set("gemini", "antigravity", ACTIVE_LABEL, "secret-v2")
            .unwrap();
        assert_eq!(
            store.get("gemini", "antigravity").unwrap().as_deref(),
            Some("secret-v2")
        );

        store.delete("gemini", "antigravity").unwrap();
        assert_eq!(store.get("gemini", "antigravity").unwrap(), None);
        store.delete("gemini", "antigravity").unwrap();
    }

    #[test]
    fn test_active_constants_match_antigravity_schema() {
        assert_eq!(ACTIVE_SERVICE, "gemini");
        assert_eq!(ACTIVE_USERNAME, "antigravity");
        assert_eq!(ACTIVE_LABEL, "Password for 'antigravity' on 'gemini'");
        assert_eq!(ACTIVE_USERNAME_UNIFIED, "antigravity-unified");
        assert_eq!(
            ACTIVE_LABEL_UNIFIED,
            "Password for 'antigravity-unified' on 'gemini'"
        );
        assert_eq!(windows_target_name("gemini", "antigravity"), "gemini:antigravity");
        assert_eq!(
            windows_target_name("gemini", "antigravity-unified"),
            "gemini:antigravity-unified"
        );
    }

    #[test]
    fn test_windows_blob_chunking_utf8_safe() {
        let small = "hello";
        assert_eq!(split_for_windows_blob(small), vec!["hello".to_string()]);

        // Mix ASCII and multi-byte UTF-8 chars exceeding WIN_CHUNK_SIZE
        let big = "é".repeat(1500); // 3000 bytes
        let chunks = split_for_windows_blob(&big);
        assert!(chunks.len() >= 2);
        for c in &chunks {
            assert!(c.len() <= WIN_CHUNK_SIZE);
        }
        assert_eq!(chunks.concat(), big);

        let header = format!("{WIN_CHUNK_PREFIX}{}", chunks.len());
        assert_eq!(parse_chunk_header(&header), Some(chunks.len()));
        assert_eq!(parse_chunk_header("normal-json"), None);
    }

    #[test]
    fn test_plan_windows_write_never_chunks_active_and_cleans_surplus_after_write() {
        // Active credential between 2049..=2560 bytes must NEVER be chunked (go-keyring reads verbatim)
        let active_2300 = "x".repeat(2300);
        let plan = plan_windows_write(ACTIVE_SERVICE, &active_2300, None).unwrap();
        assert_eq!(plan.chunks.len(), 0);
        assert_eq!(plan.primary_value, active_2300);

        // Active credential > 2560 bytes must return a clear error rather than corrupting active slot
        let active_3000 = "x".repeat(3000);
        assert!(plan_windows_write(ACTIVE_SERVICE, &active_3000, None).is_err());

        // Managed credential shrinking from 4 chunks to 2 chunks deletes only surplus indices [2, 3]
        let managed_3000 = "a".repeat(3000);
        let plan = plan_windows_write(MANAGED_SERVICE, &managed_3000, Some(4)).unwrap();
        assert_eq!(plan.chunks.len(), 2);
        assert_eq!(plan.primary_value, format!("{WIN_CHUNK_PREFIX}2"));
        assert_eq!(plan.stale_chunk_indices, vec![2, 3]);

        // Managed credential shrinking from 3 chunks to unchunked deletes [0, 1, 2] AFTER primary write
        let plan = plan_windows_write(MANAGED_SERVICE, "small", Some(3)).unwrap();
        assert_eq!(plan.chunks.len(), 0);
        assert_eq!(plan.primary_value, "small");
        assert_eq!(plan.stale_chunk_indices, vec![0, 1, 2]);
    }
}
