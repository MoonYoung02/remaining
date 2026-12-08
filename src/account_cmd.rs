//! `remaining account …`: add, list, re-login and remove provider accounts.
//!
//! Each added account gets its own home under `managed_root` (for Claude a
//! `CLAUDE_CONFIG_DIR`), signed in once through the provider's own CLI. After
//! that `remaining` keeps the token fresh itself, so no account ever needs the
//! user to switch logins back and forth.

use crate::engine::accounts::{self, AccountContext};
use crate::engine::registry;
use crate::engine::snapshot::ProviderId;
use crate::providers::antigravity_account as agy;
use crate::providers::claude::{self, CredentialSource};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Items shared from Claude Code's main config dir into each account's dir,
/// so every account keeps the same settings, skills, agents and plugins.
const CLAUDE_SHARED_ITEMS: &[&str] = &[
    "settings.json",
    "CLAUDE.md",
    "keybindings.json",
    "skills",
    "agents",
    "commands",
    "plugins",
    "output-styles",
];
const LAUNCHER_MARKER: &str = "# managed by remaining";

#[derive(Subcommand)]
pub enum AccountAction {
    /// Sign in to another account (opens the provider's login in a browser)
    Add {
        /// Provider kind, e.g. claude
        provider: String,
        /// Short name for the account (default: derived from the login)
        #[arg(long)]
        name: Option<String>,
        /// Extra arguments for the provider's login command, e.g. -- --sso
        #[arg(last = true)]
        login_args: Vec<String>,
    },
    /// List configured accounts and their login state
    List {
        /// Only this provider kind
        provider: Option<String>,
    },
    /// Sign an existing account in again
    Login {
        provider: String,
        name: String,
        #[arg(last = true)]
        login_args: Vec<String>,
    },
    /// Run the provider's CLI as an added account (what agy-<name> runs)
    Run {
        provider: String,
        name: String,
        /// Arguments for the provider's CLI
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Remove an account (and the login files `remaining` created for it)
    Remove {
        provider: String,
        name: String,
        /// Keep the account's login directory on disk
        #[arg(long)]
        keep_files: bool,
    },
}

pub fn run(action: AccountAction) -> i32 {
    match run_result(action) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("remaining: {}", message);
            1
        }
    }
}

pub fn run_result(action: AccountAction) -> Result<(), String> {
    run_result_with_auth_code(action, None)
}

pub fn run_result_with_auth_code(
    action: AccountAction,
    auth_code_rx: Option<std::sync::mpsc::Receiver<String>>,
) -> Result<(), String> {
    match action {
        AccountAction::Add {
            provider,
            name,
            login_args,
        } => supported_provider(&provider).and_then(|id| match id {
            ProviderId::Antigravity => add_agy(name, auth_code_rx),
            _ => add(id, name, &login_args),
        }),
        AccountAction::List { provider } => match provider {
            Some(provider) => supported_provider(&provider).and_then(|id| list(&[id])),
            None => {
                let configured = accounts::configured_provider_ids();
                let mut ids = vec![ProviderId::Claude];
                if configured.contains(&ProviderId::Antigravity) {
                    ids.push(ProviderId::Antigravity);
                }
                list(&ids)
            }
        },
        AccountAction::Login {
            provider,
            name,
            login_args,
        } => supported_provider(&provider).and_then(|id| match id {
            ProviderId::Antigravity => relogin_agy(&name),
            _ => relogin(id, &name, &login_args),
        }),
        AccountAction::Run {
            provider,
            name,
            args,
        } => supported_provider(&provider).and_then(|id| run_as(id, &name, &args)),
        AccountAction::Remove {
            provider,
            name,
            keep_files,
        } => supported_provider(&provider).and_then(|id| remove(id, &name, keep_files)),
    }
}

fn supported_provider(spec: &str) -> Result<ProviderId, String> {
    let descriptor = registry::find_by_alias(spec).ok_or_else(|| {
        format!(
            "unknown provider '{}'. Known providers: {}",
            spec,
            registry::provider_list_help()
        )
    })?;
    match descriptor.id {
        ProviderId::Claude => Ok(ProviderId::Claude),
        ProviderId::Antigravity => Ok(ProviderId::Antigravity),
        other => Err(format!(
            "adding accounts is supported for claude and antigravity (gemini, agy) only so far; configure {} accounts in {}",
            other.as_str(),
            config_path_text()
        )),
    }
}

fn config_path_text() -> String {
    accounts::config_path()
        .map(|path| accounts::collapse_home(&path))
        .unwrap_or_else(|| "~/.config/remaining/config.json".to_string())
}

fn add(id: ProviderId, name: Option<String>, login_args: &[String]) -> Result<(), String> {
    let (config_path, mut config) = accounts::read_config_for_edit()?;
    let existing = accounts::configured_accounts(&config, id);
    if let Some(name) = &name {
        validate_name(name)?;
        if existing
            .iter()
            .any(|account| account.name.as_deref() == Some(name))
        {
            return Err(format!(
                "an account named '{}' already exists. Use `remaining account login {} {}` to sign it in again.",
                name,
                id.as_str(),
                name
            ));
        }
    }

    let root = accounts::managed_root(id).ok_or("could not determine the data directory")?;
    create_private_dir(&root)?;
    let pending = root.join(format!(".pending-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&pending);
    create_private_dir(&pending)?;

    println!("Opening the Claude login. Sign in with the account you want to add.");
    if let Err(error) = run_claude_login(&pending, login_args) {
        let _ = std::fs::remove_dir_all(&pending);
        return Err(error);
    }

    let metadata = pending.join(".claude.json");
    let Some(identity) = claude::read_identity(&metadata) else {
        let _ = std::fs::remove_dir_all(&pending);
        return Err("the login finished but no signed-in account was found".to_string());
    };

    // Signing in to an account that is already configured refreshes it.
    for account in &existing {
        let source = CredentialSource::resolve(account);
        let same = source
            .metadata
            .as_deref()
            .and_then(claude::read_identity)
            .is_some_and(|other| other.id == identity.id);
        if same && source.owned {
            let account_name = account.name.clone().unwrap_or_default();
            replace_login(&pending, &source.credentials)?;
            let _ = std::fs::remove_dir_all(&pending);
            println!(
                "{} is already configured as '{}'; its login was renewed.",
                describe(&identity),
                account_name
            );
            return Ok(());
        } else if same {
            let _ = std::fs::remove_dir_all(&pending);
            return Err(format!(
                "{} is already configured as '{}'",
                describe(&identity),
                account.name.clone().unwrap_or_default()
            ));
        }
    }

    let taken: Vec<String> = existing
        .iter()
        .filter_map(|account| account.name.clone())
        .collect();
    let name = match name {
        Some(name) => name,
        None => unique_name(&suggest_name(&metadata, &identity), &taken),
    };
    let home = root.join(&name);
    if home.exists() {
        let _ = std::fs::remove_dir_all(&pending);
        return Err(format!(
            "{} already exists; remove it or pick another --name",
            home.display()
        ));
    }
    std::fs::rename(&pending, &home)
        .map_err(|error| format!("could not create {}: {}", home.display(), error))?;
    share_claude_config(&home);

    accounts::add_account_entry(
        &mut config,
        id,
        json!({ "name": name, "config_dir": accounts::collapse_home(&home) }),
    )?;
    accounts::write_config(&config_path, &config)?;
    let launcher = install_launcher(&name, &home);

    println!();
    println!("Added {} as '{}'.", describe(&identity), name);
    println!("  login     {}", accounts::collapse_home(&home));
    println!("  config    {}", accounts::collapse_home(&config_path));
    match launcher {
        Ok(Some(path)) => println!(
            "  launcher  {}  (runs Claude Code as this account)",
            accounts::collapse_home(&path)
        ),
        Ok(None) => {}
        Err(error) => println!("  launcher  not created: {}", error),
    }
    println!(
        "`remaining` now keeps this login fresh; the GNOME panel picks it up on its next refresh."
    );
    Ok(())
}

fn relogin(id: ProviderId, name: &str, login_args: &[String]) -> Result<(), String> {
    let (_, config) = accounts::read_config_for_edit()?;
    let account = find_account(&config, id, name)?;
    let source = CredentialSource::resolve(&account);
    let dir = source
        .credentials
        .parent()
        .ok_or("account has no login directory")?
        .to_path_buf();
    let before = source.metadata.as_deref().and_then(claude::read_identity);
    run_claude_login(&dir, login_args)?;
    let after = source.metadata.as_deref().and_then(claude::read_identity);
    match (before, after) {
        (Some(before), Some(after)) if before.id != after.id => println!(
            "Warning: '{}' was {} and is now {}.",
            name,
            describe(&before),
            describe(&after)
        ),
        (_, Some(after)) => println!("'{}' is signed in as {}.", name, describe(&after)),
        _ => println!("'{}' has no signed-in account.", name),
    }
    Ok(())
}

fn remove(id: ProviderId, name: &str, keep_files: bool) -> Result<(), String> {
    let (config_path, mut config) = accounts::read_config_for_edit()?;
    let account = find_account(&config, id, name)?;
    if id == ProviderId::Antigravity {
        return remove_agy(&config_path, config, &account, name, keep_files);
    }
    let source = CredentialSource::resolve(&account);
    accounts::remove_account_entry(&mut config, id, name)
        .ok_or_else(|| format!("no {} account named '{}'", id.as_str(), name))?;
    accounts::write_config(&config_path, &config)?;
    println!(
        "Removed '{}' from {}.",
        name,
        accounts::collapse_home(&config_path)
    );

    if let Some(dir) = source.credentials.parent() {
        if keep_files || !accounts::is_managed_path(id, dir) {
            println!("Kept its login files in {}.", accounts::collapse_home(dir));
        } else {
            std::fs::remove_dir_all(dir)
                .map_err(|error| format!("could not delete {}: {}", dir.display(), error))?;
            println!("Deleted {}.", accounts::collapse_home(dir));
        }
    }
    if let Some(launcher) = launcher_path(name) {
        let ours =
            std::fs::read_to_string(&launcher).is_ok_and(|text| text.contains(LAUNCHER_MARKER));
        if ours && std::fs::remove_file(&launcher).is_ok() {
            println!("Deleted {}.", accounts::collapse_home(&launcher));
        }
    }
    Ok(())
}

fn list(ids: &[ProviderId]) -> Result<(), String> {
    let (config_path, _) = accounts::read_config_for_edit()?;
    let now = chrono::Utc::now().timestamp();
    for &id in ids {
        println!("{}", id.display_name());
        if id == ProviderId::Antigravity {
            list_agy();
            continue;
        }
        let rows: Vec<_> = accounts::for_provider(id)
            .into_iter()
            .map(|account| {
                let source = CredentialSource::resolve(&account);
                let status = claude::login_status(&source);
                (account.name, source, status)
            })
            .collect();
        for (name, source, status) in &rows {
            let label = name.clone().unwrap_or_else(|| "(default)".to_string());
            let twin = name.is_none().then(|| {
                rows.iter().find_map(|(other, _, other_status)| {
                    let same = other.is_some()
                        && status.identity.is_some()
                        && other_status.identity.as_ref().map(|i| &i.id)
                            == status.identity.as_ref().map(|i| &i.id);
                    same.then(|| other.clone().unwrap_or_default())
                })
            });
            if let Some(Some(twin)) = twin {
                println!("  {:<14} Claude Code's current login is '{}'", label, twin);
                continue;
            }
            let has_named = rows.iter().any(|(other, _, _)| other.is_some());
            if name.is_none() && has_named && status.identity.is_none() && status.error.is_some() {
                continue;
            }
            let who = status
                .identity
                .as_ref()
                .map(describe)
                .unwrap_or_else(|| "unknown account".to_string());
            let state = match (&status.error, status.refresh_expires_at) {
                (Some(error), _) => error.clone(),
                (None, _)
                    if !source.owned
                        && status
                            .access_expires_at
                            .is_some_and(|expires| expires <= now) =>
                {
                    "token expired; run `claude` to refresh".to_string()
                }
                (None, Some(expires)) if source.owned => {
                    format!(
                        "signed in; refresh token valid {}",
                        relative_days(expires - now)
                    )
                }
                (None, _) => "signed in".to_string(),
            };
            let plan = status
                .plan
                .as_ref()
                .map(|plan| format!(" · {}", plan))
                .unwrap_or_default();
            println!("  {:<14} {}{}", label, who, plan);
            println!("  {:<14} {} ({})", "", state, source.label);
        }
    }
    println!();
    println!("Config: {}", accounts::collapse_home(&config_path));
    println!("Add another: remaining account add claude|antigravity [--name NAME]");
    Ok(())
}

fn agy_home(account: &AccountContext) -> Result<PathBuf, String> {
    account.setting_path(&["home"]).ok_or_else(|| {
        format!(
            "'{}' has no \"home\" in {}; only accounts added with `remaining account add antigravity` have one",
            account.name.clone().unwrap_or_default(),
            config_path_text()
        )
    })
}

/// The account agy itself is signed in to (keyring, ~/.gemini), as far as
/// its logs tell.
fn default_agy_email() -> Option<String> {
    crate::utils::home_dir().and_then(|home| agy::signed_in_email(&home))
}

fn add_agy(
    name: Option<String>,
    auth_code_rx: Option<std::sync::mpsc::Receiver<String>>,
) -> Result<(), String> {
    let id = ProviderId::Antigravity;
    let (config_path, mut config) = accounts::read_config_for_edit()?;
    let existing = accounts::configured_accounts(&config, id);
    if let Some(name) = &name {
        validate_name(name)?;
        if existing
            .iter()
            .any(|account| account.name.as_deref() == Some(name))
        {
            return Err(format!(
                "an account named '{}' already exists. Use `remaining account login antigravity {}` to sign it in again.",
                name, name
            ));
        }
    }

    let root = accounts::managed_root(id).ok_or("could not determine the data directory")?;
    create_private_dir(&root)?;
    let pending = root.join(format!(".pending-{}", std::process::id()));
    if pending.exists() {
        let _ = agy::remove_home(&pending);
    }
    let discard = |error: String| {
        let _ = agy::remove_home(&pending);
        error
    };

    println!(
        "Opening the Google sign-in for Antigravity. Sign in with the account you want to add."
    );
    agy::login_with_code_rx("pending", &pending, auth_code_rx).map_err(discard)?;
    let email = agy::signed_in_email(&pending);

    if let Some(email) = &email {
        if default_agy_email().as_deref() == Some(email.as_str()) {
            return Err(discard(format!(
                "{} is the account plain `agy` is already signed in to; sign in with another one",
                email
            )));
        }
        for account in &existing {
            let Ok(home) = agy_home(account) else {
                continue;
            };
            if agy::signed_in_email(&home).as_deref() == Some(email.as_str()) {
                agy::move_token(&pending, &home).map_err(discard)?;
                let _ = agy::remove_home(&pending);
                println!(
                    "{} is already configured as '{}'; its login was renewed.",
                    email,
                    account.name.clone().unwrap_or_default()
                );
                return Ok(());
            }
        }
    }

    let taken: Vec<String> = existing
        .iter()
        .filter_map(|account| account.name.clone())
        .collect();
    let name = match name {
        Some(name) => name,
        None => {
            let base = email
                .as_deref()
                .and_then(|email| email.split('@').next())
                .map(slugify)
                .filter(|slug| !slug.is_empty())
                .unwrap_or_else(|| "account".to_string());
            unique_name(&base, &taken)
        }
    };
    let home = root.join(&name);
    if home.exists() {
        return Err(discard(format!(
            "{} already exists; remove it or pick another --name",
            home.display()
        )));
    }
    std::fs::rename(&pending, &home)
        .map_err(|error| discard(format!("could not create {}: {}", home.display(), error)))?;
    agy::prepare_home(&home)?;

    accounts::add_account_entry(
        &mut config,
        id,
        json!({ "name": name, "home": accounts::collapse_home(&home) }),
    )?;
    accounts::write_config(&config_path, &config)?;
    let launcher = agy::install_launcher(&name);

    println!();
    println!(
        "Added {} as '{}'.",
        email.as_deref().unwrap_or("the account"),
        name
    );
    println!("  home      {}", accounts::collapse_home(&home));
    println!("  config    {}", accounts::collapse_home(&config_path));
    match launcher {
        Ok(path) => println!(
            "  launcher  {}  (runs agy as this account)",
            accounts::collapse_home(&path)
        ),
        Err(error) => println!("  launcher  not created: {}", error),
    }
    println!(
        "Knowledge, conversations, history, settings and ~/.gemini/config are shared with plain agy."
    );
    Ok(())
}

fn relogin_agy(name: &str) -> Result<(), String> {
    let (_, config) = accounts::read_config_for_edit()?;
    let account = find_account(&config, ProviderId::Antigravity, name)?;
    let home = agy_home(&account)?;
    let before = agy::signed_in_email(&home);
    agy::forget_token(&home)?;
    agy::login(name, &home)?;
    let after = agy::signed_in_email(&home);
    match (before, after) {
        (Some(before), Some(after)) if before != after => {
            println!("Warning: '{}' was {} and is now {}.", name, before, after)
        }
        (_, Some(after)) => println!("'{}' is signed in as {}.", name, after),
        _ => println!("'{}' is signed in.", name),
    }
    Ok(())
}

fn remove_agy(
    config_path: &Path,
    mut config: Value,
    account: &AccountContext,
    name: &str,
    keep_files: bool,
) -> Result<(), String> {
    let id = ProviderId::Antigravity;
    let home = account.setting_path(&["home"]);
    accounts::remove_account_entry(&mut config, id, name)
        .ok_or_else(|| format!("no antigravity account named '{}'", name))?;
    accounts::write_config(config_path, &config)?;
    println!(
        "Removed '{}' from {}.",
        name,
        accounts::collapse_home(config_path)
    );
    if let Some(home) = home {
        if keep_files || !accounts::is_managed_path(id, &home) {
            println!("Kept its home in {}.", accounts::collapse_home(&home));
        } else {
            agy::remove_home(&home)
                .map_err(|error| format!("could not delete {}: {}", home.display(), error))?;
            println!(
                "Deleted {} (shared data stays in ~/.gemini).",
                accounts::collapse_home(&home)
            );
        }
    }
    if let Some(launcher) = agy::launcher_path(name)
        && agy::launcher_is_ours(&launcher)
        && std::fs::remove_file(&launcher).is_ok()
    {
        println!("Deleted {}.", accounts::collapse_home(&launcher));
    }
    Ok(())
}

fn list_agy() {
    let label = |email: Option<String>| email.unwrap_or_else(|| "unknown account".to_string());
    for account in accounts::for_provider(ProviderId::Antigravity) {
        match (&account.name, account.setting_path(&["home"])) {
            (None, _) => {
                println!("  {:<14} {}", "(default)", label(default_agy_email()));
                println!("  {:<14} agy's own login (keyring, ~/.gemini)", "");
            }
            (Some(name), Some(home)) => {
                let state = if agy::has_token(&home) {
                    format!("signed in; run agy-{}", name)
                } else {
                    format!(
                        "not signed in; run `remaining account login antigravity {}`",
                        name
                    )
                };
                println!("  {:<14} {}", name, label(agy::signed_in_email(&home)));
                println!(
                    "  {:<14} {} ({})",
                    "",
                    state,
                    accounts::collapse_home(&home)
                );
            }
            (Some(name), None) => println!("  {:<14} configured by hand", name),
        }
    }
}

fn run_as(id: ProviderId, name: &str, args: &[String]) -> Result<(), String> {
    if id != ProviderId::Antigravity {
        return Err(format!(
            "use the claude-{} launcher for Claude accounts",
            name
        ));
    }
    let (_, config) = accounts::read_config_for_edit()?;
    let account = find_account(&config, id, name)?;
    let home = agy_home(&account)?;
    Err(agy::exec(name, &home, args))
}

fn relative_days(seconds: i64) -> String {
    if seconds <= 0 {
        "no longer (sign in again)".to_string()
    } else if seconds < 86_400 {
        format!("{} more hours", (seconds / 3600).max(1))
    } else {
        format!("{} more days", seconds / 86_400)
    }
}

fn find_account(config: &Value, id: ProviderId, name: &str) -> Result<AccountContext, String> {
    accounts::configured_accounts(config, id)
        .into_iter()
        .find(|account| account.name.as_deref() == Some(name))
        .ok_or_else(|| {
            format!(
                "no {} account named '{}'. See `remaining account list`.",
                id.as_str(),
                name
            )
        })
}

fn describe(identity: &crate::engine::snapshot::AccountIdentity) -> String {
    match (&identity.email, &identity.organization) {
        (Some(email), Some(org)) => format!("{} ({})", email, org),
        (Some(email), None) => email.clone(),
        (None, Some(org)) => org.clone(),
        (None, None) => "the account".to_string(),
    }
}

fn run_claude_login(config_dir: &Path, login_args: &[String]) -> Result<(), String> {
    let status = Command::new(claude_program())
        .args(["auth", "login"])
        .args(login_args)
        .env("CLAUDE_CONFIG_DIR", config_dir)
        .status()
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "Claude Code (`claude`) is not installed or not on PATH".to_string()
            } else {
                format!("could not run `claude auth login`: {}", error)
            }
        })?;
    if !status.success() {
        return Err("`claude auth login` did not complete".to_string());
    }
    if !config_dir.join(".credentials.json").exists() {
        return Err("the login finished but wrote no credentials".to_string());
    }
    Ok(())
}

/// `claude` from PATH, else its usual install locations: a terminal opened by
/// the GNOME panel may not have the user's shell PATH (nvm, npm prefixes).
fn claude_program() -> PathBuf {
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("claude").is_file()));
    if !on_path {
        if let Some(home) = crate::utils::home_dir() {
            for candidate in [
                ".local/bin/claude",
                ".claude/local/claude",
                ".npm-global/bin/claude",
            ] {
                let path = home.join(candidate);
                if path.is_file() {
                    return path;
                }
            }
        }
        #[cfg(not(windows))]
        for candidate in ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return path;
            }
        }
    }
    PathBuf::from("claude")
}

/// Moves a fresh login over an existing account's credentials.
fn replace_login(pending: &Path, credentials: &Path) -> Result<(), String> {
    std::fs::rename(pending.join(".credentials.json"), credentials)
        .map_err(|error| format!("could not update {}: {}", credentials.display(), error))
}

fn validate_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !name.starts_with(['-', '.']);
    if valid {
        Ok(())
    } else {
        Err(format!(
            "invalid account name '{}': use lowercase letters, digits, '-' or '_'",
            name
        ))
    }
}

/// Team/Enterprise logins are named after the organization, personal ones
/// after the email's local part.
fn suggest_name(metadata: &Path, identity: &crate::engine::snapshot::AccountIdentity) -> String {
    let source = if claude::is_shared_organization(metadata) {
        identity.organization.clone()
    } else {
        None
    }
    .or_else(|| {
        identity
            .email
            .as_deref()
            .and_then(|email| email.split('@').next())
            .map(str::to_string)
    })
    .unwrap_or_else(|| "account".to_string());
    let slug = slugify(&source);
    if slug.is_empty() {
        "account".to_string()
    } else {
        slug
    }
}

fn slugify(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-')
        .chars()
        .take(32)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

fn unique_name(base: &str, taken: &[String]) -> String {
    if !taken.iter().any(|name| name == base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{}-{}", base, n))
        .find(|candidate| !taken.iter().any(|name| name == candidate))
        .unwrap()
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    crate::platform::fs::create_private_dir(path)
        .map_err(|error| format!("could not create {}: {}", path.display(), error))
}

/// Links the main Claude Code config into the account's dir so that each
/// account runs with the same settings, skills and plugins.
fn share_claude_config(home: &Path) {
    let Some(main) = crate::utils::home_dir().map(|home| home.join(".claude")) else {
        return;
    };
    for item in CLAUDE_SHARED_ITEMS {
        let target = main.join(item);
        let link = home.join(item);
        if target.exists() && std::fs::symlink_metadata(&link).is_err() {
            let _ = crate::platform::fs::symlink_any(&target, &link);
        }
    }
}

fn launcher_path(name: &str) -> Option<PathBuf> {
    let filename = if cfg!(windows) {
        format!("claude-{}.cmd", name)
    } else {
        format!("claude-{}", name)
    };
    crate::utils::home_dir().map(|home| home.join(".local/bin").join(filename))
}

/// `~/.local/bin/claude-<name>`: Claude Code signed in as this account.
fn install_launcher(name: &str, home: &Path) -> Result<Option<PathBuf>, String> {
    let path = launcher_path(name).ok_or("no home directory")?;
    if path.exists() {
        return Err(format!("{} already exists", accounts::collapse_home(&path)));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let script = if cfg!(windows) {
        format!(
            "@echo off\r\nrem {} (claude account '{}')\r\nset \"CLAUDE_CONFIG_DIR={}\"\r\nclaude %*\r\n",
            LAUNCHER_MARKER,
            name,
            home.display()
        )
    } else {
        format!(
            "#!/bin/sh\n{} (claude account '{}')\nexport CLAUDE_CONFIG_DIR='{}'\nexec claude \"$@\"\n",
            LAUNCHER_MARKER,
            name,
            home.display()
        )
    };
    std::fs::write(&path, script).map_err(|error| error.to_string())?;
    crate::platform::fs::set_file_mode(&path, 0o755).map_err(|error| error.to_string())?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_keeps_names_shell_and_path_safe() {
        assert_eq!(slugify("Acme Corp's Team"), "acme-corp-s-team");
        assert_eq!(slugify("jane.doe"), "jane-doe");
        assert_eq!(slugify("  "), "");
    }

    #[test]
    fn unique_name_appends_a_counter() {
        let taken = vec!["me".to_string(), "me-2".to_string()];
        assert_eq!(unique_name("me", &taken), "me-3");
        assert_eq!(unique_name("team", &taken), "team");
    }

    #[test]
    fn account_names_are_restricted() {
        assert!(validate_name("team").is_ok());
        assert!(validate_name("side_2").is_ok());
        assert!(validate_name("Team").is_err());
        assert!(validate_name("../x").is_err());
        assert!(validate_name("-x").is_err());
        assert!(validate_name("").is_err());
    }
}
