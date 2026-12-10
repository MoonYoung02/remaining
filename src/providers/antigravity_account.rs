//! Antigravity (agy) accounts besides the one signed in at ~/.gemini.
//!
//! agy has no notion of several logins: it keeps one token in the OS keyring
//! (service "gemini", user "antigravity") and everything else under
//! ~/.gemini. Two things give an account its own login:
//!
//! - a HOME of its own (~/.local/share/remaining/accounts/antigravity/<name>),
//!   so the token file ends up in <home>/.gemini/antigravity-cli/;
//! - a D-Bus address that does not connect, so agy cannot reach the keyring
//!   and falls back to that file instead of reading or overwriting the
//!   default account's token.
//!
//! Everything else in that home links back to the real one: the top-level
//! entries of ~ (so ~/.ssh, ~/Desktop, ~/.gitconfig resolve as usual), the
//! entries of ~/.config except agy's own secrets, and in ~/.gemini the shared
//! memory and setup (knowledge, brain, conversations, history, settings,
//! config with skills/workflows/hooks, GEMINI.md). Commands agy runs through
//! bash get the real HOME and D-Bus back from a BASH_ENV file, and links agy
//! opens go through an xdg-open that does the same.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const ACCOUNT_ENV: &str = "REMAINING_AGY_ACCOUNT";
pub const REAL_HOME_ENV: &str = "REMAINING_REAL_HOME";
pub const REAL_DBUS_ENV: &str = "REMAINING_REAL_DBUS";
const PREV_BASH_ENV: &str = "REMAINING_PREV_BASH_ENV";
/// An address that never connects: agy then uses its file token store.
const NO_BUS: &str = "unix:path=/nonexistent/remaining-agy-no-keyring";
const MARKER: &str = "# managed by remaining";

/// Entries of ~ that the account keeps for itself.
const OWN_TOP: &[&str] = &[".gemini", ".config", ".remaining"];
/// Entries of ~/.config the account keeps for itself (plugin secrets,
/// credential scope).
const OWN_CONFIG: &[&str] = &["antigravity"];
/// Shared from ~/.gemini.
const SHARED_GEMINI: &[&str] = &["config", "GEMINI.md", "antigravity"];
/// Shared from ~/.gemini/antigravity-cli: memory, sessions and setup. Not
/// shared: the token file, cache/ (onboarding, project, keyring marker), logs,
/// crashes, updater, installation_id and the conversation summary indexes,
/// which agy reconciles with the signed-in account's cloud copy.
const SHARED_CLI: &[&str] = &[
    "knowledge",
    "brain",
    "conversations",
    "history.jsonl",
    "implicit",
    "annotations",
    "scratch",
    "settings.json",
    "statusline-command.sh",
    "keybindings.json",
    "hooks.json",
    "mcp_config.json",
    "skills",
    "skills.json",
    "workflows",
    "rules",
    "rules.json",
    "agents",
    "plugins",
    "plugins.json",
    "plugin_data",
];

pub const TOKEN_FILE: &str = ".gemini/antigravity-cli/antigravity-oauth-token";
#[cfg(windows)]
pub const WINCRED_FILE: &str = ".gemini/antigravity-cli/antigravity-wincred.dpapi";
#[cfg(target_os = "macos")]
pub const MACKEYCHAIN_FILE: &str = ".gemini/antigravity-cli/antigravity-keychain-token";
#[cfg(any(windows, target_os = "macos"))]
const EMAIL_FILE: &str = ".gemini/antigravity-cli/account-email.txt";

fn real_home() -> Option<PathBuf> {
    std::env::var_os(REAL_HOME_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(crate::utils::home_dir)
}

fn link_if_missing(target: &Path, link: &Path) {
    if std::fs::symlink_metadata(link).is_err() {
        let _ = crate::platform::fs::symlink_any(target, link);
    }
}

/// Mirrors every entry of real_dir into dir as a symlink, except own ones,
/// and drops mirror links whose target is gone.
fn mirror_dir(real_dir: &Path, dir: &Path, own: &[&str]) {
    if let Ok(entries) = std::fs::read_dir(real_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if own.iter().any(|own| name == *own) {
                continue;
            }
            link_if_missing(&entry.path(), &dir.join(&name));
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(target) = std::fs::read_link(&path) else {
                continue;
            };
            if target.starts_with(real_dir) && !target.exists() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn write_if_changed(path: &Path, content: &str, mode: u32) -> std::io::Result<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content)?;
    }
    crate::platform::fs::set_file_mode(path, mode)
}

fn shim_dir(home: &Path) -> PathBuf {
    home.join(".remaining/bin")
}

fn bash_env_file(home: &Path) -> PathBuf {
    home.join(".remaining/bash-env.sh")
}

/// Shell lines that give a process the real HOME and D-Bus back.
const RESTORE_ENV: &str = r#"if [ -n "${REMAINING_REAL_HOME:-}" ]; then HOME=$REMAINING_REAL_HOME; export HOME; fi
if [ -n "${REMAINING_REAL_DBUS:-}" ]; then DBUS_SESSION_BUS_ADDRESS=$REMAINING_REAL_DBUS; export DBUS_SESSION_BUS_ADDRESS
elif [ -n "${REMAINING_REAL_HOME:-}" ]; then unset DBUS_SESSION_BUS_ADDRESS; fi
"#;

/// Creates or refreshes an account home: own dirs, links to the real home
/// and to the shared agy data, the BASH_ENV file and the xdg-open shim.
pub fn prepare_home(home: &Path) -> Result<(), String> {
    let real = real_home().ok_or("no home directory")?;
    let fail = |path: &Path, error: std::io::Error| format!("{}: {}", path.display(), error);
    for dir in [
        home.to_path_buf(),
        home.join(".config"),
        home.join(".gemini/antigravity-cli"),
        shim_dir(home),
    ] {
        std::fs::create_dir_all(&dir).map_err(|error| fail(&dir, error))?;
    }
    let _ = crate::platform::fs::set_file_mode(home, 0o700);

    mirror_dir(&real, home, OWN_TOP);
    mirror_dir(&real.join(".config"), &home.join(".config"), OWN_CONFIG);
    for item in SHARED_GEMINI {
        let target = real.join(".gemini").join(item);
        if target.exists() {
            link_if_missing(&target, &home.join(".gemini").join(item));
        }
    }
    for item in SHARED_CLI {
        let target = real.join(".gemini/antigravity-cli").join(item);
        if target.exists() {
            link_if_missing(&target, &home.join(".gemini/antigravity-cli").join(item));
        }
    }

    let bash_env = format!(
        "{MARKER}: agy runs with the account's own HOME; what it runs through bash gets the real one back.\n{RESTORE_ENV}if [ -n \"${{{PREV_BASH_ENV}:-}}\" ]; then . \"${PREV_BASH_ENV}\"; fi\n"
    );
    let path = bash_env_file(home);
    write_if_changed(&path, &bash_env, 0o644).map_err(|error| fail(&path, error))?;

    let xdg_open = format!(
        "#!/bin/sh\n{MARKER}: open links as the real user, not in the agy account home.\n{RESTORE_ENV}for dir in /usr/local/bin /usr/bin /bin; do\n  [ -x \"$dir/xdg-open\" ] && exec \"$dir/xdg-open\" \"$@\"\ndone\nexit 1\n"
    );
    let path = shim_dir(home).join("xdg-open");
    write_if_changed(&path, &xdg_open, 0o755).map_err(|error| fail(&path, error))?;

    #[cfg(target_os = "macos")]
    {
        let mac_open = format!(
            "#!/bin/sh\n{MARKER}: open links as the real user, not in the agy account home.\n{RESTORE_ENV}exec /usr/bin/open \"$@\"\n"
        );
        let path = shim_dir(home).join("open");
        write_if_changed(&path, &mac_open, 0o755).map_err(|error| fail(&path, error))?;
    }
    Ok(())
}

/// Environment that runs agy as the account living in home.
pub fn apply_env(command: &mut Command, name: &str, home: &Path) {
    if let Some(real) = real_home() {
        command.env(REAL_HOME_ENV, real);
    }
    // Keep the address from before any earlier account env.
    let dbus = std::env::var(REAL_DBUS_ENV)
        .ok()
        .or_else(|| std::env::var("DBUS_SESSION_BUS_ADDRESS").ok())
        .filter(|value| !value.is_empty() && value != NO_BUS);
    match dbus {
        Some(dbus) => command.env(REAL_DBUS_ENV, dbus),
        None => command.env_remove(REAL_DBUS_ENV),
    };
    match std::env::var("BASH_ENV")
        .ok()
        .filter(|value| !value.is_empty() && !value.ends_with("/.remaining/bash-env.sh"))
    {
        Some(previous) => command.env(PREV_BASH_ENV, previous),
        None => command.env_remove(PREV_BASH_ENV),
    };
    let path = std::env::var("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path)
        .filter(|dir| !dir.ends_with(".remaining/bin"))
        .collect::<Vec<_>>();
    let path =
        std::env::join_paths(std::iter::once(shim_dir(home)).chain(dirs)).unwrap_or_default();
    command
        .env("HOME", home)
        .env("DBUS_SESSION_BUS_ADDRESS", NO_BUS)
        .env("BASH_ENV", bash_env_file(home))
        .env("PATH", path)
        .env(ACCOUNT_ENV, name)
        .env_remove("ANTIGRAVITY_LS_ADDRESS")
        .env_remove("ANTIGRAVITY_CSRF_TOKEN");
    #[cfg(windows)]
    command.env("USERPROFILE", home);
}

pub fn agy_program() -> PathBuf {
    let home = real_home();
    let candidates: &[&str] = if cfg!(windows) {
        &[
            ".local/bin/agy.exe",
            ".local/bin/agy.cmd",
            ".gemini/antigravity-cli/bin/agy.exe",
            ".gemini/antigravity-cli/bin/agy.cmd",
        ]
    } else {
        &[".local/bin/agy", ".gemini/antigravity-cli/bin/agy"]
    };
    for candidate in candidates {
        if let Some(path) = home.as_ref().map(|home| home.join(candidate))
            && path.is_file()
        {
            return path;
        }
    }

    #[cfg(windows)]
    if let Some(local_app_data) = dirs::data_local_dir() {
        let link = local_app_data.join("Microsoft/WinGet/Links/agy.exe");
        if link.is_file() {
            return link;
        }
        let packages = local_app_data.join("Microsoft/WinGet/Packages");
        if let Ok(entries) = std::fs::read_dir(packages) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("Google.AntigravityCLI") {
                    let candidate = entry.path().join("agy.exe");
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    for dir in [
        "/opt/homebrew/bin/agy",
        "/usr/local/bin/agy",
        "/usr/bin/agy",
    ] {
        let p = PathBuf::from(dir);
        if p.is_file() {
            return p;
        }
    }

    PathBuf::from("agy")
}

pub fn has_token(home: &Path) -> bool {
    #[cfg(windows)]
    if std::fs::metadata(home.join(WINCRED_FILE)).is_ok_and(|meta| meta.len() > 0) {
        return true;
    }
    #[cfg(target_os = "macos")]
    if std::fs::metadata(home.join(MACKEYCHAIN_FILE)).is_ok_and(|meta| meta.len() > 0) {
        return true;
    }
    std::fs::metadata(home.join(TOKEN_FILE)).is_ok_and(|meta| meta.len() > 0)
}

/// Email of the signed-in account: cached email file (Windows/macOS), the
/// saved credential or token's id_token claims, else the newest agy log.
pub fn signed_in_email(home: &Path) -> Option<String> {
    #[cfg(any(windows, target_os = "macos"))]
    if let Ok(text) = std::fs::read_to_string(home.join(EMAIL_FILE)) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(blob) = std::fs::read(home.join(MACKEYCHAIN_FILE))
        && let Some(email) = extract_email_from_blob(&blob)
    {
        return Some(email);
    }
    #[cfg(target_os = "macos")]
    if real_home().as_deref() == Some(home)
        && let Ok(Some(blob)) = crate::platform::mackeychain::read_generic(
            crate::platform::mackeychain::AGY_KEYCHAIN_SERVICE,
            crate::platform::mackeychain::AGY_KEYCHAIN_ACCOUNT,
        )
        && let Some(email) = extract_email_from_blob(&blob)
    {
        return Some(email);
    }
    email_from_token(&home.join(TOKEN_FILE)).or_else(|| email_from_logs(home))
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
fn extract_email_from_blob(blob: &[u8]) -> Option<String> {
    use base64::Engine;
    let text = std::str::from_utf8(blob).ok()?.trim();
    if let Some(encoded) = text.strip_prefix("go-keyring-base64:") {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
            .ok()?;
        let decoded_str = std::str::from_utf8(&decoded).ok()?.trim();
        let value: serde_json::Value = serde_json::from_str(decoded_str).ok()?;
        return find_email(&value);
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    find_email(&value)
}

#[cfg(any(windows, target_os = "macos"))]
fn save_cached_email(home: &Path, email: &str) {
    let trimmed = email.trim();
    if !trimmed.is_empty() {
        let _ = std::fs::write(home.join(EMAIL_FILE), trimmed);
    }
}

pub fn with_default_credential<T, F>(f: F) -> Result<T, String>
where
    F: FnOnce() -> T,
{
    #[cfg(windows)]
    {
        let _lock = crate::platform::wincred::AgyCredentialLock::acquire(
            std::time::Duration::from_secs(30),
        )?;
        Ok(f())
    }
    #[cfg(target_os = "macos")]
    {
        let _lock = crate::platform::mackeychain::AgyCredentialLock::acquire(
            std::time::Duration::from_secs(30),
        )?;
        Ok(f())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok(f())
    }
}

pub fn with_account_credential<T, F>(home: &Path, f: F) -> Result<T, String>
where
    F: FnOnce() -> T,
{
    #[cfg(windows)]
    {
        use crate::platform::wincred;
        let cred_path = home.join(WINCRED_FILE);
        let saved = wincred::load_dpapi_credential(&cred_path)?;
        let guard = wincred::CredentialSwapGuard::begin(std::time::Duration::from_secs(30))?;
        guard.activate(&saved)?;
        let out = f();
        if let Ok(Some(updated)) = guard.read_active() {
            if !updated.blob.is_empty() && updated.blob != saved.blob {
                let _ = wincred::save_dpapi_credential(&cred_path, &updated);
            }
            if let Some(email) = extract_email_from_blob(&updated.blob) {
                save_cached_email(home, &email);
            }
        }
        drop(guard);
        Ok(out)
    }
    #[cfg(target_os = "macos")]
    {
        use crate::platform::mackeychain;
        let cred_path = home.join(MACKEYCHAIN_FILE);
        let saved = mackeychain::load_credential_file(&cred_path)?;
        let guard = mackeychain::CredentialSwapGuard::begin(std::time::Duration::from_secs(30))?;
        guard.activate(&saved)?;
        let out = f();
        if let Ok(Some(updated)) = guard.read_active() {
            if !updated.is_empty() && updated != saved {
                let _ = mackeychain::save_credential_file(&cred_path, &updated);
            }
            if let Some(email) = extract_email_from_blob(&updated) {
                save_cached_email(home, &email);
            }
        }
        drop(guard);
        Ok(out)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = home;
        Ok(f())
    }
}

fn email_from_token(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    find_email(&value)
}

fn find_email(value: &serde_json::Value) -> Option<String> {
    use base64::Engine;
    match value {
        serde_json::Value::Object(map) => {
            if let Some(email) = map.get("email").and_then(|v| v.as_str()) {
                return Some(email.to_string());
            }
            if let Some(jwt) = map.get("id_token").and_then(|v| v.as_str()) {
                let claims = jwt.split('.').nth(1).and_then(|payload| {
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(payload.trim_end_matches('='))
                        .ok()
                });
                let email = claims
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|claims| {
                        claims
                            .get("email")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    });
                if email.is_some() {
                    return email;
                }
            }
            map.values().find_map(find_email)
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_email),
        _ => None,
    }
}

fn email_from_logs(home: &Path) -> Option<String> {
    let dir = home.join(".gemini/antigravity-cli/log");
    let mut logs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cli-") && name.ends_with(".log"))
        })
        .collect();
    logs.sort();
    const NEEDLE: &str = "authenticated successfully as ";
    logs.iter().rev().take(10).find_map(|log| {
        let text = std::fs::read_to_string(log).ok()?;
        let at = text.rfind(NEEDLE)? + NEEDLE.len();
        let email: String = text[at..]
            .chars()
            .take_while(|c| !c.is_whitespace())
            .collect();
        (!email.is_empty()).then_some(email)
    })
}

/// Signs the account in using terminal stdin (CLI mode).
pub fn login(name: &str, home: &Path) -> Result<(), String> {
    login_with_code_rx(name, home, None)
}

/// Signs the account in on Linux: agy's print mode starts its OAuth flow in
/// the browser when it has no token, then runs /usage.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn login_with_code_rx(
    name: &str,
    home: &Path,
    code_rx: Option<std::sync::mpsc::Receiver<String>>,
) -> Result<(), String> {
    use std::io::Write;

    prepare_home(home)?;
    let mut command = Command::new(agy_program());
    command
        .args(["--output-format", "json", "--print", "/usage"])
        .current_dir(home)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit());
    if code_rx.is_some() {
        command.stdin(std::process::Stdio::piped());
    } else {
        // agy waits for the authorization code on stdin when the browser
        // redirect does not reach it; output() would give it /dev/null.
        command.stdin(std::process::Stdio::inherit());
    }
    apply_env(&mut command, name, home);
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Antigravity CLI (agy) is not installed or not on PATH".to_string()
        } else {
            format!("could not run agy: {}", error)
        }
    })?;

    if let (Some(rx), Some(mut stdin)) = (code_rx, child.stdin.take()) {
        std::thread::spawn(move || {
            while let Ok(code) = rx.recv() {
                if writeln!(stdin, "{}", code.trim()).is_err() || stdin.flush().is_err() {
                    break;
                }
            }
        });
    }

    let status = child
        .wait()
        .map_err(|error| format!("could not wait for agy: {}", error))?;
    if !has_token(home) {
        return Err(if status.success() {
            "agy finished but saved no login in the account's home".to_string()
        } else {
            "the agy login did not complete".to_string()
        });
    }
    Ok(())
}

/// Signs the account in on macOS by temporarily backing up and clearing the
/// active `gemini/antigravity` Keychain item, running `agy` to perform the
/// Google OAuth sign-in, capturing the newly saved Keychain token into the
/// account's private home file, and immediately restoring the primary account.
#[cfg(target_os = "macos")]
pub fn login_with_code_rx(
    name: &str,
    home: &Path,
    code_rx: Option<std::sync::mpsc::Receiver<String>>,
) -> Result<(), String> {
    use crate::platform::mackeychain;
    use std::io::Write;
    use std::time::{Duration, Instant};

    prepare_home(home)?;
    let guard = mackeychain::CredentialSwapGuard::begin(Duration::from_secs(30))?;
    guard.clear_active()?;

    let mut command = Command::new(agy_program());
    command
        .args(["--output-format", "json", "--print", "/usage"])
        .current_dir(home)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit());
    if code_rx.is_some() {
        command.stdin(std::process::Stdio::piped());
    } else {
        command.stdin(std::process::Stdio::inherit());
    }
    apply_env(&mut command, name, home);

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Antigravity CLI (agy) is not installed or not on PATH".to_string()
        } else {
            format!("could not run agy: {}", error)
        }
    })?;

    if let (Some(rx), Some(mut stdin)) = (code_rx, child.stdin.take()) {
        std::thread::spawn(move || {
            while let Ok(code) = rx.recv() {
                if writeln!(stdin, "{}", code.trim()).is_err() || stdin.flush().is_err() {
                    break;
                }
            }
        });
    }

    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }

    if let Some(blob) = guard.read_active()?.filter(|b| !b.is_empty()) {
        mackeychain::save_credential_file(&home.join(MACKEYCHAIN_FILE), &blob)?;
        if let Some(email) = extract_email_from_blob(&blob).or_else(|| email_from_logs(home)) {
            save_cached_email(home, &email);
        }
        drop(guard);
        return Ok(());
    }

    drop(guard);
    if std::fs::metadata(home.join(TOKEN_FILE)).is_ok_and(|meta| meta.len() > 0) {
        return Ok(());
    }

    Err("the agy login did not complete".to_string())
}

/// Signs the account in on Windows by temporarily backing up and clearing the
/// active Windows Credential Manager entry, launching `agy.exe` without
/// arguments (the official interactive sign-in flow), watching for the new
/// credential to appear in Credential Manager, saving it into DPAPI storage,
/// and immediately restoring the primary account.
#[cfg(windows)]
pub fn login_with_code_rx(
    name: &str,
    home: &Path,
    _code_rx: Option<std::sync::mpsc::Receiver<String>>,
) -> Result<(), String> {
    use crate::platform::wincred;
    use std::os::windows::process::CommandExt;
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    prepare_home(home)?;
    let guard = wincred::CredentialSwapGuard::begin(Duration::from_secs(30))?;
    guard.clear_active()?;

    let mut command = Command::new(agy_program());
    command
        .current_dir(home)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    apply_env(&mut command, name, home);

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Antigravity CLI (agy) is not installed or not on PATH".to_string()
        } else {
            format!("could not run agy: {}", error)
        }
    })?;

    let deadline = Instant::now() + Duration::from_secs(300);
    let mut captured: Option<wincred::GenericCredential> = None;

    loop {
        if let Ok(Some(cred)) = guard.read_active()
            && !cred.blob.is_empty()
        {
            std::thread::sleep(Duration::from_millis(1500));
            captured = guard.read_active().ok().flatten().or(Some(cred));
            break;
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                captured = guard
                    .read_active()
                    .ok()
                    .flatten()
                    .filter(|c| !c.blob.is_empty());
                break;
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(500));
            }
            _ => break,
        }
    }

    let pid = child.id();
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let _ = child.wait();

    let Some(new_cred) = captured.filter(|c| !c.blob.is_empty()) else {
        return Err("the agy login did not complete".to_string());
    };

    wincred::save_dpapi_credential(&home.join(WINCRED_FILE), &new_cred)?;
    if let Some(email) = extract_email_from_blob(&new_cred.blob).or_else(|| email_from_logs(home)) {
        save_cached_email(home, &email);
    }
    drop(guard);
    Ok(())
}

pub fn move_token(from_home: &Path, to_home: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let src = from_home.join(WINCRED_FILE);
        let dst = to_home.join(WINCRED_FILE);
        std::fs::rename(&src, &dst)
            .map_err(|error| format!("could not update {}: {}", dst.display(), error))?;
        let src_email = from_home.join(EMAIL_FILE);
        if src_email.exists() {
            let _ = std::fs::rename(&src_email, to_home.join(EMAIL_FILE));
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let src = from_home.join(MACKEYCHAIN_FILE);
        let dst = to_home.join(MACKEYCHAIN_FILE);
        if src.exists() {
            std::fs::rename(&src, &dst)
                .map_err(|error| format!("could not update {}: {}", dst.display(), error))?;
        } else {
            let dst_token = to_home.join(TOKEN_FILE);
            std::fs::rename(from_home.join(TOKEN_FILE), &dst_token)
                .map_err(|error| format!("could not update {}: {}", dst_token.display(), error))?;
        }
        let src_email = from_home.join(EMAIL_FILE);
        if src_email.exists() {
            let _ = std::fs::rename(&src_email, to_home.join(EMAIL_FILE));
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let dst = to_home.join(TOKEN_FILE);
        std::fs::rename(from_home.join(TOKEN_FILE), &dst)
            .map_err(|error| format!("could not update {}: {}", dst.display(), error))
    }
}

/// Moves an earlier token aside so that the next agy run signs in again.
pub fn forget_token(home: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let wincred_file = home.join(WINCRED_FILE);
        if wincred_file.exists() {
            std::fs::rename(&wincred_file, wincred_file.with_extension("old")).map_err(
                |error| format!("could not move {} aside: {}", wincred_file.display(), error),
            )?;
        }
        let _ = std::fs::remove_file(home.join(EMAIL_FILE));
    }
    #[cfg(target_os = "macos")]
    {
        let mac_file = home.join(MACKEYCHAIN_FILE);
        if mac_file.exists() {
            std::fs::rename(&mac_file, mac_file.with_extension("old")).map_err(|error| {
                format!("could not move {} aside: {}", mac_file.display(), error)
            })?;
        }
        let _ = std::fs::remove_file(home.join(EMAIL_FILE));
    }
    let token = home.join(TOKEN_FILE);
    if token.exists() {
        std::fs::rename(&token, token.with_extension("old"))
            .map_err(|error| format!("could not move {} aside: {}", token.display(), error))?;
    }
    Ok(())
}

/// Removes an account home without following its links into the real home.
pub fn remove_home(home: &Path) -> std::io::Result<()> {
    // remove_dir_all unlinks symlinks rather than descending into them; the
    // explicit pass keeps that true for the mirrored levels regardless.
    for dir in [
        home.to_path_buf(),
        home.join(".config"),
        home.join(".gemini"),
        home.join(".gemini/antigravity-cli"),
    ] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
    }
    std::fs::remove_dir_all(home)
}

pub fn launcher_path(name: &str) -> Option<PathBuf> {
    let filename = if cfg!(windows) {
        format!("agy-{}.cmd", name)
    } else {
        format!("agy-{}", name)
    };
    real_home().map(|home| home.join(".local/bin").join(filename))
}

pub fn launcher_is_ours(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.contains(MARKER))
}

/// ~/.local/bin/agy-<name>: agy signed in as this account.
pub fn install_launcher(name: &str) -> Result<PathBuf, String> {
    let path = launcher_path(name).ok_or("no home directory")?;
    if path.exists() && !launcher_is_ours(&path) {
        return Err(format!("{} already exists", path.display()));
    }
    let remaining = std::env::current_exe().map_err(|error| error.to_string())?;
    let script = if cfg!(windows) {
        format!(
            "@echo off\r\nrem {MARKER} (antigravity account '{name}')\r\n\"{}\" account run antigravity \"{name}\" -- %*\r\n",
            remaining.display()
        )
    } else {
        format!(
            "#!/bin/sh\n{MARKER} (antigravity account '{name}')\nexec '{}' account run antigravity '{name}' -- \"$@\"\n",
            remaining.display()
        )
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&path, script).map_err(|error| error.to_string())?;
    crate::platform::fs::set_file_mode(&path, 0o755).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Replaces this process (Unix) or runs and exits with status (Windows) as the account.
pub fn exec(name: &str, home: &Path, args: &[String]) -> String {
    if let Err(error) = prepare_home(home) {
        return error;
    }
    let mut command = Command::new(agy_program());
    command.args(args);
    apply_env(&mut command, name, home);
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::process::CommandExt;
        format!("could not start agy: {}", command.exec())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        match with_account_credential(home, || command.status()) {
            Ok(Ok(status)) => std::process::exit(status.code().unwrap_or(1)),
            Ok(Err(error)) => format!("could not start agy: {}", error),
            Err(error) => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_comes_from_id_token_claims() {
        use base64::Engine;
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"email":"me@example.com","sub":"1"}"#);
        let token = serde_json::json!({"token": {"access_token": "x", "id_token": format!("h.{}.s", claims)}});
        assert_eq!(find_email(&token).as_deref(), Some("me@example.com"));
        assert_eq!(find_email(&serde_json::json!({"a": 1})), None);

        let wrapped = format!(
            "go-keyring-base64:{}",
            base64::engine::general_purpose::STANDARD.encode(token.to_string())
        );
        assert_eq!(
            extract_email_from_blob(wrapped.as_bytes()).as_deref(),
            Some("me@example.com")
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepared_home_links_shared_items_and_keeps_secrets_own() {
        let base = std::env::temp_dir().join(format!("remaining-agy-test-{}", std::process::id()));
        let real = base.join("real");
        let home = base.join("acct");
        std::fs::create_dir_all(real.join(".gemini/antigravity-cli/knowledge")).unwrap();
        std::fs::create_dir_all(real.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(real.join(".config/antigravity")).unwrap();
        std::fs::create_dir_all(real.join(".config/git")).unwrap();
        std::fs::create_dir_all(real.join(".ssh")).unwrap();
        std::fs::write(
            real.join(".gemini/antigravity-cli/antigravity-oauth-token"),
            "x",
        )
        .unwrap();
        // SAFETY: no other test reads REMAINING_REAL_HOME.
        unsafe { std::env::set_var(REAL_HOME_ENV, &real) };
        prepare_home(&home).unwrap();
        unsafe { std::env::remove_var(REAL_HOME_ENV) };

        let is_link = |p: &str| {
            std::fs::symlink_metadata(home.join(p))
                .unwrap()
                .file_type()
                .is_symlink()
        };
        assert!(is_link(".ssh"));
        assert!(is_link(".config/git"));
        assert!(is_link(".gemini/config"));
        assert!(is_link(".gemini/antigravity-cli/knowledge"));
        assert!(!is_link(".config"));
        assert!(!is_link(".gemini"));
        assert!(!home.join(".config/antigravity").exists());
        assert!(!has_token(&home));

        remove_home(&home).unwrap();
        assert!(real.join(".ssh").exists());
        assert!(real.join(".gemini/antigravity-cli/knowledge").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
