use super::snapshot::ProviderId;
use serde_json::{Map, Value};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// One configured account for a provider kind.
///
/// `remaining` reads `~/.config/remaining/config.json` (or `$REMAINING_CONFIG`)
/// for optional per-provider account lists. `settings` holds provider-specific
/// overrides (credential paths, API keys, workspace IDs); `name` labels the
/// account in output so multiple accounts of one kind stay distinguishable.
#[derive(Debug, Clone)]
pub struct AccountContext {
    pub name: Option<String>,
    pub settings: Value,
}

impl AccountContext {
    pub fn unnamed() -> Self {
        Self {
            name: None,
            settings: Value::Object(Map::new()),
        }
    }

    /// First non-null setting value under any of the given keys.
    #[allow(dead_code)]
    pub fn setting(&self, keys: &[&str]) -> Option<&Value> {
        keys.iter()
            .find_map(|key| self.settings.get(*key).filter(|value| !value.is_null()))
    }

    /// First non-empty string setting under any of the given keys.
    pub fn setting_str(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|key| {
            self.settings
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
    }

    /// Reads an environment variable named by a setting (e.g. `"api_key_env"`).
    /// Only the variable name comes from the config; the secret stays in the
    /// environment.
    pub fn setting_env(&self, keys: &[&str]) -> Option<String> {
        let var = self.setting_str(keys)?;
        std::env::var(var)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    /// Resolves a path setting, expanding a leading `~`.
    pub fn setting_path(&self, keys: &[&str]) -> Option<PathBuf> {
        self.setting_str(keys).map(|path| expand_home(&path))
    }
}

pub fn expand_home(path: &str) -> PathBuf {
    let trimmed = path.trim();
    if trimmed == "~" || trimmed.starts_with("~/") {
        if let Some(home) = crate::utils::home_dir() {
            return home.join(trimmed.trim_start_matches("~/").trim_start_matches('~'));
        }
    }
    PathBuf::from(trimmed)
}

pub fn config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("REMAINING_CONFIG") {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    crate::utils::home_dir().map(|home| home.join(".config/remaining/config.json"))
}

fn load_config() -> Option<Value> {
    let path = config_path()?;
    let content = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str(&content) {
        Ok(value) => Some(value),
        Err(error) => {
            eprintln!(
                "remaining: ignoring unreadable config {}: {}",
                path.display(),
                error
            );
            None
        }
    }
}

/// Accounts configured for one provider kind. Always at least one entry: a
/// missing config file or missing provider key means the implicit default
/// account, which preserves the historical single-account behavior.
pub fn for_provider(id: ProviderId) -> Vec<AccountContext> {
    let Some(config) = load_config() else {
        return vec![AccountContext::unnamed()];
    };
    accounts_from_config(&config, id)
}

fn accounts_from_config(config: &Value, id: ProviderId) -> Vec<AccountContext> {
    let Some(providers) = config.get("providers").and_then(Value::as_object) else {
        return vec![AccountContext::unnamed()];
    };

    let mut accounts = Vec::new();
    let mut provider_configured = false;
    for (key, entry) in providers {
        let Some(descriptor) = super::registry::find_by_alias(key) else {
            eprintln!("remaining: ignoring unknown provider '{key}' in config");
            continue;
        };
        if descriptor.id != id {
            continue;
        }
        provider_configured = true;
        accounts.extend(accounts_from_entry(entry));
    }

    // An absent provider key keeps the implicit default account; an explicit
    // but empty account list is honored as zero accounts.
    if accounts.is_empty() && !provider_configured {
        return vec![AccountContext::unnamed()];
    }
    accounts
}

/// Provider config forms:
/// - `[account, ...]` — shorthand account list
/// - `{"accounts": [account, ...]}` — named account list; with
///   `"include_default": true` the provider's own login (e.g. `~/.claude`)
///   is checked first as an unnamed account
/// - `{...settings}` — one account (the original single-account form)
/// - `null`/other — the implicit default account
fn accounts_from_entry(entry: &Value) -> Vec<AccountContext> {
    match entry {
        Value::Array(items) => items.iter().map(account_from_value).collect(),
        Value::Object(map) => {
            if let Some(items) = map.get("accounts").and_then(Value::as_array) {
                let mut accounts = Vec::with_capacity(items.len() + 1);
                if map.get("include_default").and_then(Value::as_bool) == Some(true) {
                    accounts.push(AccountContext::unnamed());
                }
                accounts.extend(items.iter().map(account_from_value));
                accounts
            } else {
                vec![account_from_value(entry)]
            }
        }
        _ => vec![AccountContext::unnamed()],
    }
}

/// Account forms: `"name"` shorthand or `{"name": "...", ...settings}`.
fn account_from_value(value: &Value) -> AccountContext {
    match value {
        Value::String(name) => {
            let name = name.trim();
            AccountContext {
                name: (!name.is_empty()).then(|| name.to_string()),
                settings: Value::Object(Map::new()),
            }
        }
        Value::Object(map) => {
            let name = map
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string);
            AccountContext {
                name,
                settings: value.clone(),
            }
        }
        _ => AccountContext::unnamed(),
    }
}

/// Provider kinds that have an explicit entry in the config file. Configuring
/// accounts for a provider opts it into the default provider set.
pub fn configured_provider_ids() -> Vec<ProviderId> {
    let Some(config) = load_config() else {
        return Vec::new();
    };
    let Some(providers) = config.get("providers").and_then(Value::as_object) else {
        return Vec::new();
    };
    providers
        .keys()
        .filter_map(|key| super::registry::find_by_alias(key).map(|descriptor| descriptor.id))
        .collect()
}

/// Directory that holds the per-account homes `remaining account add` creates,
/// e.g. `~/.local/share/remaining/accounts/claude/<name>`.
pub fn managed_root(id: ProviderId) -> Option<PathBuf> {
    let base = std::env::var_os("REMAINING_DATA_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| dirs::data_dir().map(|dir| dir.join("remaining")))?;
    Some(base.join("accounts").join(id.as_str()))
}

/// Whether `path` lives inside a home that `remaining` created and therefore
/// owns (safe to refresh tokens in, safe to delete on removal).
pub fn is_managed_path(id: ProviderId, path: &Path) -> bool {
    let Some(root) = managed_root(id) else {
        return false;
    };
    let root = root.canonicalize().unwrap_or(root);
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    path.starts_with(&root) && path != root
}

/// `~/…` form of a path under the home directory, for readable config files.
pub fn collapse_home(path: &Path) -> String {
    if let Some(home) = crate::utils::home_dir() {
        if let Ok(rest) = path.strip_prefix(&home) {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

/// Reads the config for editing. A missing file is an empty config; an
/// unreadable one is an error so that edits never clobber a broken file.
pub fn read_config_for_edit() -> Result<(PathBuf, Value), String> {
    let path = config_path().ok_or("Could not determine the config path")?;
    match std::fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content)
            .map(|value| (path.clone(), value))
            .map_err(|error| format!("{} is not valid JSON: {}", path.display(), error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok((path, Value::Object(Map::new())))
        }
        Err(error) => Err(format!("Could not read {}: {}", path.display(), error)),
    }
}

pub fn write_config(path: &Path, config: &Value) -> Result<(), String> {
    let parent = path.parent().ok_or("Config path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create {}: {}", parent.display(), error))?;
    let temporary = parent.join(format!(".config.json.remaining-{}", std::process::id()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|error| format!("Could not stage config: {}", error))?;
        let mut bytes = serde_json::to_vec_pretty(config)
            .map_err(|error| format!("Could not encode config: {}", error))?;
        bytes.push(b'\n');
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| format!("Could not write config: {}", error))?;
        std::fs::rename(&temporary, path)
            .map_err(|error| format!("Could not replace {}: {}", path.display(), error))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Config key already used for this provider kind (any alias), if any.
fn provider_key(config: &Value, id: ProviderId) -> Option<String> {
    config
        .get("providers")?
        .as_object()?
        .keys()
        .find(|key| super::registry::find_by_alias(key).is_some_and(|d| d.id == id))
        .cloned()
}

/// Named accounts configured for a provider kind, with their raw settings.
pub fn configured_accounts(config: &Value, id: ProviderId) -> Vec<AccountContext> {
    let Some(key) = provider_key(config, id) else {
        return Vec::new();
    };
    accounts_from_entry(&config["providers"][&key])
        .into_iter()
        .filter(|account| account.name.is_some())
        .collect()
}

/// Appends an account entry, converting the provider entry to the
/// `{"accounts": [...]}` form. A provider that had no entry yet keeps checking
/// its default login too (`include_default`), so adding a second account
/// never hides the first one.
pub fn add_account_entry(config: &mut Value, id: ProviderId, entry: Value) -> Result<(), String> {
    if !config.is_object() {
        return Err("Config root must be a JSON object".to_string());
    }
    let key = provider_key(config, id).unwrap_or_else(|| id.as_str().to_string());
    let providers = config
        .as_object_mut()
        .unwrap()
        .entry("providers")
        .or_insert_with(|| Value::Object(Map::new()));
    let providers = providers
        .as_object_mut()
        .ok_or("\"providers\" must be a JSON object")?;
    let normalized = match providers.remove(&key) {
        None | Some(Value::Null) => serde_json::json!({ "include_default": true, "accounts": [] }),
        Some(Value::Array(items)) => serde_json::json!({ "accounts": items }),
        Some(Value::Object(map)) if map.contains_key("accounts") => Value::Object(map),
        Some(Value::Object(map)) => serde_json::json!({ "accounts": [Value::Object(map)] }),
        Some(other) => return Err(format!("Unexpected config value for {}: {}", key, other)),
    };
    let mut normalized = normalized;
    normalized["accounts"]
        .as_array_mut()
        .ok_or("\"accounts\" must be a JSON array")?
        .push(entry);
    providers.insert(key, normalized);
    Ok(())
}

/// Removes the named account and returns its entry.
pub fn remove_account_entry(config: &mut Value, id: ProviderId, name: &str) -> Option<Value> {
    let key = provider_key(config, id)?;
    let entry = config.get_mut("providers")?.get_mut(&key)?;
    let items = match entry {
        Value::Array(items) => items,
        Value::Object(map) => map.get_mut("accounts")?.as_array_mut()?,
        _ => return None,
    };
    let index = items
        .iter()
        .position(|item| account_from_value(item).name.as_deref() == Some(name))?;
    Some(items.remove(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts(json: &str, id: ProviderId) -> Vec<AccountContext> {
        let config: Value = serde_json::from_str(json).unwrap();
        accounts_from_config(&config, id)
    }

    #[test]
    fn missing_provider_key_yields_one_default_account() {
        let result = accounts(
            r#"{"providers": {"zai": [{"name": "a"}]}}"#,
            ProviderId::Claude,
        );
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name, None);
    }

    #[test]
    fn account_list_supports_names_and_settings() {
        let json = r#"{"providers": {"claude": [
            {"name": "personal"},
            {"name": "work", "credentials_file": "~/claude-work/.credentials.json"}
        ]}}"#;
        let result = accounts(json, ProviderId::Claude);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name.as_deref(), Some("personal"));
        assert_eq!(result[1].name.as_deref(), Some("work"));
        assert_eq!(
            result[1].setting_str(&["credentials_file"]).as_deref(),
            Some("~/claude-work/.credentials.json")
        );
    }

    #[test]
    fn object_form_is_a_single_account_with_settings() {
        let json = r#"{"providers": {"zai": {"api_key": "k", "name": "main"}}}"#;
        let result = accounts(json, ProviderId::Zai);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].name.as_deref(), Some("main"));
        assert_eq!(result[0].setting_str(&["api_key"]).as_deref(), Some("k"));
    }

    #[test]
    fn accounts_key_and_alias_keys_are_accepted() {
        let json = r#"{"providers": {
            "anthropic": {"accounts": ["a", {"name": "b"}]}
        }}"#;
        let result = accounts(json, ProviderId::Claude);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name.as_deref(), Some("a"));
        assert_eq!(result[1].name.as_deref(), Some("b"));
    }

    #[test]
    fn explicit_empty_account_list_is_honored() {
        let json = r#"{"providers": {"claude": {"accounts": []}}}"#;
        let result = accounts(json, ProviderId::Claude);
        assert!(result.is_empty());
    }

    #[test]
    fn include_default_prepends_the_unnamed_account() {
        let json = r#"{"providers": {"claude": {"include_default": true, "accounts": ["team"]}}}"#;
        let result = accounts(json, ProviderId::Claude);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name, None);
        assert_eq!(result[1].name.as_deref(), Some("team"));
    }

    #[test]
    fn adding_to_an_unconfigured_provider_keeps_the_default_login() {
        let mut config = serde_json::json!({});
        add_account_entry(
            &mut config,
            ProviderId::Claude,
            serde_json::json!({"name": "team"}),
        )
        .unwrap();
        let result = accounts_from_config(&config, ProviderId::Claude);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].name, None);
        assert_eq!(result[1].name.as_deref(), Some("team"));
    }

    #[test]
    fn adding_to_a_shorthand_list_preserves_existing_accounts() {
        let mut config = serde_json::json!({"providers": {"anthropic": ["a"]}});
        add_account_entry(
            &mut config,
            ProviderId::Claude,
            serde_json::json!({"name": "b"}),
        )
        .unwrap();
        let names: Vec<_> = accounts_from_config(&config, ProviderId::Claude)
            .into_iter()
            .map(|account| account.name)
            .collect();
        assert_eq!(names, vec![Some("a".to_string()), Some("b".to_string())]);
        assert!(config["providers"].get("claude").is_none());
    }

    #[test]
    fn removing_an_account_returns_its_entry() {
        let mut config = serde_json::json!({"providers": {"claude": {
            "include_default": true,
            "accounts": [{"name": "team", "config_dir": "/x"}, {"name": "side"}]
        }}});
        let removed = remove_account_entry(&mut config, ProviderId::Claude, "team").unwrap();
        assert_eq!(removed["config_dir"], "/x");
        let names: Vec<_> = configured_accounts(&config, ProviderId::Claude)
            .into_iter()
            .map(|account| account.name.unwrap())
            .collect();
        assert_eq!(names, vec!["side"]);
        assert!(remove_account_entry(&mut config, ProviderId::Claude, "team").is_none());
    }
}
