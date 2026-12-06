use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError, LocalFree};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

pub const AGY_CRED_TARGET: &str = "gemini:antigravity";
pub const AGY_CRED_USER: &str = "antigravity";

static WINCRED_MUTEX: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericCredential {
    pub user_name: String,
    pub blob: Vec<u8>,
    pub persist: u32,
}

impl GenericCredential {
    pub fn for_agy(blob: Vec<u8>) -> Self {
        Self {
            user_name: AGY_CRED_USER.to_string(),
            blob,
            persist: CRED_PERSIST_LOCAL_MACHINE,
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

pub fn read_generic(target: &str) -> Result<Option<GenericCredential>, String> {
    let wide_target = to_wide_null(target);
    let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();

    let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err == ERROR_NOT_FOUND {
            return Ok(None);
        }
        return Err(format!("CredReadW failed for '{}' (error {})", target, err));
    }
    if cred_ptr.is_null() {
        return Ok(None);
    }

    let result = unsafe {
        let cred = &*cred_ptr;
        let user_name = wide_ptr_to_string(cred.UserName);
        let blob = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                .to_vec()
        };
        let persist = if cred.Persist == 0 {
            CRED_PERSIST_LOCAL_MACHINE
        } else {
            cred.Persist
        };
        GenericCredential {
            user_name,
            blob,
            persist,
        }
    };
    unsafe {
        CredFree(cred_ptr as _);
    }
    Ok(Some(result))
}

pub fn write_generic(target: &str, cred: &GenericCredential) -> Result<(), String> {
    let mut wide_target = to_wide_null(target);
    let mut wide_user = to_wide_null(&cred.user_name);
    let mut blob = cred.blob.clone();
    let blob_len =
        u32::try_from(blob.len()).map_err(|_| "Credential blob exceeds u32 length".to_string())?;

    let raw = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: wide_target.as_mut_ptr(),
        Comment: std::ptr::null_mut(),
        LastWritten: windows_sys::Win32::Foundation::FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        CredentialBlobSize: blob_len,
        CredentialBlob: if blob.is_empty() {
            std::ptr::null_mut()
        } else {
            blob.as_mut_ptr()
        },
        Persist: if cred.persist == 0 {
            CRED_PERSIST_LOCAL_MACHINE
        } else {
            cred.persist
        },
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: std::ptr::null_mut(),
        UserName: wide_user.as_mut_ptr(),
    };

    let ok = unsafe { CredWriteW(&raw, 0) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!(
            "CredWriteW failed for '{}' (error {})",
            target, err
        ));
    }
    Ok(())
}

pub fn delete_generic(target: &str) -> Result<(), String> {
    let wide_target = to_wide_null(target);
    let ok = unsafe { CredDeleteW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_NOT_FOUND {
            return Err(format!(
                "CredDeleteW failed for '{}' (error {})",
                target, err
            ));
        }
    }
    Ok(())
}

pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| "DPAPI input exceeds u32 length".to_string())?,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err("Windows DPAPI CryptProtectData failed".to_string());
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        LocalFree(output.pbData as _);
    }
    Ok(bytes)
}

pub fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() {
        return Err("DPAPI ciphertext is empty".to_string());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| "DPAPI input exceeds u32 length".to_string())?,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 || output.pbData.is_null() {
        return Err("Windows DPAPI CryptUnprotectData failed".to_string());
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        LocalFree(output.pbData as _);
    }
    Ok(bytes)
}

pub fn save_dpapi_credential(path: &Path, cred: &GenericCredential) -> Result<(), String> {
    let json = serde_json::to_vec(cred)
        .map_err(|e| format!("Could not serialize Windows credential: {}", e))?;
    let protected = dpapi_protect(&json)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create credential dir: {}", e))?;
    }
    let temporary = path.with_extension(format!(
        "dpapi.tmp-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let write_res =
        std::fs::write(&temporary, &protected).and_then(|_| std::fs::rename(&temporary, path));
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Could not save protected credential: {}", err));
    }
    Ok(())
}

pub fn load_dpapi_credential(path: &Path) -> Result<GenericCredential, String> {
    let protected =
        std::fs::read(path).map_err(|e| format!("Could not read protected credential: {}", e))?;
    let plain = dpapi_unprotect(&protected)?;
    serde_json::from_slice(&plain)
        .map_err(|e| format!("Could not decode protected credential: {}", e))
}

fn state_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("remaining")
}

fn lock_file_path() -> PathBuf {
    state_dir().join("agy-wincred.lock")
}

fn backup_file_path() -> PathBuf {
    state_dir().join("agy-wincred-backup.dpapi")
}

/// Restores a crash-recovery backup of the user's primary Antigravity credential if one exists.
pub fn restore_backup_if_needed() {
    let backup = backup_file_path();
    if !backup.exists() {
        return;
    }
    if let Ok(cred) = load_dpapi_credential(&backup) {
        if write_generic(AGY_CRED_TARGET, &cred).is_ok() {
            let _ = std::fs::remove_file(&backup);
        }
    }
}

/// Cross-process + in-process lock protecting Windows Credential Manager access for `agy`.
pub struct AgyCredentialLock {
    _guard: MutexGuard<'static, ()>,
    lock_path: PathBuf,
}

impl AgyCredentialLock {
    pub fn acquire(wait: Duration) -> Result<Self, String> {
        let guard = match WINCRED_MUTEX.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let dir = state_dir();
        let _ = std::fs::create_dir_all(&dir);
        let lock_path = lock_file_path();
        let deadline = Instant::now() + wait;

        loop {
            match crate::platform::fs::open_private_new_file(&lock_path) {
                Ok(_) => {
                    // If a previous process crashed while swapped, restore primary credential first.
                    restore_backup_if_needed();
                    return Ok(Self {
                        _guard: guard,
                        lock_path,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&lock_path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|age| age.as_secs() > 180);
                    if stale {
                        let _ = std::fs::remove_file(&lock_path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err("Timed out waiting for Antigravity credential lock".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(err) => {
                    return Err(format!(
                        "Could not acquire Antigravity credential lock: {}",
                        err
                    ));
                }
            }
        }
    }
}

impl Drop for AgyCredentialLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// Temporarily swaps `AGY_CRED_TARGET` in Windows Credential Manager, with
/// DPAPI crash-recovery backup and guaranteed restoration on `Drop`.
pub struct CredentialSwapGuard {
    _lock: AgyCredentialLock,
    target: String,
    original: Option<GenericCredential>,
    backup_path: Option<PathBuf>,
}

impl CredentialSwapGuard {
    pub fn begin(wait: Duration) -> Result<Self, String> {
        Self::begin_for_target(AGY_CRED_TARGET, Some(backup_file_path()), wait)
    }

    fn begin_for_target(
        target: &str,
        backup_path: Option<PathBuf>,
        wait: Duration,
    ) -> Result<Self, String> {
        let lock = AgyCredentialLock::acquire(wait)?;
        let original = read_generic(target)?;
        if let (Some(cred), Some(backup)) = (&original, &backup_path) {
            save_dpapi_credential(backup, cred)?;
        }
        Ok(Self {
            _lock: lock,
            target: target.to_string(),
            original,
            backup_path,
        })
    }

    pub fn clear_active(&self) -> Result<(), String> {
        delete_generic(&self.target)
    }

    pub fn activate(&self, cred: &GenericCredential) -> Result<(), String> {
        write_generic(&self.target, cred)
    }

    pub fn read_active(&self) -> Result<Option<GenericCredential>, String> {
        read_generic(&self.target)
    }
}

impl Drop for CredentialSwapGuard {
    fn drop(&mut self) {
        let restored = match &self.original {
            Some(cred) => write_generic(&self.target, cred).is_ok(),
            None => delete_generic(&self.target).is_ok(),
        };
        if restored {
            if let Some(backup) = &self.backup_path {
                let _ = std::fs::remove_file(backup);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_and_swap_guard_restore_original() {
        let sample = GenericCredential::for_agy(br#"{"access_token":"demo-1"}"#.to_vec());
        let dir =
            std::env::temp_dir().join(format!("remaining-wincred-test-{}", std::process::id()));
        let path = dir.join("cred.dpapi");
        save_dpapi_credential(&path, &sample).unwrap();
        let loaded = load_dpapi_credential(&path).unwrap();
        assert_eq!(loaded, sample);

        let test_target = format!("remaining-unit-test:{}", std::process::id());
        write_generic(&test_target, &sample).unwrap();
        {
            let guard = CredentialSwapGuard::begin_for_target(
                &test_target,
                Some(dir.join("backup.dpapi")),
                Duration::from_secs(5),
            )
            .unwrap();
            let second = GenericCredential::for_agy(br#"{"access_token":"demo-2"}"#.to_vec());
            guard.activate(&second).unwrap();
            assert_eq!(guard.read_active().unwrap(), Some(second));
        }
        assert_eq!(read_generic(&test_target).unwrap(), Some(sample));
        delete_generic(&test_target).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
