use crate::platform::fs::copy_to_temp_file;
use crate::platform::paths::{chrome_cookie_paths, firefox_profile_roots};
use std::path::Path;

pub fn query_firefox_cookies<F, T>(query_fn: F) -> Option<T>
where
    F: Fn(&rusqlite::Connection) -> Option<T>,
{
    for profiles_dir in firefox_profile_roots() {
        let Ok(entries) = std::fs::read_dir(&profiles_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let cookies_db = entry.path().join("cookies.sqlite");
            if !cookies_db.exists() {
                continue;
            }
            let _snapshot = copy_to_temp_file(&cookies_db, "remaining-firefox-cookies").ok();
            let db_path = _snapshot
                .as_ref()
                .map(|temp| temp.0.as_path())
                .unwrap_or(cookies_db.as_path());

            let Ok(conn) = rusqlite::Connection::open_with_flags(
                db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ) else {
                continue;
            };
            if let Some(found) = query_fn(&conn) {
                return Some(found);
            }
        }
    }
    None
}

pub fn decrypt_chrome_cookie() -> Result<Option<String>, String> {
    let mut last_error: Option<String> = None;

    for (cookie_db, local_state_path) in chrome_cookie_paths() {
        if !cookie_db.exists() {
            continue;
        }

        let temporary = match copy_to_temp_file(&cookie_db, "remaining-chrome-cookies") {
            Ok(temp) => temp,
            Err(error) => {
                last_error = Some(format!(
                    "Could not read Chrome cookie database ({}): {}",
                    cookie_db.display(),
                    error
                ));
                continue;
            }
        };

        let Ok(conn) = rusqlite::Connection::open_with_flags(
            &temporary.0,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) else {
            continue;
        };

        let Ok(encrypted) = conn.query_row(
            "SELECT encrypted_value FROM cookies WHERE host_key IN ('opencode.ai', '.opencode.ai') AND name='auth' ORDER BY expires_utc DESC LIMIT 1",
            [],
            |row| row.get::<_, Vec<u8>>(0),
        ) else {
            continue;
        };

        match decrypt_chrome_cookie_bytes(&encrypted, local_state_path.as_deref()) {
            Ok(Some(value)) => return Ok(Some(value)),
            Ok(None) => continue,
            Err(reason) => last_error = Some(reason),
        }
    }

    match last_error {
        Some(reason) => Err(reason),
        None => Ok(None),
    }
}

#[cfg(target_os = "windows")]
fn decrypt_chrome_cookie_bytes(
    encrypted: &[u8],
    local_state_path: Option<&Path>,
) -> Result<Option<String>, String> {
    let Some(local_state_path) = local_state_path else {
        return Ok(None);
    };
    let local_state = std::fs::read_to_string(local_state_path)
        .map_err(|error| format!("Could not read Chrome Local State: {}", error))?;
    let dpapi_key = extract_encrypted_key_from_local_state(&local_state)?;
    let master_key = dpapi_unprotect(&dpapi_key)?;
    decrypt_windows_chrome_value(encrypted, &master_key).map(Some)
}

#[cfg(target_os = "windows")]
fn extract_encrypted_key_from_local_state(local_state_json: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;

    let value: serde_json::Value = serde_json::from_str(local_state_json)
        .map_err(|error| format!("Invalid Chrome Local State JSON: {}", error))?;
    let encoded = value
        .get("os_crypt")
        .and_then(|v| v.get("encrypted_key"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Chrome Local State is missing os_crypt.encrypted_key".to_string())?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|error| format!("Invalid base64 in Chrome encrypted_key: {}", error))?;
    if !decoded.starts_with(b"DPAPI") {
        return Err("Chrome encrypted_key does not have DPAPI prefix".to_string());
    }
    Ok(decoded[5..].to_vec())
}

#[cfg(target_os = "windows")]
fn dpapi_unprotect(encrypted: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    if encrypted.is_empty() {
        return Err("DPAPI input is empty".to_string());
    }

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(encrypted.len())
            .map_err(|_| "DPAPI input exceeds u32 length".to_string())?,
        pbData: encrypted.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };

    if ok == 0 || output.pbData.is_null() {
        return Err("Windows DPAPI CryptUnprotectData failed for Chrome key".to_string());
    }

    let bytes =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        LocalFree(output.pbData as _);
    }
    Ok(bytes)
}

#[cfg(target_os = "windows")]
fn decrypt_windows_chrome_value(encrypted: &[u8], master_key: &[u8]) -> Result<String, String> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};

    if encrypted.starts_with(b"v20") {
        return Err(
            "Chrome v20 App-Bound cookie requires OPENCODE_GO_AUTH_COOKIE on Windows".to_string(),
        );
    }
    if !encrypted.starts_with(b"v10") {
        return Err("Unsupported Chrome cookie encryption format".to_string());
    }
    if encrypted.len() < 3 + 12 + 16 {
        return Err("Encrypted Chrome cookie is truncated".to_string());
    }

    let cipher = Aes256Gcm::new_from_slice(master_key)
        .map_err(|_| "Invalid Chrome AES-256-GCM master key length".to_string())?;
    let nonce = Nonce::from_slice(&encrypted[3..15]);
    let plaintext = cipher
        .decrypt(nonce, &encrypted[15..])
        .map_err(|_| "Failed to decrypt Chrome v10 cookie".to_string())?;

    String::from_utf8(plaintext)
        .map_err(|_| "Decrypted Chrome cookie is not valid UTF-8".to_string())
}

#[cfg(not(target_os = "windows"))]
fn decrypt_chrome_cookie_bytes(
    encrypted: &[u8],
    _local_state_path: Option<&Path>,
) -> Result<Option<String>, String> {
    use aes::cipher::{BlockDecryptMut, KeyIvInit};

    type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

    if encrypted.len() < 4 {
        return Ok(None);
    }
    let prefix = &encrypted[..3];
    if prefix != b"v11" && prefix != b"v10" {
        return Ok(None);
    }

    let Some((key, iterations)) = get_unix_chrome_safe_storage_key() else {
        return Ok(None);
    };

    let derived = derive_aes128_key(&key, iterations);
    let iv = [0x20u8; 16];
    let Some(decryptor) = Aes128CbcDec::new_from_slices(&derived, &iv).ok() else {
        return Ok(None);
    };
    let mut buf = encrypted[3..].to_vec();
    let Ok(plaintext) = decryptor.decrypt_padded_mut::<cbc::cipher::block_padding::Pkcs7>(&mut buf)
    else {
        return Ok(None);
    };

    Ok(String::from_utf8(plaintext.to_vec()).ok())
}

#[cfg(target_os = "linux")]
fn get_unix_chrome_safe_storage_key() -> Option<(Vec<u8>, u32)> {
    if let Ok(output) = std::process::Command::new("secret-tool")
        .args(["lookup", "application", "chrome"])
        .output()
    {
        if output.status.success() {
            let key = String::from_utf8_lossy(&output.stdout);
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.as_bytes().to_vec(), 1));
            }
        }
    }
    Some((b"peanuts".to_vec(), 1))
}

#[cfg(target_os = "macos")]
fn get_unix_chrome_safe_storage_key() -> Option<(Vec<u8>, u32)> {
    let output = std::process::Command::new("security")
        .args(["find-generic-password", "-w", "-s", "Chrome Safe Storage"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let key = String::from_utf8_lossy(&output.stdout);
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some((trimmed.as_bytes().to_vec(), 1003))
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn get_unix_chrome_safe_storage_key() -> Option<(Vec<u8>, u32)> {
    None
}

#[cfg(not(target_os = "windows"))]
fn derive_aes128_key(password: &[u8], iterations: u32) -> [u8; 16] {
    use hmac::Hmac;
    use pbkdf2::pbkdf2;

    let mut key = [0u8; 16];
    let _ = pbkdf2::<Hmac<sha1::Sha1>>(password, b"saltysalt", iterations, &mut key);
    key
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_v10_cookie_decrypts_and_v20_reports_guidance() {
        use super::*;
        use aes_gcm::aead::{Aead, KeyInit};
        use aes_gcm::{Aes256Gcm, Nonce};
        use base64::Engine as _;

        let master_key = [0x42u8; 32];
        let nonce_bytes = [0x11u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&master_key).unwrap();
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), b"cookie-secret".as_ref())
            .unwrap();

        let mut v10_payload = b"v10".to_vec();
        v10_payload.extend_from_slice(&nonce_bytes);
        v10_payload.extend_from_slice(&ciphertext);

        assert_eq!(
            decrypt_windows_chrome_value(&v10_payload, &master_key).unwrap(),
            "cookie-secret"
        );

        let v20_payload = b"v20encrypted-app-bound".to_vec();
        let err = decrypt_windows_chrome_value(&v20_payload, &master_key).unwrap_err();
        assert!(err.contains("v20"));
        assert!(err.contains("OPENCODE_GO_AUTH_COOKIE"));

        let mut dpapi_blob = b"DPAPI".to_vec();
        dpapi_blob.extend_from_slice(b"raw-key");
        let local_state = serde_json::json!({
            "os_crypt": {
                "encrypted_key": base64::engine::general_purpose::STANDARD.encode(dpapi_blob)
            }
        })
        .to_string();
        assert_eq!(
            extract_encrypted_key_from_local_state(&local_state).unwrap(),
            b"raw-key"
        );
    }
}
