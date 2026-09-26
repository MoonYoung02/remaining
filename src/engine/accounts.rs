use super::snapshot::ProviderId;
use serde_json::{Map, Value};
use std::path::PathBuf;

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
        keys.iter().find_map(|key| {
            self.settings
                .get(*key)
                .filter(|value| !value.is_null())
        })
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

    /// `base` for an unnamed account, `base (name)` for a named one.
    pub fn display_name(&self, base: &str) -> String {
        match self.name.as_deref() {
            Some(name) => format!("{} ({})", base, name),
            None => base.to_string(),
        }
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

fn config_path() -> Option<PathBuf> {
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
/// - `{"accounts": [account, ...]}` — named account list
/// - `{...settings}` — one account (the original single-account form)
/// - `null`/other — the implicit default account
fn accounts_from_entry(entry: &Value) -> Vec<AccountContext> {
    match entry {
        Value::Array(items) => items.iter().map(account_from_value).collect(),
        Value::Object(map) => {
            if let Some(items) = map.get("accounts").and_then(Value::as_array) {
                items.iter().map(account_from_value).collect()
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
    fn display_name_appends_only_named_accounts() {
        let unnamed = AccountContext::unnamed();
        assert_eq!(unnamed.display_name("Claude"), "Claude");
        let named = AccountContext {
            name: Some("work".to_string()),
            settings: Value::Object(Map::new()),
        };
        assert_eq!(named.display_name("Claude"), "Claude (work)");
    }
}
