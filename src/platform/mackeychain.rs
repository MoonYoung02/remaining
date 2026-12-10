use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const AGY_KEYCHAIN_SERVICE: &str = "gemini";
pub const AGY_KEYCHAIN_ACCOUNT: &str = "antigravity";

static MACKEYCHAIN_MUTEX: Mutex<()> = Mutex::new(());

fn escape_security_arg(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

/// Decodes `security find-generic-password -w` output back into raw secret bytes.
/// `security -w` prints printable UTF-8 directly, or hex-encodes values that
/// contain newlines / non-ASCII / control bytes.
fn decode_security_output(stdout: &str) -> Vec<u8> {
    let trimmed = stdout.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Some(stripped) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        && let Some(decoded) = decode_hex(stripped)
    {
        return decoded;
    }
    if !trimmed.starts_with('{')
        && !trimmed.starts_with("go-keyring-base64:")
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
        && let Some(decoded) = decode_hex(trimmed)
    {
        return decoded;
    }
    trimmed.as_bytes().to_vec()
}

pub fn read_generic(service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
    let output = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not run /usr/bin/security: {}", err))?;

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let bytes = decode_security_output(&stdout);
        return Ok((!bytes.is_empty()).then_some(bytes));
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    // Exit status 44 is errSecItemNotFound.
    if output.status.code() == Some(44)
        || stderr.contains("could not be found")
        || stderr.contains("SecKeychainSearchCopyNext")
    {
        return Ok(None);
    }

    let detail = stderr.trim();
    Err(if detail.is_empty() {
        format!(
            "macOS Keychain read failed for '{}/{}' (exit {:?})",
            service,
            account,
            output.status.code()
        )
    } else {
        format!(
            "macOS Keychain read failed for '{}/{}': {}",
            service, account, detail
        )
    })
}

pub fn write_generic(service: &str, account: &str, blob: &[u8]) -> Result<(), String> {
    let hex = encode_hex(blob);
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("Could not launch /usr/bin/security: {}", err))?;

    if let Some(mut stdin) = child.stdin.take() {
        let cmd = format!(
            "add-generic-password -U -a \"{}\" -s \"{}\" -X {}\n",
            escape_security_arg(account),
            escape_security_arg(service),
            hex
        );
        stdin
            .write_all(cmd.as_bytes())
            .map_err(|err| format!("Could not write to /usr/bin/security: {}", err))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|err| format!("Could not wait for /usr/bin/security: {}", err))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || stderr.contains("security:") {
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("macOS Keychain write failed for '{}/{}'", service, account)
        } else {
            format!(
                "macOS Keychain write failed for '{}/{}': {}",
                service, account, detail
            )
        });
    }
    Ok(())
}

pub fn delete_generic(service: &str, account: &str) -> Result<(), String> {
    let output = Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", service, "-a", account])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Could not run /usr/bin/security: {}", err))?;

    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(44)
        || stderr.contains("could not be found")
        || stderr.contains("SecKeychainSearchCopyNext")
    {
        return Ok(());
    }
    let detail = stderr.trim();
    Err(if detail.is_empty() {
        format!("macOS Keychain delete failed for '{}/{}'", service, account)
    } else {
        format!(
            "macOS Keychain delete failed for '{}/{}': {}",
            service, account, detail
        )
    })
}

pub fn save_credential_file(path: &Path, blob: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create credential dir: {}", e))?;
    }
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let write_res = std::fs::write(&temporary, blob)
        .and_then(|_| crate::platform::fs::set_file_mode(&temporary, 0o600))
        .and_then(|_| std::fs::rename(&temporary, path));
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Could not save credential file: {}", err));
    }
    Ok(())
}

pub fn load_credential_file(path: &Path) -> Result<Vec<u8>, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("Could not read credential file: {}", e))?;
    if bytes.is_empty() {
        return Err("Saved credential file is empty".to_string());
    }
    Ok(bytes)
}

fn state_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("remaining")
}

fn lock_file_path() -> PathBuf {
    state_dir().join("agy-keychain.lock")
}

fn backup_file_path() -> PathBuf {
    state_dir().join("agy-keychain-backup")
}

/// Restores a crash-recovery backup of the user's primary Antigravity Keychain item if one exists.
pub fn restore_backup_if_needed() {
    let backup = backup_file_path();
    if !backup.exists() {
        return;
    }
    if let Ok(blob) = load_credential_file(&backup)
        && write_generic(AGY_KEYCHAIN_SERVICE, AGY_KEYCHAIN_ACCOUNT, &blob).is_ok()
    {
        let _ = std::fs::remove_file(&backup);
    }
}

/// Cross-process + in-process lock protecting macOS Keychain access for `agy`.
pub struct AgyCredentialLock {
    _guard: MutexGuard<'static, ()>,
    lock_path: PathBuf,
}

impl AgyCredentialLock {
    pub fn acquire(wait: Duration) -> Result<Self, String> {
        let guard = match MACKEYCHAIN_MUTEX.lock() {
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
                        return Err("Timed out waiting for Antigravity Keychain lock".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(err) => {
                    return Err(format!(
                        "Could not acquire Antigravity Keychain lock: {}",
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

/// Temporarily swaps `gemini/antigravity` in macOS Keychain with crash-recovery
/// backup and guaranteed restoration on `Drop`.
pub struct CredentialSwapGuard {
    _lock: AgyCredentialLock,
    service: String,
    account: String,
    original: Option<Vec<u8>>,
    backup_path: Option<PathBuf>,
}

impl CredentialSwapGuard {
    pub fn begin(wait: Duration) -> Result<Self, String> {
        Self::begin_for_item(
            AGY_KEYCHAIN_SERVICE,
            AGY_KEYCHAIN_ACCOUNT,
            Some(backup_file_path()),
            wait,
        )
    }

    fn begin_for_item(
        service: &str,
        account: &str,
        backup_path: Option<PathBuf>,
        wait: Duration,
    ) -> Result<Self, String> {
        let lock = AgyCredentialLock::acquire(wait)?;
        let original = read_generic(service, account)?;
        if let (Some(blob), Some(backup)) = (&original, &backup_path) {
            save_credential_file(backup, blob)?;
        }
        Ok(Self {
            _lock: lock,
            service: service.to_string(),
            account: account.to_string(),
            original,
            backup_path,
        })
    }

    pub fn clear_active(&self) -> Result<(), String> {
        delete_generic(&self.service, &self.account)
    }

    pub fn activate(&self, blob: &[u8]) -> Result<(), String> {
        write_generic(&self.service, &self.account, blob)
    }

    pub fn read_active(&self) -> Result<Option<Vec<u8>>, String> {
        read_generic(&self.service, &self.account)
    }
}

impl Drop for CredentialSwapGuard {
    fn drop(&mut self) {
        let restored = match &self.original {
            Some(blob) => write_generic(&self.service, &self.account, blob).is_ok(),
            None => delete_generic(&self.service, &self.account).is_ok(),
        };
        if restored && let Some(backup) = &self.backup_path {
            let _ = std::fs::remove_file(backup);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_plain_base64_and_hex_security_outputs() {
        let go_keyring = "go-keyring-base64:eyJhY2Nlc3NfdG9rZW4iOiJ4In0=\n";
        assert_eq!(
            decode_security_output(go_keyring),
            b"go-keyring-base64:eyJhY2Nlc3NfdG9rZW4iOiJ4In0="
        );

        let plain_json = "{\"email\":\"a@b.com\"}\n";
        assert_eq!(
            decode_security_output(plain_json),
            b"{\"email\":\"a@b.com\"}"
        );

        let hex_json = format!("{}\n", encode_hex(b"{\"email\":\"a@b.com\"}\n"));
        assert_eq!(
            decode_security_output(&hex_json),
            b"{\"email\":\"a@b.com\"}\n"
        );
    }

    #[test]
    fn credential_file_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("remaining-mackeychain-test-{}", std::process::id()));
        let path = dir.join("token");
        let payload = b"go-keyring-base64:eyJlbWFpbCI6InRlc3RAZXhhbXBsZS5jb20ifQ==";
        save_credential_file(&path, payload).unwrap();
        assert_eq!(load_credential_file(&path).unwrap(), payload);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
