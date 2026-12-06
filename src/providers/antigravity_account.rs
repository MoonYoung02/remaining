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

use std::os::unix::fs::PermissionsExt;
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

fn real_home() -> Option<PathBuf> {
    std::env::var_os(REAL_HOME_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(crate::utils::home_dir)
}

fn link_if_missing(target: &Path, link: &Path) {
    if std::fs::symlink_metadata(link).is_err() {
        let _ = std::os::unix::fs::symlink(target, link);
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
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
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
    let _ = std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700));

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
        .env(ACCOUNT_ENV, name);
}

pub fn agy_program() -> PathBuf {
    let home = real_home();
    for candidate in [".local/bin/agy", ".gemini/antigravity-cli/bin/agy"] {
        if let Some(path) = home.as_ref().map(|home| home.join(candidate)) {
            if path.is_file() {
                return path;
            }
        }
    }
    PathBuf::from("agy")
}

pub fn has_token(home: &Path) -> bool {
    std::fs::metadata(home.join(TOKEN_FILE)).is_ok_and(|meta| meta.len() > 0)
}

/// Email of the signed-in account: the token's id_token claims, else the
/// newest agy log that names it.
pub fn signed_in_email(home: &Path) -> Option<String> {
    email_from_token(&home.join(TOKEN_FILE)).or_else(|| email_from_logs(home))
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

/// Signs the account in: agy's print mode starts its OAuth flow in the
/// browser when it has no token, then runs /usage.
pub fn login(name: &str, home: &Path) -> Result<(), String> {
    prepare_home(home)?;
    let mut command = Command::new(agy_program());
    command
        .args(["--output-format", "json", "--print", "/usage"])
        .current_dir(home)
        // agy waits for the authorization code on stdin when the browser
        // redirect does not reach it; output() would give it /dev/null.
        .stdin(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    apply_env(&mut command, name, home);
    let output = command.output().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "Antigravity CLI (agy) is not installed or not on PATH".to_string()
        } else {
            format!("could not run agy: {}", error)
        }
    })?;
    if !has_token(home) {
        return Err(if output.status.success() {
            "agy finished but saved no login in the account's home".to_string()
        } else {
            "the agy login did not complete".to_string()
        });
    }
    Ok(())
}

/// Moves an earlier token aside so that the next agy run signs in again.
pub fn forget_token(home: &Path) -> Result<(), String> {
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
    real_home().map(|home| home.join(".local/bin").join(format!("agy-{}", name)))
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
    let script = format!(
        "#!/bin/sh\n{MARKER} (antigravity account '{name}')\nexec '{}' account run antigravity '{name}' -- \"$@\"\n",
        remaining.display()
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&path, script).map_err(|error| error.to_string())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .map_err(|error| error.to_string())?;
    Ok(path)
}

/// Replaces this process with agy running as the account.
pub fn exec(name: &str, home: &Path, args: &[String]) -> String {
    use std::os::unix::process::CommandExt;
    if let Err(error) = prepare_home(home) {
        return error;
    }
    let mut command = Command::new(agy_program());
    command.args(args);
    apply_env(&mut command, name, home);
    format!("could not start agy: {}", command.exec())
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
    }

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
